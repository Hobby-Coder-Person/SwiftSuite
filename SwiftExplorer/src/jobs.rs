//! The window of a running copy, move or delete: progress, questions about
//! files that already exist, problems, and "are you sure". Each operation has
//! its own thread for the window and another for the work, so neither the main
//! window nor this one ever waits for a disk.
use crate::engine::{format_bytes, format_time, wide};
use crate::files::{Answer, Clash, Confirm, Live, Pick, Side, Trouble, Ui, What, Why, err, meta};
use crate::gfx::{F, Gfx, R, Theme, r};
use crate::props::num;
use crate::shell::{self, Image, OpDone, com_init, split};
use std::cell::RefCell;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{ITaskbarList3, TBPF_ERROR, TBPF_NORMAL, TBPF_PAUSED, TaskbarList};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{PCWSTR, w};

/// Quick operations finish without a window.
const PATIENCE: Duration = Duration::from_millis(400);
const ROW: f32 = 44.0;

#[derive(Clone, Copy)]
pub struct Look {
    /// The main window, or 0.
    pub owner: isize,
    pub theme: Theme,
}
pub struct Card {
    head: String,
    name: String,
    lines: Vec<String>,
    image: Option<Image>,
}
#[derive(Default)]
pub struct Dialog {
    pub title: String,
    pub text: String,
    pub cards: Vec<Card>,
    /// Files to choose for one by one.
    pub rows: Vec<Clash>,
    pub tick: Option<&'static str>,
    /// Label and code, the first one being the usual answer. 0 is "cancel".
    pub buttons: Vec<(&'static str, u8)>,
}
#[derive(Default, Clone)]
pub struct Reply {
    pub button: u8,
    pub tick: bool,
    pub picks: Vec<Pick>,
}
enum Event {
    Ask(Dialog, SyncSender<Reply>),
    Done(OpDone),
}

/// Turns the engine's questions into dialogs. Lives on the working thread.
pub struct Asker(Mutex<Sender<Event>>);
impl Asker {
    pub fn put(&self, d: Dialog) -> Reply {
        let (tx, rx) = sync_channel(1);
        let _ = self.0.lock().unwrap().send(Event::Ask(d, tx));
        rx.recv().unwrap_or_default()
    }
}
fn card(head: &str, s: &Side, note: &str) -> Card {
    let cloud = std::fs::symlink_metadata(crate::files::long(&s.path))
        .is_ok_and(|m| std::os::windows::fs::MetadataExt::file_attributes(&m) & crate::cloud::ATTR_RECALL_ON_DATA != 0);
    let item = shell::item_from_path(&s.path).ok();
    let image =
        item.as_ref().and_then(|i| shell::image(i, 96, true, cloud).or_else(|| shell::image(i, 96, false, false)));
    let size = if s.dir { "Folder".into() } else { format_bytes(s.size) };
    Card {
        head: head.into(),
        name: split(&s.path).map_or(s.path.clone(), |x| x.1),
        lines: vec![format!("{size}   {}", format_time(s.time)), note.into()],
        image,
    }
}
fn name_of(p: &str) -> String {
    split(p).map(|x| x.1).filter(|s| !s.is_empty()).unwrap_or_else(|| p.into())
}
fn one_card(p: &str) -> Card {
    let m = meta(p).ok();
    let mut c = card(
        "",
        &Side {
            path: p.into(),
            size: m.map_or(0, |m| m.size),
            time: m.map_or(0, |m| m.time),
            dir: m.is_some_and(|m| m.dir()),
        },
        "",
    );
    if let Some(o) = crate::files::bin_origin(p) {
        c.name = name_of(&o);
    }
    if m.is_none() {
        c.lines[0].clear(); // inside a zip: nothing to measure here
    }
    if let Some((d, _)) = split(p) {
        c.lines[1] = d;
    }
    c
}

impl Ui for Asker {
    fn clashes(&self, v: &[Clash]) -> Option<Vec<Pick>> {
        let r = if let [c] = v {
            let (a, b) = (&c.src, &c.dst);
            let mut notes = (vec![], vec![]);
            if !a.dir && !b.dir {
                match a.time.cmp(&b.time) {
                    std::cmp::Ordering::Greater => notes.0.push("newer"),
                    std::cmp::Ordering::Less => notes.1.push("newer"),
                    _ => {}
                }
                match a.size.cmp(&b.size) {
                    std::cmp::Ordering::Greater => notes.0.push("larger"),
                    std::cmp::Ordering::Less => notes.1.push("larger"),
                    _ => {}
                }
            }
            let same = !a.dir && !b.dir && a.size == b.size && a.time == b.time;
            let mut buttons = vec![("Replace", 1), ("Keep both", 2), ("Skip", 3)];
            if !c.can_replace {
                buttons.remove(0);
            }
            let place = split(&b.path).map(|x| name_of(&x.0)).unwrap_or_default();
            self.put(Dialog {
                title: format!("\u{201C}{}\u{201D} already exists in {place}", name_of(&b.path)),
                text: if same {
                    "Both have the same size and date.".into()
                } else if !c.can_replace {
                    "It can't be replaced. You can keep both; the new one gets a number.".into()
                } else {
                    String::new()
                },
                cards: vec![card("Coming in", a, &notes.0.join(", ")), card("Already there", b, &notes.1.join(", "))],
                buttons,
                ..Default::default()
            })
        } else {
            self.put(Dialog {
                title: format!("{} files already exist there", num(v.len() as u64)),
                text: "Choose for all of them below, or pick for single files in the list.".into(),
                rows: v.to_vec(),
                buttons: vec![("Replace all", 1), ("Keep both", 2), ("Skip all", 3)],
                ..Default::default()
            })
        };
        let all =
            |p| Some(v.iter().map(|c| if p == Pick::Replace && !c.can_replace { Pick::Skip } else { p }).collect());
        match r.button {
            1 => all(Pick::Replace),
            2 => all(Pick::Both),
            3 => all(Pick::Skip),
            4 if r.picks.len() == v.len() => Some(r.picks),
            _ => None,
        }
    }

    fn trouble(&self, t: &Trouble) -> Answer {
        let name = name_of(&t.path);
        let title = match t.what {
            What::Copy => format!("\u{201C}{name}\u{201D} can't be copied"),
            What::Move => format!("\u{201C}{name}\u{201D} can't be moved"),
            What::Delete => format!("\u{201C}{name}\u{201D} can't be deleted"),
            What::Create => format!("\u{201C}{name}\u{201D} can't be created here"),
            What::Read => format!("\u{201C}{name}\u{201D} can't be opened"),
            What::Download => format!("\u{201C}{name}\u{201D} can't be downloaded"),
            What::Zip => format!("\u{201C}{name}\u{201D} can't be unpacked or changed"),
            What::Inside => "A folder can't be put inside itself".into(),
            What::Vital => format!("Windows needs \u{201C}{name}\u{201D}"),
            What::Space(..) => "Not enough space".into(),
        };
        let c = t.error.code().0 as u32 & 0xffff;
        let text = match t.what {
            What::Space(need, free) => format!("{} more is needed on {}, but only {} is free. Make room there, or continue and see how far it gets.", format_bytes(need), t.path.get(..2).unwrap_or("this drive"), format_bytes(free)),
            What::Inside => format!("The destination is inside \u{201C}{name}\u{201D}. Choose another place."),
            What::Vital => "This is a drive or a folder that Windows runs from, so it stays as it is.".into(),
            _ if !t.who.is_empty() => format!("It is open in {}. Close it there, then try again.", t.who.join(" and ")),
            _ if t.admin && t.what == What::Move => "You may need administrator permission. A folder also can't be moved while something inside it is open in another program.".into(),
            _ if t.admin => "You need administrator permission for this.".into(),
            _ => match c {
                5 => "Windows doesn't allow it. You may not have permission, or the file is in use.".into(),
                32 | 33 => "Another program is using it. Close it there, then try again.".into(),
                112 => "The drive is full. Make room, then try again.".into(),
                206 | 123 => "The name or the path is not valid there, or it is too long.".into(),
                2 | 3 => "It is no longer there.".into(),
                1314 => "Copying a link needs administrator permission or developer mode.".into(),
                _ => t.error.message().trim().to_string(),
            },
        };
        let (mut buttons, tick) = match t.what {
            What::Space(..) => (vec![("Continue anyway", 1), ("Cancel", 0)], None),
            What::Inside | What::Vital | What::Zip => (vec![("OK", 2)], None),
            What::Download => (vec![("Try again", 1), ("Cancel", 0)], None),
            _ => (vec![("Try again", 1), ("Skip", 2), ("Cancel", 0)], Some("Skip all like this")),
        };
        if t.admin {
            buttons.insert(0, ("Continue as administrator", 3));
        }
        let r = self.put(Dialog { title, text, tick, buttons, ..Default::default() });
        match r.button {
            1 => Answer::Retry,
            2 if r.tick => Answer::SkipAll,
            2 => Answer::Skip,
            3 => Answer::Admin,
            _ => Answer::Cancel,
        }
    }

    fn confirm(&self, c: &Confirm) -> bool {
        let what = |v: &[String]| {
            if let [p] = v {
                if meta(p).is_ok_and(|m| m.dir()) {
                    "this folder and everything in it".to_string()
                } else if crate::archive::looks(p) && meta(p).is_err() {
                    "this item from the zip file".into()
                } else {
                    "this file".into()
                }
            } else {
                format!("these {} items", num(v.len() as u64))
            }
        };
        let cards = |v: &[String]| if let [p] = v { vec![one_card(p)] } else { vec![] };
        let list = |v: &[String]| {
            if v.len() < 2 {
                String::new()
            } else {
                v.iter()
                    .take(4)
                    .map(|p| crate::files::bin_origin(p).map_or_else(|| name_of(p), |o| name_of(&o)))
                    .collect::<Vec<_>>()
                    .join(", ")
                    + if v.len() > 4 { "\u{2026}" } else { "" }
            }
        };
        let d = match c {
            Confirm::Recycle(v) => Dialog {
                title: format!("Move {} to the Recycle Bin?", what(v)),
                text: list(v),
                cards: cards(v),
                buttons: vec![("Delete", 1), ("Cancel", 0)],
                ..Default::default()
            },
            Confirm::Destroy(v, why) => {
                let l = list(v);
                let note = if *why == Why::NoBin {
                    "The Recycle Bin can't take this: it is too big, its path is too long, or this drive has no bin. This can't be undone."
                } else {
                    "This can't be undone."
                };
                Dialog {
                    title: format!("Permanently delete {}?", what(v)),
                    text: if l.is_empty() { note.into() } else { format!("{l}\n{note}") },
                    cards: cards(v),
                    buttons: vec![("Delete permanently", 1), ("Cancel", 0)],
                    ..Default::default()
                }
            }
            Confirm::Extras(p) => Dialog {
                title: "Move without the extra information?".into(),
                text: format!(
                    "\u{201C}{}\u{201D} has extra information stored with it that the other drive can't keep. This applies to everything in this move that has some.",
                    name_of(p)
                ),
                cards: vec![one_card(p)],
                buttons: vec![("Move anyway", 1), ("Leave those here", 0)],
                ..Default::default()
            },
            Confirm::Ending(a, b) => Dialog {
                title: "Change the file type?".into(),
                text: format!(
                    "The name now ends in {} instead of {a}. The file may no longer open.",
                    if b.is_empty() { "nothing" } else { b }
                ),
                buttons: vec![("Change", 1), ("Cancel", 0)],
                ..Default::default()
            },
        };
        self.put(d).button == 1
    }
}

/// One question on its own thread; `then` runs there with the answer.
pub fn ask(look: Look, d: Dialog, then: impl FnOnce(u8) + Send + 'static) {
    crate::files::BUSY.fetch_add(1, Relaxed);
    std::thread::spawn(move || {
        com_init();
        run(look, move |ui, _| {
            then(ui.put(d).button);
            OpDone { undo: vec![], created: vec![], error: None }
        });
        crate::files::BUSY.fetch_sub(1, Relaxed);
    });
}

/// Run `f` on another thread. A window appears here if it takes a while or
/// has a question. Returns when `f` has finished.
pub fn run(look: Look, f: impl FnOnce(&Asker, &Live) -> OpDone + Send + 'static) -> OpDone {
    let live = Arc::new(Live::default());
    let (tx, rx) = channel();
    {
        let live = live.clone();
        std::thread::spawn(move || {
            com_init();
            let ui = Asker(Mutex::new(tx.clone()));
            let d = f(&ui, &live);
            let _ = tx.send(Event::Done(d));
        });
    }
    let failed = || OpDone { undo: vec![], created: vec![], error: Some(err(1223)) };
    let dlg = match rx.recv_timeout(PATIENCE) {
        Ok(Event::Done(d)) => return d,
        Ok(Event::Ask(d, r)) => Some((d, r)),
        Err(RecvTimeoutError::Timeout) => None,
        Err(_) => return failed(),
    };
    let rx = match Win::open(look, live.clone(), rx, dlg) {
        Ok(()) => {
            unsafe {
                let mut m = MSG::default();
                while WIN.with(|w| w.borrow().as_ref().is_some_and(|w| w.done.is_none() && !w.dead))
                    && GetMessageW(&mut m, None, 0, 0).as_bool()
                {
                    DispatchMessageW(&m);
                }
            }
            let Some(mut w) = WIN.take() else { return failed() };
            w.dlg = None; // an unanswered question counts as "cancel"
            if !w.dead {
                unsafe {
                    let _ = DestroyWindow(w.hwnd);
                }
            }
            if let Some(d) = w.done.take() {
                return d;
            }
            w.rx
        }
        Err(rx) => rx,
    };
    // No window any more: finish quietly, answering "cancel" to questions.
    loop {
        match rx.recv() {
            Ok(Event::Done(d)) => return d,
            Ok(Event::Ask(..)) => {}
            Err(_) => return failed(),
        }
    }
}

// ---------------------------------------------------------------- the window

#[derive(Clone, Copy, PartialEq, Debug)]
enum H {
    Button(usize),
    Tick,
    Pause,
    Stop,
    Row(usize, Pick),
}
struct Win {
    hwnd: HWND,
    g: Gfx,
    theme: Theme,
    s: f32,
    live: Arc<Live>,
    rx: Receiver<Event>,
    dlg: Option<(Dialog, SyncSender<Reply>)>,
    done: Option<OpDone>,
    dead: bool,
    hits: Vec<(R, H)>,
    hover: Option<H>,
    focus: usize,
    tick: bool,
    /// One per row once a row was clicked.
    picks: Vec<Pick>,
    scroll: f32,
    bmps: Vec<Option<ID2D1Bitmap>>,
    /// When to show progress; None while a question is open or it is shown.
    show_at: Option<Instant>,
    last: (Instant, u64),
    speeds: Vec<f32>,
    speed: f64,
    /// These are about a download, not about the work itself.
    fetching: bool,
    bar: Option<ITaskbarList3>,
    height: f32,
}
thread_local! {
    static WIN: RefCell<Option<Win>> = const { RefCell::new(None) };
}

fn time_left(s: f64) -> String {
    match s as u64 {
        0..=4 => "a few seconds".into(),
        s @ 5..=59 => format!("about {} seconds", s.div_ceil(5) * 5),
        s @ 60..=89 => {
            let _ = s;
            "about a minute".into()
        }
        s @ 90..=3599 => format!("about {} minutes", (s + 30) / 60),
        s => format!("about {} h {} min", s / 3600, s % 3600 / 60),
    }
}

impl Win {
    fn open(
        look: Look,
        live: Arc<Live>,
        rx: Receiver<Event>,
        dlg: Option<(Dialog, SyncSender<Reply>)>,
    ) -> Result<(), Receiver<Event>> {
        unsafe {
            let inst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc),
                hInstance: inst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hIcon: crate::shell::app_icon(false),
                hIconSm: crate::shell::app_icon(true),
                lpszClassName: w!("SwiftJob"),
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let main = HWND(look.owner as _);
            let there = look.owner != 0 && IsWindow(Some(main)).as_bool();
            let dpi = if there { GetDpiForWindow(main) } else { GetDpiForSystem() };
            // Questions stay above the main window; progress has its own taskbar button.
            let owner = (there && dlg.is_some()).then_some(main);
            let Ok(mut g) = Gfx::new() else { return Err(rx) };
            g.scale = dpi as f32 / 96.0;
            let Ok(hwnd) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("SwiftJob"),
                w!("SwiftExplorer"),
                WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
                0,
                0,
                100,
                100,
                owner,
                None,
                Some(inst.into()),
                None,
            ) else {
                return Err(rx);
            };
            let d = windows_core::BOOL(look.theme.dark as i32);
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &d as *const _ as _, 4);
            let mut q = RECT { left: 100, top: 100, right: 1100, bottom: 800 };
            if !there || GetWindowRect(main, &mut q).is_err() || IsIconic(main).as_bool() {
                let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                let _ = GetMonitorInfoW(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY), &mut mi);
                q = mi.rcWork;
            }
            let mut w = Win {
                hwnd,
                s: g.scale,
                g,
                theme: look.theme,
                live,
                rx,
                dlg: None,
                done: None,
                dead: false,
                hits: vec![],
                hover: None,
                focus: 0,
                tick: false,
                picks: vec![],
                scroll: 0.0,
                bmps: vec![],
                show_at: Some(Instant::now()),
                last: (Instant::now(), 0),
                speeds: vec![],
                speed: 0.0,
                fetching: false,
                bar: CoCreateInstance(&TaskbarList, None, CLSCTX_ALL).ok(),
                height: 0.0,
            };
            let _ = SetWindowPos(
                hwnd,
                None,
                (q.left + q.right) / 2,
                (q.top + q.bottom) / 2,
                0,
                0,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE,
            );
            match dlg {
                Some((d, r)) => w.take(d, r),
                None => w.fit(),
            }
            SetTimer(Some(hwnd), 1, 30, None);
            WIN.set(Some(w));
            // Showing sends messages, which need the state in place.
            tick(hwnd);
            Ok(())
        }
    }

    fn take(&mut self, d: Dialog, r: SyncSender<Reply>) {
        self.bmps = d.cards.iter().map(|_| None).collect();
        self.picks.clear();
        self.hits.clear();
        (self.focus, self.tick, self.scroll, self.show_at) = (0, false, 0.0, None);
        self.dlg = Some((d, r));
        self.fit();
    }
    fn width(&self) -> f32 {
        if self.dlg.as_ref().is_some_and(|d| !d.0.rows.is_empty()) { 640.0 } else { 480.0 }
    }
    fn text_height(&self, s: &str, wide: f32, line: f32, f: F) -> f32 {
        if s.is_empty() {
            0.0
        } else {
            s.split('\n').map(|l| (self.g.measure(l, f) * 1.04 / wide).ceil().max(1.0)).sum::<f32>() * line
        }
    }
    fn list_height(d: &Dialog) -> f32 {
        (d.rows.len() as f32 * ROW).min(ROW * 7.0)
    }
    fn wanted(&self) -> f32 {
        let Some((d, _)) = &self.dlg else { return 262.0 };
        let w = self.width() - 40.0;
        let mut h = 18.0 + self.text_height(&d.title, w, 23.0, F::Title) + 8.0;
        if !d.text.is_empty() {
            h += self.text_height(&d.text, w, 17.0, F::Wrap) + 10.0;
        }
        h += d.cards.len() as f32 * 84.0 + Self::list_height(d) + if d.rows.is_empty() { 0.0 } else { 10.0 };
        if d.tick.is_some() {
            h += 30.0;
        }
        h + 66.0
    }
    /// Size the window for what it shows, keeping its middle in place.
    fn fit(&mut self) {
        let h = self.wanted();
        self.height = h;
        unsafe {
            let dpi = (self.s * 96.0) as u32;
            let mut q = RECT { left: 0, top: 0, right: (self.width() * self.s) as i32, bottom: (h * self.s) as i32 };
            let _ = AdjustWindowRectExForDpi(
                &mut q,
                WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
                false,
                WINDOW_EX_STYLE(0),
                dpi,
            );
            let (cw, ch) = (q.right - q.left, q.bottom - q.top);
            let mut o = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut o);
            let (cx, cy) = ((o.left + o.right) / 2, (o.top + o.bottom) / 2);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromPoint(POINT { x: cx, y: cy }, MONITOR_DEFAULTTONEAREST), &mut mi);
            let a = mi.rcWork;
            let _ = SetWindowPos(
                self.hwnd,
                None,
                (cx - cw / 2).clamp(a.left, (a.right - cw).max(a.left)),
                (cy - ch / 2).clamp(a.top, (a.bottom - ch).max(a.top)),
                cw,
                ch,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let title = match &self.dlg {
                Some(_) => "SwiftExplorer".to_string(),
                None => self.percent().map_or("Working\u{2026}".into(), |p| format!("{:.0}% complete", p * 100.0)),
            };
            let _ = SetWindowTextW(self.hwnd, PCWSTR(wide(&title).as_ptr()));
        }
    }
    fn answer(&mut self, button: u8) {
        if let Some((_, tx)) = self.dlg.take() {
            let _ = tx.send(Reply { button, tick: self.tick, picks: std::mem::take(&mut self.picks) });
            self.show_at = Some(Instant::now() + PATIENCE);
            self.last = (Instant::now(), self.live.bytes.load(Relaxed));
            self.bmps.clear();
            self.hover = None;
        }
    }
    /// The button's code; choosing single rows turns the buttons into "Continue".
    fn buttons(&self) -> Vec<(&'static str, u8)> {
        self.dlg.as_ref().map_or(vec![], |d| self.buttons_of(&d.0))
    }
    fn buttons_of(&self, d: &Dialog) -> Vec<(&'static str, u8)> {
        if self.picks.is_empty() { d.buttons.clone() } else { vec![("Continue", 4), ("Cancel", 0)] }
    }
    fn click(&mut self, h: H) {
        match h {
            H::Button(i) => {
                if let Some(b) = self.buttons().get(i) {
                    self.answer(b.1);
                }
            }
            H::Tick => self.tick = !self.tick,
            H::Pause => {
                self.live.paused.fetch_xor(true, Relaxed);
                self.last = (Instant::now(), self.live.bytes.load(Relaxed));
            }
            H::Stop => self.live.cancel.store(true, Relaxed),
            H::Row(i, p) => {
                if let Some((d, _)) = &self.dlg {
                    if self.picks.is_empty() {
                        self.picks = vec![Pick::Skip; d.rows.len()];
                        self.focus = 0;
                    }
                    self.picks[i] = p;
                }
            }
        }
    }

    fn percent(&self) -> Option<f64> {
        let l = &self.live;
        if !l.counted.load(Relaxed) {
            return None;
        }
        let (b, ab) = (l.bytes.load(Relaxed) as f64, l.all_bytes.load(Relaxed) as f64);
        let (f, af) = (l.files.load(Relaxed) as f64, l.all_files.load(Relaxed) as f64);
        // Small files take time beyond their bytes, so files count a little too.
        let v = if ab > 0.0 { (b + f * 65536.0) / (ab + af * 65536.0) } else { f / af.max(1.0) };
        Some(v.clamp(0.0, 1.0))
    }
    fn sample(&mut self) {
        let dt = self.last.0.elapsed().as_secs_f64();
        if dt < 0.25 || self.dlg.is_some() || self.live.paused.load(Relaxed) {
            return;
        }
        let l = &self.live;
        if l.fetching.load(Relaxed) != self.fetching {
            self.fetching = !self.fetching;
            self.speeds.clear();
            self.last = (Instant::now(), l.bytes.load(Relaxed));
            return;
        }
        let n = if l.all_bytes.load(Relaxed) > 0 || !l.counted.load(Relaxed) {
            l.bytes.load(Relaxed)
        } else {
            l.files.load(Relaxed)
        };
        let v = n.saturating_sub(self.last.1) as f64 / dt;
        self.last = (Instant::now(), n);
        self.speed = if self.speeds.is_empty() { v } else { self.speed * 0.85 + v * 0.15 };
        // Downloads come in large pieces with nothing in between.
        self.speeds.push(if self.fetching { self.speed } else { v } as f32);
        if self.speeds.len() > 440 {
            // Keep the whole history by halving its detail.
            self.speeds = self.speeds.chunks(2).map(|c| c.iter().sum::<f32>() / c.len() as f32).collect();
        }
        self.fit_title();
    }
    fn fit_title(&self) {
        let t = if self.live.paused.load(Relaxed) {
            "Paused".into()
        } else {
            self.percent().map_or("Working\u{2026}".into(), |p| format!("{:.0}% complete", p * 100.0))
        };
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(wide(&t).as_ptr()));
            if let Some(b) = &self.bar {
                let _ = b.SetProgressState(
                    self.hwnd,
                    if self.live.paused.load(Relaxed) { TBPF_PAUSED } else { TBPF_NORMAL },
                );
                let _ = b.SetProgressValue(self.hwnd, (self.percent().unwrap_or(0.0) * 1000.0) as u64, 1000);
            }
        }
    }

    // ------------------------------------------------------------ drawing

    fn button(&mut self, q: R, label: &str, h: H, main: bool, focus: bool) {
        let t = self.theme;
        self.g.round(q, 4.0, if main { t.accent } else { t.field });
        if self.hover == Some(h) {
            self.g.round(q, 4.0, t.hover);
        }
        if !main {
            self.g.frame(q, 4.0, t.line, 1.0);
        }
        if focus {
            self.g.frame(q.inset(-3.0, -3.0), 6.0, t.text, 1.0);
        }
        let bright = (t.accent >> 16 & 255) * 3 + (t.accent >> 8 & 255) * 6 + (t.accent & 255) > 1500;
        self.g.text(
            label,
            q,
            F::Center,
            if !main {
                t.text
            } else if bright {
                0xff000000
            } else {
                0xffffffff
            },
        );
        self.hits.push((q, h));
    }
    fn paint(&mut self) {
        let mut c = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut c);
        }
        let epoch = self.g.epoch;
        if self.g.begin(self.hwnd, c.right as u32, c.bottom as u32, self.theme.bar).is_err() {
            return;
        }
        if self.g.epoch != epoch {
            self.bmps.iter_mut().for_each(|b| *b = None);
        }
        self.hits.clear();
        // Taken out while drawing, as both need `self`.
        match self.dlg.take() {
            Some((d, tx)) => {
                self.dialog(&d);
                self.dlg = Some((d, tx));
            }
            None => self.progress(),
        }
        self.g.end();
        if crate::access::on() {
            use crate::access::{Role, from_text, publish};
            let hits: Vec<(R, bool)> =
                self.hits.iter().map(|h| (h.0, matches!(h.1, H::Button(i) if i == self.focus))).collect();
            let v = from_text(&self.g.said.borrow(), &hits, Role::Button);
            publish(self.hwnd, "SwiftExplorer", self.s, v);
        }
        unsafe {
            let _ = ValidateRect(Some(self.hwnd), None);
        }
    }

    fn dialog(&mut self, d: &Dialog) {
        let t = self.theme;
        let (w, h) = (if d.rows.is_empty() { 480.0 } else { 640.0 }, self.height);
        let mut y = 18.0;
        let th = self.text_height(&d.title, w - 40.0, 23.0, F::Title);
        self.g.text(&d.title, r(20.0, y, w - 40.0, th + 2.0), F::Title, t.text);
        y += th + 8.0;
        if !d.text.is_empty() {
            let th = self.text_height(&d.text, w - 40.0, 17.0, F::Wrap);
            self.g.text(&d.text, r(20.0, y, w - 40.0, th + 4.0), F::Wrap, t.sub);
            y += th + 10.0;
        }
        for (i, c) in d.cards.iter().enumerate() {
            let q = r(20.0, y, w - 40.0, 76.0);
            self.g.round(q, 6.0, t.field);
            self.g.frame(q, 6.0, t.line, 1.0);
            if let Some(im) = &c.image {
                if self.bmps[i].is_none() {
                    self.bmps[i] = self.g.bitmap(im);
                }
                if let Some(b) = &self.bmps[i] {
                    let k = 56.0 / im.w.max(im.h).max(1) as f32;
                    let (iw, ih) = (im.w as f32 * k, im.h as f32 * k);
                    self.g.image(b, r(30.0 + (56.0 - iw) / 2.0, y + 10.0 + (56.0 - ih) / 2.0, iw, ih), 1.0);
                }
            }
            let mut ty = y + if c.head.is_empty() { 16.0 } else { 8.0 };
            let tw = w - 40.0 - 90.0;
            if !c.head.is_empty() {
                self.g.text(&c.head, r(100.0, ty, tw, 18.0), F::SmallLeft, t.sub);
                if let Some(n) = c.lines.get(1).filter(|n| !n.is_empty()) {
                    self.g.text(n, r(100.0, ty, tw - 10.0, 18.0), F::SmallRight, t.accent);
                }
                ty += 19.0;
            }
            self.g.text(&c.name, r(100.0, ty, tw, 20.0), F::Bold, t.text);
            self.g.text(&c.lines[0], r(100.0, ty + 20.0, tw, 18.0), F::SmallLeft, t.sub);
            y += 84.0;
        }
        if !d.rows.is_empty() {
            let lh = Self::list_height(d);
            self.scroll = self.scroll.clamp(0.0, d.rows.len() as f32 * ROW - lh);
            let area = r(20.0, y, w - 40.0, lh);
            self.g.round(area, 4.0, t.field);
            self.g.clip(area);
            let first = (self.scroll / ROW) as usize;
            for (i, c) in d.rows.iter().enumerate().skip(first).take(9) {
                let ry = y + i as f32 * ROW - self.scroll;
                self.g.text(&name_of(&c.dst.path), r(32.0, ry + 4.0, 330.0, 19.0), F::Left, t.text);
                let newer = match c.src.time.cmp(&c.dst.time) {
                    std::cmp::Ordering::Greater => "incoming is newer",
                    std::cmp::Ordering::Less => "incoming is older",
                    _ if c.src.size == c.dst.size => "same size and date",
                    _ => "same date",
                };
                let size = if c.src.size == c.dst.size {
                    format_bytes(c.src.size)
                } else {
                    format!("{} \u{2192} {}", format_bytes(c.dst.size), format_bytes(c.src.size))
                };
                self.g.text(&format!("{size}, {newer}"), r(32.0, ry + 22.0, 330.0, 17.0), F::SmallLeft, t.sub);
                let mut x = w - 20.0 - 236.0;
                for (label, p, bw) in
                    [("Replace", Pick::Replace, 74.0), ("Keep both", Pick::Both, 84.0), ("Skip", Pick::Skip, 62.0)]
                {
                    let q = r(x, ry + 9.0, bw - 4.0, 26.0);
                    x += bw;
                    if p == Pick::Replace && !c.can_replace {
                        continue;
                    }
                    let on = self.picks.get(i) == Some(&p);
                    if on {
                        self.g.round(q, 4.0, t.accent & 0x00ffffff | 0x30000000);
                        self.g.frame(q, 4.0, t.accent, 1.0);
                    } else if self.hover == Some(H::Row(i, p)) {
                        self.g.round(q, 4.0, t.hover);
                    }
                    self.g.text(label, q, F::Center, if on { t.text } else { t.sub });
                    // Only what is inside the list can be clicked.
                    if q.y >= y && q.bottom() <= y + lh {
                        self.hits.push((q, H::Row(i, p)));
                    }
                }
                self.g.fill(r(20.0, ry + ROW - 1.0, w - 40.0, 1.0), t.line);
            }
            let all = d.rows.len() as f32 * ROW;
            if all > lh {
                self.g.round(r(w - 25.0, y + self.scroll / all * lh, 3.0, lh * lh / all), 1.5, t.sub);
            }
            self.g.unclip();
            y += lh + 10.0;
        }
        if let Some(s) = d.tick {
            let b = r(20.0, y + 4.0, 16.0, 16.0);
            if self.tick {
                self.g.round(b, 3.0, t.accent);
                self.g.text("\u{E73E}", b, F::IconSmall, 0xffffffff);
            } else {
                self.g.round(b, 3.0, t.field);
                self.g.frame(b, 3.0, t.sub, 1.0);
            }
            let tw = self.g.measure(s, F::Left) + 8.0;
            self.g.text(s, r(44.0, y, tw, 24.0), F::Left, t.text);
            self.hits.push((r(16.0, y, tw + 30.0, 24.0), H::Tick));
        }
        self.g.fill(r(0.0, h - 56.0, w, 56.0), t.back);
        self.g.fill(r(0.0, h - 56.0, w, 1.0), t.line);
        let b = self.buttons_of(d);
        let widths: Vec<f32> = b.iter().map(|b| (self.g.measure(b.0, F::Center) + 32.0).max(92.0)).collect();
        let mut x = w - 20.0 - widths.iter().sum::<f32>() - 8.0 * (b.len() as f32 - 1.0);
        for (i, (l, _)) in b.iter().enumerate() {
            self.button(r(x, h - 44.0, widths[i], 32.0), l, H::Button(i), i == 0, i == self.focus && i > 0);
            x += widths[i] + 8.0;
        }
    }

    fn progress(&mut self) {
        let t = self.theme;
        let w = 480.0;
        let l = self.live.clone();
        let paused = l.paused.load(Relaxed);
        let stopping = l.stopped();
        self.g.text(&l.head.lock().unwrap(), r(20.0, 14.0, w - 40.0, 20.0), F::Left, t.sub);
        let p = self.percent();
        let head = if stopping {
            "Stopping\u{2026}".into()
        } else if paused {
            "Paused".into()
        } else {
            p.map_or("Counting\u{2026}".into(), |p| format!("{:.0}% complete", p * 100.0))
        };
        self.g.text(&head, r(20.0, 36.0, 280.0, 26.0), F::Title, t.text);
        if !l.fetching.load(Relaxed) {
            let label = if paused { "Continue" } else { "Pause" };
            self.button(r(w - 196.0, 34.0, 84.0, 28.0), label, H::Pause, false, false);
        }
        self.button(r(w - 104.0, 34.0, 84.0, 28.0), "Cancel", H::Stop, false, false);
        let q = r(20.0, 74.0, w - 40.0, 78.0);
        self.g.round(q, 4.0, t.field);
        self.g.clip(q);
        let done = p.unwrap_or(0.0) as f32;
        self.g.fill(r(q.x, q.y, q.w * done, q.h), t.accent & 0x00ffffff | 0x28000000);
        if self.speeds.len() > 1 && p.is_some() {
            // The curve ends where the progress does.
            let top = self.speeds.iter().copied().fold(1.0, f32::max) * 1.25;
            let n = self.speeds.len();
            let at = |i: usize| (q.x + q.w * done * i as f32 / (n - 1) as f32, q.bottom() - q.h * self.speeds[i] / top);
            for i in 1..n {
                self.g.line(at(i - 1), at(i), t.accent);
            }
        }
        self.g.unclip();
        self.g.frame(q, 4.0, t.line, 1.0);
        self.g.fill(r(q.x, q.bottom() - 3.0, q.w * done, 3.0), if paused { 0xffd0a000 } else { t.accent });
        let (b, ab) = (l.bytes.load(Relaxed), l.all_bytes.load(Relaxed));
        let (f, af) = (l.files.load(Relaxed), l.all_files.load(Relaxed));
        let bytes = ab > 0 || !l.counted.load(Relaxed);
        let speed = if bytes {
            format!("{}/s", format_bytes(self.speed as u64))
        } else {
            format!("{} items/s", num(self.speed as u64))
        };
        let left = if bytes { ab.saturating_sub(b) } else { af.saturating_sub(f) };
        let known = l.counted.load(Relaxed);
        let rest = if !known || paused || self.speed < 1.0 || self.speeds.len() < 4 {
            "working it out".into()
        } else {
            time_left(left as f64 / self.speed)
        };
        let items = if known {
            format!(
                "{}{}",
                num(af.saturating_sub(f)),
                if ab > 0 { format!(" ({})", format_bytes(ab.saturating_sub(b))) } else { String::new() }
            )
        } else {
            "counting".into()
        };
        for (i, (k, v)) in
            [("Now", l.name.lock().unwrap().clone()), ("Speed", speed), ("Time left", rest), ("Items left", items)]
                .iter()
                .enumerate()
        {
            let y = 162.0 + i as f32 * 22.0;
            self.g.text(k, r(20.0, y, 90.0, 20.0), F::Left, t.sub);
            self.g.text(v, r(110.0, y, w - 130.0, 20.0), F::Left, t.text);
        }
    }

    /// True when the window should be redrawn.
    fn handle(&mut self, m: u32, wp: WPARAM, lp: LPARAM) -> bool {
        let (x, y) = ((lp.0 & 0xffff) as i16 as f32 / self.s, (lp.0 >> 16 & 0xffff) as i16 as f32 / self.s);
        let at = |w: &Win| w.hits.iter().rev().find(|h| h.0.has(x, y)).map(|h| h.1);
        match m {
            WM_MOUSEMOVE => {
                let h = at(self);
                let new = h != self.hover;
                self.hover = h;
                return new;
            }
            WM_LBUTTONUP => {
                if let Some(h) = at(self) {
                    self.click(h);
                }
            }
            WM_MOUSEWHEEL => self.scroll -= (wp.0 >> 16) as i16 as f32 / 120.0 * ROW * 2.0,
            WM_KEYDOWN => {
                let n = self.buttons().len().max(1);
                match VIRTUAL_KEY(wp.0 as u16) {
                    VK_ESCAPE if self.dlg.is_some() => self.answer(0),
                    VK_RETURN if self.dlg.is_some() => self.click(H::Button(self.focus)),
                    VK_SPACE if self.dlg.is_some() => {
                        if self.focus == 0 && self.dlg.as_ref().is_some_and(|d| d.0.tick.is_some()) {
                            self.click(H::Tick)
                        } else {
                            self.click(H::Button(self.focus))
                        }
                    }
                    VK_TAB if unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0 => self.focus = (self.focus + n - 1) % n,
                    VK_TAB | VK_RIGHT => self.focus = (self.focus + 1) % n,
                    VK_LEFT => self.focus = (self.focus + n - 1) % n,
                    _ => return false,
                }
            }
            WM_CLOSE => {
                if self.dlg.is_some() {
                    self.answer(0)
                } else {
                    self.live.cancel.store(true, Relaxed)
                }
            }
            WM_DPICHANGED => {
                self.s = (wp.0 & 0xffff) as f32 / 96.0;
                self.g.scale = self.s;
                self.fit();
            }
            _ => return false,
        }
        true
    }
}

/// New questions, the end, and progress. Runs without holding the state while
/// the window is shown or hidden, because that sends messages.
fn tick(h: HWND) {
    enum Then {
        Nothing,
        Question,
        Progress,
        Hide,
    }
    let then = WIN.with(|w| {
        let Ok(mut w) = w.try_borrow_mut() else { return Then::Nothing };
        let Some(w) = w.as_mut() else { return Then::Nothing };
        let shown = unsafe { IsWindowVisible(h).as_bool() };
        if w.dlg.is_none() {
            match w.rx.try_recv() {
                Ok(Event::Ask(d, r)) => w.take(d, r),
                Ok(Event::Done(d)) => {
                    w.done = Some(d);
                    return Then::Hide;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    w.done = Some(OpDone { undo: vec![], created: vec![], error: Some(err(1223)) });
                    return Then::Hide;
                }
                Err(_) => {}
            }
        }
        if w.dlg.is_some() {
            if let Some(b) = &w.bar
                && w.live.files.load(Relaxed) > 0
            {
                unsafe {
                    let _ = b.SetProgressState(h, TBPF_ERROR);
                }
            }
            return if shown && w.show_at.is_none() && w.hits.iter().any(|h| matches!(h.1, H::Button(_))) {
                Then::Nothing
            } else {
                Then::Question
            };
        }
        w.sample();
        match w.show_at {
            Some(t) if Instant::now() >= t => {
                w.show_at = None;
                w.fit();
                Then::Progress
            }
            Some(_) => {
                if shown {
                    Then::Hide
                } else {
                    Then::Nothing
                }
            }
            None => {
                unsafe {
                    let _ = InvalidateRect(Some(h), None, false);
                }
                Then::Nothing
            }
        }
    });
    unsafe {
        match then {
            Then::Question => {
                let _ = ShowWindow(h, SW_SHOW);
                let _ = SetForegroundWindow(h);
                let _ = InvalidateRect(Some(h), None, false);
                let _ = UpdateWindow(h);
            }
            Then::Progress => {
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                let _ = InvalidateRect(Some(h), None, false);
            }
            Then::Hide => {
                let _ = ShowWindow(h, SW_HIDE);
            }
            Then::Nothing => {}
        }
    }
}

unsafe extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(r) = crate::access::message(h, m, wp, lp) {
        return r;
    }
    unsafe {
        match m {
            WM_TIMER => {
                tick(h);
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_NCDESTROY => {
                WIN.with(|w| {
                    if let Ok(mut w) = w.try_borrow_mut()
                        && let Some(w) = w.as_mut()
                    {
                        w.dead = true;
                    }
                });
                PostMessageW(None, WM_NULL, WPARAM(0), LPARAM(0)).ok();
                return DefWindowProcW(h, m, wp, lp);
            }
            _ => {}
        }
        let used = WIN.with(|w| {
            let Ok(mut w) = w.try_borrow_mut() else { return false };
            let Some(w) = w.as_mut() else { return false };
            if m == WM_PAINT {
                w.paint();
                return true;
            }
            let used = w.handle(m, wp, lp);
            if used {
                let _ = InvalidateRect(Some(h), None, false);
            }
            used
        });
        if used {
            if m != WM_PAINT {
                tick(h);
            }
            return LRESULT(0);
        }
        DefWindowProcW(h, m, wp, lp)
    }
}
