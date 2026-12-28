//! Our own Properties window. It appears at once with what is known, and the
//! slower facts (contents of folders, details, signature) fill in from
//! background threads. Nothing is changed before OK or Apply.
use crate::engine::{format_bytes, format_time, wide};
use crate::gfx::{F, Gfx, R, Theme, r};
use crate::info::{self, *};
use crate::menu::{self, Kind, Menu, Row};
use crate::shell::{self, Image, Op, Pidl, com_init};
use crate::versions::Version;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::SetWindowTheme;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{PCWSTR, w};

const W: f32 = 460.0;
const H: f32 = 640.0;
const TOP: f32 = 48.0;
const WM_GOT: u32 = WM_APP + 1;
const WM_EDIT_KEY: u32 = WM_APP + 2;

const NAME: usize = 1;
const TARGET: usize = 2;
const ARGS: usize = 3;
const START: usize = 4;
const COMMENT: usize = 5;
const ACCOUNT: usize = 6;
const VALUE: usize = 7;

/// Label, attribute bit, ticked when the bit is clear.
const CHECKS: [(&str, u32, bool); 5] = [
    ("Read-only", READONLY, false),
    ("Hidden", HIDDEN, false),
    ("Ready for archiving", 0x20, false),
    ("Compressed to save space", COMPRESSED, false),
    ("Searchable by content", NOT_INDEXED, true),
];
const COMPAT: [(&str, &str); 5] = [
    ("Run this program as an administrator", "RUNASADMIN"),
    ("Let the program do its own display scaling", "HIGHDPIAWARE"),
    ("Disable full-screen optimisations", "DISABLEDXMAXIMIZEDWINDOWEDMODE"),
    ("Reduced colour mode (256 colours)", "256COLOR"),
    ("Run in 640 × 480 screen resolution", "640X480"),
];
const MODES: [(&str, &str); 5] = [
    ("Off", ""),
    ("Windows 8", "WIN8RTM"),
    ("Windows 7", "WIN7RTM"),
    ("Windows Vista (Service Pack 2)", "VISTASP2"),
    ("Windows XP (Service Pack 3)", "WINXPSP3"),
];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Page {
    General,
    Shortcut,
    Compat,
    Security,
    Details,
    Sharing,
    Tools,
    Custom,
    Versions,
}
#[derive(Clone, PartialEq, Debug)]
enum H {
    Page(usize),
    Check(usize),
    Deep,
    Unblock,
    Ok,
    Cancel,
    Apply,
    Admin,
    Defaults,
    Who(usize),
    Grid(usize, bool),
    AddWho,
    RemoveWho,
    Detail(usize),
    Show,
    OpenTarget,
    Compat(usize),
    Mode,
    CheckDisk,
    Optimise,
    CleanUp,
    Share,
    SharedFolders,
    PickIcon,
    UsualIcon,
    Version(usize),
    /// Open, put back, save beside.
    With(u8),
    /// Text that right-click copies.
    Text(String),
}
enum Todo {
    Menu(Vec<Row>, POINT),
    Close,
    Admin,
    PickIcon,
    Share,
}
enum Got {
    Basic(Box<Result<(Basic, u32), String>>),
    Icon(Option<Image>),
    Count(Count, bool),
    Details(Result<Vec<Detail>, String>),
    Security(Result<Security, String>),
    Link(Link),
    Compat(Vec<String>),
    Signed(Option<String>),
    Shares(Vec<String>),
    /// What was found, whether more is on its way, and why something is missing.
    Versions(Vec<Version>, bool, Option<String>),
    Restored(Option<String>),
    Applied {
        errors: Vec<(bool, String)>,
        paths: Vec<String>,
        close: bool,
    },
}

struct Props {
    hwnd: HWND,
    g: Gfx,
    theme: Theme,
    s: f32,
    paths: Vec<String>,
    pages: Vec<Page>,
    cur: usize,
    hits: Vec<(R, H)>,
    hover: Option<H>,
    scroll: f32,
    icon: Option<Image>,
    bmp: Option<ID2D1Bitmap>,
    basic: Option<Result<(Basic, u32), String>>,
    count: Count,
    counted: bool,
    details: Option<Result<Vec<Detail>, String>>,
    security: Option<Result<Security, String>>,
    signed: Option<String>,
    shares: Option<Vec<String>>,
    versions: Option<Vec<Version>>,
    version: usize,
    // Changes waiting for OK.
    attrs: HashMap<u32, bool>,
    deep: bool,
    unblock: bool,
    values: HashMap<usize, String>,
    editing: Option<usize>,
    who: usize,
    changed_who: Vec<Vec<u8>>,
    link: Option<Link>,
    show: i32,
    compat: Vec<String>,
    old_compat: Vec<String>,
    edits: [HWND; 8],
    shown: [bool; 8],
    font: HFONT,
    note: String,
    /// In the Recycle Bin, and where it was before.
    binned: bool,
    origin: Option<String>,
    denied: bool,
    busy: bool,
    tx: Sender<Got>,
    rx: Receiver<Got>,
    cancel: Arc<AtomicBool>,
    todo: Vec<Todo>,
    start: Instant,
    log: bool,
    painted: bool,
}

struct Shared {
    theme: Theme,
    brush: HBRUSH,
    p: RefCell<Props>,
}

thread_local! {
    static OPEN: RefCell<HashMap<isize, Rc<Shared>>> = RefCell::new(HashMap::new());
    static ALONE: Cell<bool> = const { Cell::new(false) };
}

/// Show properties for paths. Returns at once.
/// `versions`: with the page of earlier versions in front.
pub fn open(owner: Option<HWND>, paths: Vec<String>, like: Gfx, theme: Theme, log: bool, versions: bool) {
    let start = Instant::now();
    if paths.is_empty() {
        return;
    }
    unsafe {
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: inst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: shell::app_icon(false),
            hIconSm: shell::app_icon(true),
            lpszClassName: w!("SwiftProps"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let name = leaf(&paths[0]);
        let title = if paths.len() == 1 {
            format!("{name} properties")
        } else {
            format!("{name} and {} more: properties", paths.len() - 1)
        };
        let style = WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
        let dpi = owner.map_or_else(|| GetDpiForSystem(), |o| GetDpiForWindow(o));
        let s = dpi as f32 / 96.0;
        let mut q = RECT { left: 0, top: 0, right: (W * s) as i32, bottom: (H * s) as i32 };
        let _ = AdjustWindowRectExForDpi(&mut q, style, false, WS_EX_DLGMODALFRAME, dpi);
        let (cw, ch) = (q.right - q.left, q.bottom - q.top);
        let mut at = POINT { x: 120, y: 80 };
        if let Some(o) = owner {
            let mut b = RECT::default();
            let _ = GetWindowRect(o, &mut b);
            let step = OPEN.with(|o| o.borrow().len() as i32 % 8) * 28;
            at =
                POINT { x: b.left + (b.right - b.left - cw) / 2 + step, y: b.top + (b.bottom - b.top - ch) / 2 + step };
        }
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut mi);
        let a = mi.rcWork;
        let (x, y) = (at.x.clamp(a.left, (a.right - cw).max(a.left)), at.y.clamp(a.top, (a.bottom - ch).max(a.top)));
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            w!("SwiftProps"),
            PCWSTR(wide(&title).as_ptr()),
            style,
            x,
            y,
            cw,
            ch,
            owner,
            None,
            Some(inst.into()),
            None,
        ) else {
            return;
        };
        let d = windows_core::BOOL(theme.dark as i32);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &d as *const _ as _, 4);
        let c = theme.field;
        let brush = CreateSolidBrush(COLORREF((c & 0xff) << 16 | c & 0xff00 | (c >> 16) & 0xff));
        let (tx, rx) = channel();
        let one = paths.len() == 1;
        let l = paths[0].to_lowercase();
        let on_disk = paths.iter().all(|p| !p.starts_with("::"));
        let mut pages = vec![Page::General];
        if one && l.ends_with(".lnk") {
            pages.push(Page::Shortcut);
        }
        if one && [".exe", ".bat", ".cmd", ".msi"].iter().any(|e| l.ends_with(e)) {
            pages.push(Page::Compat);
        }
        if one && on_disk {
            pages.push(Page::Security);
        }
        if one && paths[0].len() > 3 {
            pages.push(Page::Details);
        }
        let local = l.as_bytes().get(1) == Some(&b':');
        if one && local && paths[0].len() == 3 {
            pages.push(Page::Tools);
        }
        if one && local && std::path::Path::new(&paths[0]).is_dir() {
            pages.push(Page::Sharing);
            if paths[0].len() > 3 {
                pages.push(Page::Custom);
            }
        }
        if one && on_disk {
            pages.push(Page::Versions);
        }
        // Of deleted things there is only what they were and where.
        let binned = paths[0].to_lowercase().contains(r"\$recycle.bin\");
        if binned {
            pages = vec![Page::General];
        }
        let origin = if binned && one { crate::files::bin_origin(&paths[0]) } else { None };
        let mut g = like;
        g.scale = s;
        let mut p = Props {
            hwnd,
            g,
            theme,
            s,
            paths,
            pages,
            cur: 0,
            hits: vec![],
            hover: None,
            scroll: 0.0,
            icon: None,
            bmp: None,
            basic: None,
            count: Default::default(),
            counted: false,
            details: None,
            security: None,
            signed: None,
            shares: None,
            versions: None,
            version: 0,
            attrs: HashMap::new(),
            deep: false,
            unblock: false,
            values: HashMap::new(),
            editing: None,
            who: 0,
            changed_who: vec![],
            link: None,
            show: 1,
            compat: vec![],
            old_compat: vec![],
            edits: [HWND::default(); 8],
            shown: [false; 8],
            font: CreateFontW(
                -(12.5 * s).round() as i32,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                w!("Segoe UI Variable Text"),
            ),
            note: String::new(),
            binned,
            origin,
            denied: false,
            busy: false,
            tx,
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            todo: vec![],
            start,
            log,
            painted: false,
        };
        p.make_edits();
        // One lookup is far quicker than showing an empty window first.
        if p.paths.len() == 1 && info::is_quick(&p.paths[0]) {
            let b = info::basic(&p.paths[0]).map(|b| (b, 0)).map_err(|e| e.message().trim().to_string());
            p.take(Got::Basic(Box::new(b)));
        }
        p.load();
        if versions && p.pages.last() == Some(&Page::Versions) {
            p.turn_to(p.pages.len() - 1);
        }
        OPEN.with(|o| o.borrow_mut().insert(hwnd.0 as isize, Rc::new(Shared { theme, brush, p: RefCell::new(p) })));
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
    }
}

/// `--props`: just this window, for changes that need administrator rights.
pub fn run_alone(paths: Vec<String>, log: bool) -> windows_core::Result<()> {
    com_init();
    ALONE.set(true);
    open(None, paths, Gfx::new()?, Theme::new(shell::dark_mode(), shell::accent()), log, false);
    unsafe {
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
    menu::finish();
    Ok(())
}

fn leaf(p: &str) -> String {
    if let Some(o) = crate::files::bin_origin(p) {
        return leaf(&o);
    }
    if p.starts_with("::") {
        return Pidl::parse(p)
            .ok()
            .and_then(|p| p.name(windows::Win32::UI::Shell::SIGDN_NORMALDISPLAY))
            .unwrap_or_else(|| p.into());
    }
    p.trim_end_matches('\\').rsplit('\\').next().unwrap_or(p).to_string()
}

/// What several items have in common, and the attribute bits they differ in.
fn merge(all: Vec<Basic>) -> Option<(Basic, u32)> {
    let mut i = all.into_iter();
    let mut m = i.next()?;
    let (mut any, mut every) = (m.attrs, m.attrs);
    let mut kinds = 1;
    for b in i {
        any |= b.attrs;
        every &= b.attrs;
        m.size += b.size;
        m.disk += b.disk;
        m.dir |= b.dir;
        if b.type_name != m.type_name {
            kinds = 2;
        }
        m.blocked |= b.blocked;
        (m.created, m.modified, m.accessed) = (0, 0, 0);
    }
    m.type_name = if kinds == 1 { format!("All of type {}", m.type_name) } else { "Several types".into() };
    m.opens_with.clear();
    m.attrs = every;
    Some((m, any & !every))
}

struct Changes {
    paths: Vec<String>,
    attrs: (u32, u32),
    deep: bool,
    unblock: bool,
    values: Vec<(PROPERTYKEY, String)>,
    who: Vec<Who>,
    link: Option<(Link, Link)>,
    compat: Option<Vec<String>>,
    rename: Option<String>,
    label: Option<String>,
    close: bool,
}

impl Props {
    // ------------------------------------------------------------ loading

    fn job(&self, f: impl FnOnce(&dyn Fn(Got)) + Send + 'static) {
        let (tx, h) = (self.tx.clone(), self.hwnd.0 as isize);
        std::thread::spawn(move || {
            com_init();
            f(&|g| {
                if tx.send(g).is_ok() {
                    unsafe {
                        let _ = PostMessageW(Some(HWND(h as _)), WM_GOT, WPARAM(0), LPARAM(0));
                    }
                }
            });
        });
    }

    fn load(&mut self) {
        let one = self.paths.len() == 1;
        let p = self.paths[0].clone();
        let px = (40.0 * self.s) as i32;
        let has = |k| self.pages.contains(&k);
        if self.basic.is_none() {
            let v = self.paths.clone();
            self.job(move |say| {
                if v[0].starts_with("::") {
                    return say(Got::Basic(Box::new(Ok((
                        Basic { type_name: "System folder".into(), ..Default::default() },
                        0,
                    )))));
                }
                let mut err = String::new();
                let all: Vec<Basic> =
                    v.iter().filter_map(|p| info::basic(p).map_err(|e| err = e.message().trim().into()).ok()).collect();
                let m = if all.len() == 1 { all.into_iter().next().map(|b| (b, 0)) } else { merge(all) };
                say(Got::Basic(Box::new(m.ok_or(err))));
            });
        }
        let q = p.clone();
        self.job(move |say| {
            say(Got::Icon(shell::item_from_path(&q).ok().and_then(|i| shell::image(&i, px, false, false))))
        });
        if has(Page::Security) {
            let q = p.clone();
            self.job(move |say| say(Got::Security(info::security(&q).map_err(|e| e.message().trim().into()))));
        }
        if has(Page::Shortcut) {
            let q = p.clone();
            self.job(move |say| {
                if let Ok(l) = info::link(&q) {
                    say(Got::Link(l));
                }
            });
        }
        if has(Page::Compat) {
            say_compat(self, &p);
        }
        if has(Page::Details) {
            let q = p.clone();
            self.job(move |say| say(Got::Details(info::details(&q).map_err(|e| e.message().trim().into()))));
        }
        if has(Page::Sharing) {
            let q = p.clone();
            self.job(move |say| say(Got::Shares(info::shares(&q))));
        }
        let l = p.to_lowercase();
        let online = matches!(&self.basic, Some(Ok((b, _))) if b.attrs & crate::cloud::ATTR_RECALL_ON_DATA != 0);
        if one
            && !online
            && [".exe", ".dll", ".sys", ".msi", ".cat", ".cab", ".ocx", ".ps1", ".msix", ".appx"]
                .iter()
                .any(|e| l.ends_with(e))
        {
            self.job(move |say| say(Got::Signed(info::signer(&p))));
        }
    }

    fn count_up(&mut self) {
        let (v, stop) = (self.paths.clone(), self.cancel.clone());
        let (tx, h) = (self.tx.clone(), self.hwnd.0 as isize);
        std::thread::spawn(move || {
            let tx = std::sync::Mutex::new(tx);
            let say = |c, done| {
                let _ = tx.lock().unwrap().send(Got::Count(c, done));
                unsafe {
                    let _ = PostMessageW(Some(HWND(h as _)), WM_GOT, WPARAM(0), LPARAM(0));
                }
            };
            let c = info::count(&v, &stop, &|c| say(c, false));
            if !stop.load(Relaxed) {
                say(c, true);
            }
        });
    }

    fn take(&mut self, g: Got) {
        match g {
            Got::Basic(b) => {
                if let Ok((b, _)) = &*b {
                    let many = self.paths.len() > 1;
                    if (b.dir || many) && b.drive.is_none() && !self.paths[0].starts_with("::") {
                        self.counted = false;
                        self.count_up();
                    } else {
                        self.counted = true;
                    }
                    if !many {
                        self.set_text(
                            NAME,
                            &b.drive.as_ref().map_or_else(|| leaf(&self.paths[0]), |d| d.label.clone()),
                        );
                    }
                }
                self.basic = Some(*b);
            }
            Got::Icon(i) => (self.icon, self.bmp) = (i, None),
            Got::Count(c, done) => (self.count, self.counted) = (c, done),
            Got::Details(d) => {
                // The rows can differ from before, so changes follow their property.
                let old = self.details.replace(d);
                if let (Some(Ok(old)), Some(Ok(new))) = (&old, &self.details) {
                    let at = |i: usize| {
                        old.get(i)
                            .and_then(|o| new.iter().position(|n| n.key.is_some() && n.key == o.key && n.editable))
                    };
                    self.values =
                        std::mem::take(&mut self.values).into_iter().filter_map(|(i, v)| Some((at(i)?, v))).collect();
                    self.editing = self.editing.and_then(at);
                } else {
                    (self.editing, self.values) = (None, HashMap::new());
                }
            }
            Got::Security(s) => {
                self.security = Some(s);
                self.changed_who.clear();
                self.who = 0;
            }
            Got::Link(l) => {
                for (id, t) in [(TARGET, &l.target), (ARGS, &l.args), (START, &l.start_in), (COMMENT, &l.comment)] {
                    self.set_text(id, t);
                }
                self.show = l.show;
                self.link = Some(l);
            }
            Got::Compat(c) => (self.compat, self.old_compat) = (c.clone(), c),
            Got::Shares(s) => self.shares = Some(s),
            Got::Versions(v, more, why) => {
                // The one picked stays picked when others arrive.
                let had = self.versions.take().and_then(|o| o.into_iter().nth(self.version));
                self.version = had.and_then(|h| v.iter().position(|x| *x == h)).unwrap_or(0);
                self.versions = (!more || !v.is_empty()).then_some(v);
                if let Some(w) = why {
                    self.note = w;
                }
            }
            Got::Restored(e) => {
                self.busy = false;
                self.note = e.unwrap_or_default();
                self.load();
                self.find_versions();
            }
            Got::Signed(s) => self.signed = s,
            Got::Applied { errors, paths, close } => {
                self.busy = false;
                self.paths = paths;
                self.denied = errors.iter().any(|e| e.0);
                self.note = errors.first().map(|e| e.1.clone()).unwrap_or_default();
                if errors.is_empty() && close {
                    self.todo.push(Todo::Close);
                    return;
                }
                if errors.is_empty() {
                    self.attrs.clear();
                    self.values.clear();
                    (self.unblock, self.deep) = (false, false);
                }
                self.basic = None;
                self.load();
            }
        }
        if self.log
            && self.basic.is_some()
            && self.counted
            && self.painted
            && (self.details.is_some() || !self.pages.contains(&Page::Details))
        {
            println!("properties complete {:.1} ms", self.start.elapsed().as_secs_f64() * 1000.0);
            self.log = false;
        }
    }

    // ------------------------------------------------------------ text boxes

    fn make_edits(&mut self) {
        unsafe {
            let inst = GetModuleHandleW(None).unwrap_or_default();
            for id in NAME..=VALUE {
                let h = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("EDIT"),
                    w!(""),
                    WS_CHILD | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                    0,
                    0,
                    10,
                    10,
                    Some(self.hwnd),
                    Some(HMENU(id as _)),
                    Some(inst.into()),
                    None,
                )
                .unwrap_or_default();
                let _ = SetWindowSubclass(h, Some(edit_proc), id, self.hwnd.0 as usize);
                SendMessageW(h, WM_SETFONT, Some(WPARAM(self.font.0 as usize)), Some(LPARAM(0)));
                let _ = SetWindowTheme(
                    h,
                    if self.theme.dark { w!("DarkMode_Explorer") } else { w!("Explorer") },
                    PCWSTR::null(),
                );
                self.edits[id] = h;
            }
        }
    }
    fn set_text(&self, id: usize, s: &str) {
        unsafe {
            let _ = SetWindowTextW(self.edits[id], PCWSTR(wide(s).as_ptr()));
        }
    }
    fn get_text(&self, id: usize) -> String {
        let mut b = vec![0u16; 4096];
        let n = unsafe { GetWindowTextW(self.edits[id], &mut b) };
        String::from_utf16_lossy(&b[..n.max(0) as usize])
    }
    /// Frame a text box at `q` and keep it shown this frame.
    fn edit(&mut self, id: usize, q: R) {
        self.g.round(q, 4.0, self.theme.field);
        self.g.frame(q, 4.0, self.theme.line, 1.0);
        let k = |v: f32| (v * self.s).round() as i32;
        let i = r(q.x + 7.0, q.y + 5.0, q.w - 14.0, q.h - 9.0);
        self.shown[id] = true;
        unsafe {
            let mut c = RECT::default();
            let _ = GetWindowRect(self.edits[id], &mut c);
            let mut p = POINT { x: c.left, y: c.top };
            let _ = ScreenToClient(self.hwnd, &mut p);
            if (p.x, p.y, c.right - c.left, c.bottom - c.top) != (k(i.x), k(i.y), k(i.w), k(i.h)) {
                let _ =
                    SetWindowPos(self.edits[id], None, k(i.x), k(i.y), k(i.w), k(i.h), SWP_NOZORDER | SWP_NOACTIVATE);
            }
            if !IsWindowVisible(self.edits[id]).as_bool() {
                let _ = ShowWindow(self.edits[id], SW_SHOWNA);
            }
        }
    }

    // ------------------------------------------------------------ drawing

    fn page(&self) -> Page {
        self.pages[self.cur]
    }
    fn hot(&self, h: &H) -> bool {
        self.hover.as_ref() == Some(h)
    }
    fn button(&mut self, q: R, label: &str, h: H, on: bool, main: bool) {
        let t = self.theme;
        self.g.round(q, 4.0, if main && on { t.accent } else { t.field });
        if on && self.hot(&h) {
            self.g.round(q, 4.0, t.hover);
        }
        if !main || !on {
            self.g.frame(q, 4.0, t.line, 1.0);
        }
        let bright = (t.accent >> 16 & 255) * 3 + (t.accent >> 8 & 255) * 6 + (t.accent & 255) > 1500;
        self.g.text(
            label,
            q,
            F::Center,
            if !on {
                t.sub & 0x80ffffff
            } else if main {
                if bright { 0xff000000 } else { 0xffffffff }
            } else {
                t.text
            },
        );
        if on {
            self.hits.push((q, h));
        }
    }
    /// `on`: None draws the "some of them" mark.
    fn check(&mut self, x: f32, y: f32, label: &str, on: Option<bool>, enabled: bool, h: H) {
        let t = self.theme;
        let b = r(x, y + 4.0, 16.0, 16.0);
        let dim = |c: u32| if enabled { c } else { c & 0x00ffffff | 0x70000000 };
        if on == Some(false) {
            self.g.round(b, 3.0, t.field);
            self.g.frame(b, 3.0, dim(t.sub), 1.0);
        } else {
            self.g.round(b, 3.0, dim(t.accent));
            self.g.text(if on.is_none() { "\u{E738}" } else { "\u{E73E}" }, b, F::IconSmall, 0xffffffff);
        }
        let w = if label.is_empty() { 0.0 } else { self.g.measure(label, F::Left) + 10.0 };
        self.g.text(label, r(x + 24.0, y, w, 24.0), F::Left, dim(t.text));
        if enabled {
            self.hits.push((r(x - 4.0, y, 28.0 + w, 24.0), h));
        }
    }
    fn row(&mut self, y: &mut f32, k: &str, v: &str) {
        let q = r(134.0, *y, W - 154.0, 24.0);
        self.g.text(k, r(20.0, *y, 112.0, 24.0), F::Left, self.theme.sub);
        self.g.text(v, q, F::Left, self.theme.text);
        if !v.is_empty() {
            self.hits.push((q, H::Text(v.into())));
        }
        *y += 25.0;
    }
    fn rule(&self, y: &mut f32) {
        self.g.fill(r(20.0, *y + 6.0, W - 40.0, 1.0), self.theme.line);
        *y += 13.0;
    }

    fn paint(&mut self) {
        let mut ps = PAINTSTRUCT::default();
        let mut c = RECT::default();
        unsafe {
            BeginPaint(self.hwnd, &mut ps);
            let _ = GetClientRect(self.hwnd, &mut c);
        }
        let epoch = self.g.epoch;
        if self.g.begin(self.hwnd, c.right as u32, c.bottom as u32, self.theme.bar).is_ok() {
            self.hits.clear();
            self.shown = [false; 8];
            self.tabs();
            match self.page() {
                Page::General => self.general(),
                Page::Shortcut => self.shortcut(),
                Page::Compat => self.compat(),
                Page::Security => self.security(),
                Page::Details => self.details(),
                Page::Sharing => self.sharing(),
                Page::Tools => self.tools(),
                Page::Custom => self.custom(),
                Page::Versions => self.versions(),
            }
            self.foot();
            self.g.end();
            if crate::access::on() {
                use crate::access::{Role, from_text, publish};
                let hits: Vec<(R, bool)> =
                    self.hits.iter().filter(|h| !matches!(h.1, H::Text(_))).map(|h| (h.0, false)).collect();
                let v = from_text(&self.g.said.borrow(), &hits, Role::Button);
                publish(self.hwnd, &format!("{} properties", leaf(&self.paths[0])), self.s, v);
            }
            for id in NAME..=VALUE {
                if !self.shown[id] {
                    unsafe {
                        let _ = ShowWindow(self.edits[id], SW_HIDE);
                    }
                }
            }
        }
        if self.g.epoch != epoch {
            self.bmp = None;
        }
        unsafe {
            let _ = EndPaint(self.hwnd, &ps);
        }
        if !self.painted {
            self.painted = true;
            if self.log {
                println!("properties on screen {:.1} ms", self.start.elapsed().as_secs_f64() * 1000.0);
                self.todo.push(Todo::Menu(vec![], POINT::default())); // checks for completion below
            }
        }
    }

    fn tabs(&mut self) {
        let t = self.theme;
        let mut x = 14.0;
        for i in 0..self.pages.len() {
            let l = match self.pages[i] {
                Page::General => "General",
                Page::Shortcut => "Shortcut",
                Page::Compat => "Compatibility",
                Page::Security => "Security",
                Page::Details => "Details",
                Page::Sharing => "Sharing",
                Page::Tools => "Tools",
                Page::Custom => "Customise",
                Page::Versions => "Versions",
            };
            let w = self.g.measure(l, F::Left)
                + if self.pages.len() > 5 {
                    12.0
                } else if self.pages.len() > 4 {
                    16.0
                } else {
                    22.0
                };
            let q = r(x, 8.0, w, 30.0);
            if i != self.cur && self.hot(&H::Page(i)) {
                self.g.round(q, 4.0, t.hover);
            }
            self.g.text(l, q, F::Center, if i == self.cur { t.text } else { t.sub });
            if i == self.cur {
                self.g.round(r(x + 11.0, 36.0, w - 22.0, 3.0), 1.5, t.accent);
            }
            self.hits.push((q, H::Page(i)));
            x += w + 2.0;
        }
        self.g.fill(r(0.0, 42.0, W, 1.0), t.line);
    }

    fn foot(&mut self) {
        let y = H - 46.0;
        self.g.fill(r(0.0, y - 10.0, W, 1.0), self.theme.line);
        let dirty = self.dirty();
        let on = !self.busy;
        self.button(r(W - 300.0, y, 90.0, 32.0), "OK", H::Ok, on, true);
        self.button(r(W - 204.0, y, 90.0, 32.0), "Cancel", H::Cancel, on, false);
        self.button(r(W - 108.0, y, 90.0, 32.0), "Apply", H::Apply, on && dirty, false);
        if self.busy {
            self.g.text("Applying…", r(20.0, y, 120.0, 32.0), F::SmallLeft, self.theme.sub);
        }
        if !self.note.is_empty() {
            let (n, red) = (self.note.clone(), if self.theme.dark { 0xffff99a4 } else { 0xffc42b1c });
            self.g.round(r(12.0, y - 62.0, W - 24.0, 46.0), 4.0, self.theme.field);
            self.g.text(&n, r(22.0, y - 58.0, W - if self.denied { 200.0 } else { 44.0 }, 38.0), F::Wrap, red);
            if self.denied {
                self.button(r(W - 172.0, y - 54.0, 150.0, 30.0), "Try as administrator", H::Admin, true, false);
            }
        }
    }

    fn general(&mut self) {
        let mut y = TOP + 8.0;
        if self.bmp.is_none()
            && let Some(i) = &self.icon
        {
            self.bmp = self.g.bitmap(i);
        }
        if let Some(b) = &self.bmp {
            self.g.image(b, r(20.0, y, 40.0, 40.0), 1.0);
        }
        let b = match self.basic.clone() {
            None => return,
            Some(Err(e)) => return self.g.text(&e, r(134.0, y, W - 150.0, 60.0), F::Wrap, self.theme.sub),
            Some(Ok(b)) => b,
        };
        let (b, mixed) = b;
        let many = self.paths.len() > 1;
        let system = self.paths[0].starts_with("::");
        if many || system || self.binned {
            let s = if system || !many {
                leaf(&self.paths[0])
            } else if self.counted {
                inside(self.count.files, self.count.folders)
            } else {
                format!("{} items", num(self.paths.len() as u64))
            };
            self.g.text(&s, r(134.0, y + 8.0, W - 150.0, 24.0), F::Bold, self.theme.text);
        } else {
            self.edit(NAME, r(134.0, y + 5.0, W - 154.0, 30.0));
        }
        y += 48.0;
        self.rule(&mut y);
        self.row(&mut y, if b.dir { "Type" } else { "Type of file" }, &b.type_name);
        if let Some(d) = &b.drive {
            self.row(&mut y, "File system", &d.fs);
            self.rule(&mut y);
            let used = d.total - d.free;
            let both = |v: u64| format!("{}   ({} bytes)", format_bytes(v), num(v));
            self.row(&mut y, "Used space", &both(used));
            self.row(&mut y, "Free space", &both(d.free));
            self.row(&mut y, "Capacity", &both(d.total));
            let q = r(20.0, y + 14.0, W - 40.0, 14.0);
            let part = used as f32 / d.total.max(1) as f32;
            self.g.round(q, 7.0, self.theme.line);
            self.g.round(
                r(q.x, q.y, (q.w * part).max(14.0), q.h),
                7.0,
                if part > 0.9 { 0xffd13438 } else { self.theme.accent },
            );
            self.g.text(
                &format!("{:.0}% used", part * 100.0),
                r(q.x, q.bottom() + 4.0, q.w, 22.0),
                F::SmallCenter,
                self.theme.sub,
            );
            return;
        }
        if system {
            return;
        }
        if !b.opens_with.is_empty() && !self.binned {
            let w = self.g.measure(&b.opens_with, F::Left).min(200.0);
            let y0 = y;
            self.row(&mut y, "Opens with", &b.opens_with);
            self.button(r((134.0 + w + 14.0).max(W - 104.0), y0, 84.0, 24.0), "Change…", H::Defaults, true, false);
        }
        self.rule(&mut y);
        let dir = shell::split(&self.paths[0]).map_or(String::new(), |x| x.0);
        let same = self.paths.iter().all(|p| shell::split(p).is_some_and(|x| x.0 == dir));
        if self.binned {
            let from = self.origin.as_ref().and_then(|o| shell::split(o)).map_or(String::new(), |x| x.0);
            self.row(&mut y, "Origin", if many { "Various folders" } else { &from });
        } else {
            self.row(&mut y, "Location", if same { &dir } else { "Various folders" });
        }
        let c = self.count;
        let sum = b.dir || many;
        let (size, disk) = if sum { (c.bytes, c.disk) } else { (b.size, b.disk) };
        let more = if sum && !self.counted { " …" } else { "" };
        self.row(&mut y, "Size", &format!("{} ({} bytes){more}", format_bytes(size), num(size)));
        self.row(&mut y, "Size on disk", &format!("{} ({} bytes){more}", format_bytes(disk), num(disk)));
        if b.dir && !many {
            self.row(&mut y, "Contains", &format!("{}{more}", inside(c.files, c.folders)));
        }
        if c.denied > 0 {
            self.row(&mut y, "Not counted", &format!("{} folders could not be read", num(c.denied)));
        }
        if let Some(s) = self.signed.clone() {
            self.row(&mut y, "Signed by", &s);
        }
        if !many {
            self.rule(&mut y);
            self.row(&mut y, "Created", &format_time(b.created));
            if self.binned {
                self.row(&mut y, "Deleted", &format_time(crate::files::bin_time(&self.paths[0]).unwrap_or(0)));
            } else {
                self.row(&mut y, "Modified", &format_time(b.modified));
                self.row(&mut y, "Accessed", &format_time(b.accessed));
            }
        }
        self.rule(&mut y);
        self.g.text("Attributes", r(20.0, y, 110.0, 24.0), F::Left, self.theme.sub);
        for (i, (l, bit, not)) in CHECKS.into_iter().enumerate() {
            let on = match self.attrs.get(&bit) {
                Some(v) => Some(*v != not),
                None if mixed & bit != 0 => None,
                None => Some((b.attrs & bit != 0) != not),
            };
            let (x, yy) = if i < 2 { (134.0 + i as f32 * 120.0, y) } else { (134.0, y + (i - 1) as f32 * 25.0) };
            self.check(x, yy, l, on, !self.binned, H::Check(i));
        }
        y += 100.0;
        if b.dir && !self.attrs.is_empty() {
            let d = self.deep;
            self.check(134.0, y, "Change everything inside as well", Some(d), true, H::Deep);
            y += 25.0;
        }
        if b.blocked && !self.binned {
            let u = self.unblock;
            self.g.text("Security", r(20.0, y, 110.0, 24.0), F::Left, self.theme.sub);
            self.check(134.0, y, "Unblock (it came from the internet)", Some(u), true, H::Unblock);
        }
    }

    fn shortcut(&mut self) {
        if self.link.is_none() {
            return self.g.text("Reading…", r(20.0, TOP + 8.0, 200.0, 24.0), F::Left, self.theme.sub);
        }
        let mut y = TOP + 12.0;
        for (id, l) in [(TARGET, "Target"), (ARGS, "Arguments"), (START, "Start in"), (COMMENT, "Comment")] {
            self.g.text(l, r(20.0, y, 110.0, 30.0), F::Left, self.theme.sub);
            self.edit(id, r(134.0, y, W - 154.0, 30.0));
            y += 40.0;
        }
        self.g.text("Window", r(20.0, y, 110.0, 30.0), F::Left, self.theme.sub);
        let l = match self.show {
            3 => "Maximised",
            7 | 2 => "Minimised",
            _ => "Normal window",
        };
        self.button(r(134.0, y, 170.0, 30.0), l, H::Show, true, false);
        y += 46.0;
        self.button(r(134.0, y, 170.0, 30.0), "Open file location", H::OpenTarget, true, false);
    }

    fn find_versions(&mut self) {
        self.versions = None;
        let q = self.paths[0].clone();
        self.job(move |say| {
            let here = crate::versions::list(&q);
            let cloud = crate::cloud::in_sync_root(&q) && !std::path::Path::new(&q).is_dir();
            say(Got::Versions(here.clone(), cloud, None));
            if cloud {
                let (v, why) = match crate::versions::with_cloud(&q, here.clone()) {
                    Ok(v) => (v, None),
                    // Without SwiftDrive there is nobody to ask, which is no fault.
                    Err(e) if e.starts_with("SwiftDrive is not running") => (here, None),
                    Err(e) => (here, Some(format!("OneDrive's versions could not be read: {e}"))),
                };
                say(Got::Versions(v, false, why));
            }
        });
    }
    fn versions(&mut self) {
        let (text, sub) = (self.theme.text, self.theme.sub);
        let v = match &self.versions {
            None => return self.g.text("Looking for earlier versions…", r(20.0, TOP + 8.0, 300.0, 24.0), F::Left, sub),
            Some(v) if v.is_empty() => {
                return self.g.text(
                    "There are no earlier versions. They come from File History, restore points and OneDrive.",
                    r(20.0, TOP + 8.0, W - 40.0, 48.0),
                    F::Wrap,
                    sub,
                );
            }
            Some(v) => v.clone(),
        };
        self.g.text("Date modified", r(28.0, TOP + 6.0, 150.0, 22.0), F::SmallLeft, sub);
        self.g.text("Kept by", r(184.0, TOP + 6.0, 200.0, 22.0), F::SmallLeft, sub);
        let area = r(14.0, TOP + 30.0, W - 28.0, H - TOP - 190.0);
        self.g.round(area, 4.0, self.theme.field);
        self.scroll = self.scroll.clamp(0.0, (v.len() as f32 * 30.0 + 8.0 - area.h).max(0.0));
        self.g.clip(area);
        for (i, x) in v.iter().enumerate() {
            let q = r(area.x + 4.0, area.y + 4.0 + i as f32 * 30.0 - self.scroll, area.w - 8.0, 30.0);
            if q.bottom() < area.y || q.y > area.bottom() {
                continue;
            }
            if i == self.version {
                self.g.round(q, 4.0, self.theme.sel);
            } else if self.hot(&H::Version(i)) {
                self.g.round(q, 4.0, self.theme.hover);
            }
            self.g.text(&format_time(x.modified), r(q.x + 10.0, q.y, 150.0, 30.0), F::Left, text);
            self.g.text(&x.from, r(184.0, q.y, W - 184.0 - 96.0, 30.0), F::SmallLeft, sub);
            if !x.dir {
                self.g.text(&format_bytes(x.size), r(q.right() - 84.0, q.y, 76.0, 30.0), F::SmallRight, sub);
            }
            if q.y >= area.y && q.bottom() <= area.bottom() {
                self.hits.push((q, H::Version(i)));
            }
        }
        self.g.unclip();
        let y = area.bottom() + 14.0;
        let (dir, on) = (v.get(self.version).is_some_and(|x| x.dir), !self.busy);
        let cloud = v.get(self.version).is_some_and(|x| x.cloud.is_some());
        self.button(r(14.0, y, 100.0, 30.0), "Open", H::With(0), on, false);
        self.button(r(122.0, y, 130.0, 30.0), "Save a copy", H::With(2), on, false);
        self.button(r(260.0, y, 100.0, 30.0), "Restore", H::With(1), on && !dir, false);
        // The result of the last action goes in the same place.
        self.g.text(
            if !self.note.is_empty() {
                ""
            } else if dir {
                "A folder can be opened, or saved beside the present one."
            } else if cloud {
                "Restoring keeps the present file as a version in OneDrive."
            } else {
                "Restoring puts the present file in the Recycle Bin."
            },
            r(14.0, y + 34.0, W - 28.0, 22.0),
            F::SmallLeft,
            sub,
        );
    }
    fn with_version(&mut self, what: u8) {
        let Some(v) = self.versions.as_ref().and_then(|v| v.get(self.version)).cloned() else { return };
        if what == 0 {
            return self.job(move |say| {
                if let Err(e) = crate::versions::open(&v) {
                    say(Got::Restored(Some(e.message().trim().into())));
                }
            });
        }
        self.busy = true;
        self.note.clear();
        let (to, look) = (self.paths[0].clone(), crate::jobs::Look { owner: self.hwnd.0 as isize, theme: self.theme });
        self.job(move |say| {
            // The service keeps the present one as a version too, so nothing is lost.
            if let (Some(id), 1) = (&v.cloud, what) {
                return say(Got::Restored(Some(
                    crate::drive::put_back(&to, id)
                        .err()
                        .unwrap_or("OneDrive has put it back. The file here follows in a moment.".into()),
                )));
            }
            let from = match crate::versions::local(&v) {
                Ok(p) => p,
                Err(e) => return say(Got::Restored(Some(e.message().trim().into()))),
            };
            let d = crate::files::restore(Some(look), from, to, what == 2);
            say(Got::Restored(
                d.error.filter(|e| e.code().0 as u32 != 0x800704C7).map(|e| e.message().trim().to_string()),
            ));
        });
    }

    /// A heading, what it means, and a button for each thing on offer.
    fn offers(&mut self, v: &[(&str, &str, &str, H)]) {
        let mut y = TOP + 12.0;
        for (title, text, label, h) in v {
            self.g.text(title, r(20.0, y, W - 40.0, 24.0), F::Bold, self.theme.text);
            self.g.text(text, r(20.0, y + 26.0, W - 40.0, 40.0), F::Wrap, self.theme.sub);
            self.button(r(20.0, y + 70.0, 200.0, 30.0), label, h.clone(), true, false);
            y += 118.0;
        }
    }
    fn tools(&mut self) {
        self.offers(&[
            (
                "Error checking",
                "Looks for errors in the drive's file system. Needs an administrator.",
                "Check now",
                H::CheckDisk,
            ),
            ("Optimise", "Keeps the drive running efficiently. Opens Windows' own tool.", "Optimise…", H::Optimise),
            (
                "Free up space",
                "Finds temporary files that can go. Opens Windows' own tool.",
                "Disk Clean-up…",
                H::CleanUp,
            ),
        ]);
    }
    fn sharing(&mut self) {
        let host = std::env::var("COMPUTERNAME").unwrap_or_default();
        let s = match &self.shares {
            None => "Reading…".into(),
            Some(v) if v.is_empty() => "This folder is not shared.".into(),
            Some(v) => {
                format!("Shared as {}", v.iter().map(|n| format!(r"\\{host}\{n}")).collect::<Vec<_>>().join(", "))
            }
        };
        let mut v = vec![("On the network", &s[..], "All shared folders…", H::SharedFolders)];
        if self.paths[0].len() > 3 {
            v.insert(0, ("Share", "Choose who else on the network can open this folder.", "Share…", H::Share));
        }
        self.offers(&v);
    }
    fn custom(&mut self) {
        self.offers(&[
            (
                "Folder icon",
                "Pick another icon for this folder. It changes as soon as you choose one.",
                "Change icon…",
                H::PickIcon,
            ),
            ("Usual icon", "Put the ordinary folder icon back.", "Restore icon", H::UsualIcon),
        ]);
    }
    fn set_icon(&mut self, icon: Option<(String, i32)>) {
        match info::set_folder_icon(&self.paths[0], icon.as_ref().map(|x| (&x.0[..], x.1))) {
            Ok(()) => {
                self.note.clear();
                self.bmp = None;
                let (q, px) = (self.paths[0].clone(), (40.0 * self.s) as i32);
                self.job(move |say| {
                    say(Got::Icon(shell::item_from_path(&q).ok().and_then(|i| shell::image(&i, px, false, false))))
                });
            }
            Err(e) => self.note = e.message().trim().into(),
        }
    }

    fn compat(&mut self) {
        let mut y = TOP + 12.0;
        self.g.text(
            "Settings for this program, for your account only.",
            r(20.0, y, W - 40.0, 24.0),
            F::Left,
            self.theme.sub,
        );
        y += 36.0;
        self.g.text("Pretend to be", r(20.0, y, 110.0, 30.0), F::Left, self.theme.sub);
        let l = MODES.iter().find(|m| self.compat.iter().any(|c| c == m.1)).unwrap_or(&MODES[0]).0;
        self.button(r(134.0, y, 230.0, 30.0), l, H::Mode, true, false);
        y += 44.0;
        for (i, (l, k)) in COMPAT.into_iter().enumerate() {
            let on = self.compat.iter().any(|c| c == k);
            self.check(24.0, y, l, Some(on), true, H::Compat(i));
            y += 32.0;
        }
    }

    fn security(&mut self) {
        let (text, sub) = (self.theme.text, self.theme.sub);
        let s = match &self.security {
            None => return self.g.text("Reading…", r(20.0, TOP + 8.0, 200.0, 24.0), F::Left, sub),
            Some(Err(e)) => {
                let e = e.clone();
                self.g.text(&e, r(20.0, TOP + 8.0, W - 40.0, 60.0), F::Wrap, sub);
                return self.button(r(20.0, TOP + 70.0, 160.0, 30.0), "Try as administrator", H::Admin, true, false);
            }
            Some(Ok(s)) => s.clone(),
        };
        let mut y = TOP + 6.0;
        self.row(&mut y, "Owner", &s.owner);
        let list = r(20.0, y + 6.0, W - 40.0, 160.0);
        self.g.round(list, 4.0, self.theme.field);
        self.g.frame(list, 4.0, self.theme.line, 1.0);
        self.scroll = self.scroll.clamp(0.0, (s.who.len() as f32 * 26.0 + 8.0 - list.h).max(0.0));
        self.g.clip(list.inset(1.0, 1.0));
        for (i, w) in s.who.iter().enumerate() {
            let q = r(list.x + 4.0, list.y + 4.0 + i as f32 * 26.0 - self.scroll, list.w - 8.0, 26.0);
            if i == self.who {
                self.g.round(q, 4.0, self.theme.sel);
            } else if self.hot(&H::Who(i)) {
                self.g.round(q, 4.0, self.theme.hover);
            }
            self.g.text(&w.name, r(q.x + 10.0, q.y, q.w - 20.0, q.h), F::Left, text);
            if q.y >= list.y - 10.0 && q.bottom() <= list.bottom() + 10.0 {
                self.hits.push((q, H::Who(i)));
            }
        }
        self.g.unclip();
        y = list.bottom() + 10.0;
        self.edit(ACCOUNT, r(20.0, y, 230.0, 30.0));
        self.button(r(256.0, y, 80.0, 30.0), "Add", H::AddWho, true, false);
        let who = s.who.get(self.who).cloned();
        let can = who.as_ref().is_some_and(|w| w.allow | w.deny != 0 || w.from_allow | w.from_deny == 0);
        self.button(r(342.0, y, W - 362.0, 30.0), "Remove", H::RemoveWho, can, false);
        y += 42.0;
        let Some(w) = who else { return };
        self.g.text(&format!("Permissions for {}", w.name), r(20.0, y, W - 170.0, 24.0), F::Bold, text);
        for (l, x) in [("Allow", 320.0), ("Deny", 390.0)] {
            self.g.text(l, r(x - 20.0, y, 56.0, 24.0), F::Center, sub);
        }
        y += 26.0;
        for (i, (l, m)) in RIGHTS.into_iter().enumerate() {
            self.g.text(l, r(24.0, y, 250.0, 24.0), F::Left, text);
            for (deny, x, own, from) in [(false, 320.0, w.allow, w.from_allow), (true, 390.0, w.deny, w.from_deny)] {
                let given = from & m == m;
                self.check(x, y, "", Some((own | from) & m == m), !given, H::Grid(i, deny));
            }
            y += 26.0;
        }
        let special = |v: u32| v != 0 && RIGHTS.iter().all(|r| v & r.1 != r.1);
        if special(w.allow | w.from_allow) || special(w.deny | w.from_deny) {
            self.g.text("Special permissions are set for this account.", r(24.0, y, W - 48.0, 22.0), F::SmallLeft, sub);
            y += 22.0;
        }
        self.g.text(
            if s.protected {
                "Does not take permissions from the folder above."
            } else {
                "Greyed ticks come from the folder above."
            },
            r(24.0, y, W - 48.0, 22.0),
            F::SmallLeft,
            sub,
        );
    }

    fn details(&mut self) {
        let (text, sub) = (self.theme.text, self.theme.sub);
        let d = match &self.details {
            None => return self.g.text("Reading…", r(20.0, TOP + 8.0, 200.0, 24.0), F::Left, sub),
            Some(Err(e)) => return self.g.text(e, r(20.0, TOP + 8.0, W - 40.0, 60.0), F::Wrap, sub),
            Some(Ok(d)) => d.clone(),
        };
        let area = r(0.0, TOP, W, H - TOP - 58.0);
        self.scroll = self.scroll.clamp(0.0, (d.len() as f32 * 26.0 + 10.0 - area.h).max(0.0));
        self.g.clip(area);
        for (i, x) in d.iter().enumerate() {
            let y = area.y + 4.0 + i as f32 * 26.0 - self.scroll;
            if y < area.y - 26.0 || y > area.bottom() {
                continue;
            }
            if x.key.is_none() {
                self.g.text(&x.name, r(20.0, y, W - 40.0, 26.0), F::Bold, text);
                continue;
            }
            self.g.text(&x.name, r(28.0, y, 150.0, 26.0), F::Left, sub);
            let q = r(184.0, y, W - 204.0, 26.0);
            let whole = q.y >= area.y && q.bottom() <= area.bottom();
            if self.editing == Some(i) {
                if whole {
                    self.edit(VALUE, r(q.x - 8.0, q.y, q.w + 8.0, 26.0));
                }
                continue;
            }
            let v = self.values.get(&i).unwrap_or(&x.value).clone();
            if x.editable && self.hot(&H::Detail(i)) {
                self.g.round(r(q.x - 8.0, q.y + 1.0, q.w + 8.0, 24.0), 4.0, self.theme.hover);
            }
            if v.is_empty() {
                self.g.text("Add a value", q, F::Left, sub & 0x90ffffff);
            } else {
                self.g.text(&v, q, F::Left, text);
            }
            if whole {
                self.hits.push((q, if x.editable { H::Detail(i) } else { H::Text(v) }));
            }
        }
        self.g.unclip();
    }

    // ------------------------------------------------------------ changes

    fn new_name(&self) -> Option<String> {
        if self.binned {
            return None;
        }
        let n = self.get_text(NAME);
        if self.paths.first().is_some_and(|p| leaf(p) == n) {
            return None; // names may begin with a space
        }
        let n = n.trim_matches(' ').trim_end_matches(['.', ' ']).to_string();
        (self.paths.len() == 1
            && self.paths[0].len() > 3
            && !self.paths[0].starts_with("::")
            && matches!(self.basic, Some(Ok(_)))
            && !n.is_empty()
            && n != leaf(&self.paths[0]))
        .then_some(n)
    }
    fn new_label(&self) -> Option<String> {
        let Some(Ok((Basic { drive: Some(d), .. }, _))) = &self.basic else { return None };
        let n = self.get_text(NAME).trim().to_string();
        (n != d.label).then_some(n)
    }
    fn new_link(&self) -> Option<(Link, Link)> {
        let old = self.link.clone()?;
        let new = Link {
            target: self.get_text(TARGET),
            args: self.get_text(ARGS),
            start_in: self.get_text(START),
            comment: self.get_text(COMMENT),
            show: self.show,
        };
        (new != old).then_some((new, old))
    }
    fn dirty(&self) -> bool {
        !self.attrs.is_empty()
            || self.unblock
            || !self.values.is_empty()
            || self.editing.is_some()
            || !self.changed_who.is_empty()
            || self.compat != self.old_compat
            || self.new_name().is_some()
            || self.new_label().is_some()
            || self.new_link().is_some()
    }

    fn commit_value(&mut self) {
        let Some(i) = self.editing.take() else { return };
        let v = self.get_text(VALUE);
        if let Some(Ok(d)) = &self.details {
            let Some(old) = d.get(i) else { return };
            if old.value == v {
                self.values.remove(&i)
            } else {
                self.values.insert(i, v)
            };
        }
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    fn apply(&mut self, close: bool) {
        self.commit_value();
        if self.busy {
            return;
        }
        if !self.dirty() {
            if close {
                self.todo.push(Todo::Close);
            }
            return;
        }
        let rename = self.new_name();
        if let Some(bad) = rename.as_ref().and_then(|n| n.chars().find(|c| "\\/:*?\"<>|".contains(*c))) {
            self.note = format!("A file name can't contain {bad}");
            return;
        }
        let mut attrs = (0, 0);
        for (bit, on) in &self.attrs {
            *if *on { &mut attrs.0 } else { &mut attrs.1 } |= bit;
        }
        let values = match &self.details {
            Some(Ok(d)) => self.values.iter().filter_map(|(i, v)| Some((d.get(*i)?.key?, v.clone()))).collect(),
            _ => vec![],
        };
        let who = match &self.security {
            Some(Ok(s)) => self
                .changed_who
                .iter()
                .map(|sid| {
                    s.who.iter().find(|w| w.sid == *sid).cloned().unwrap_or(Who {
                        sid: sid.clone(),
                        name: String::new(),
                        allow: 0,
                        deny: 0,
                        from_allow: 0,
                        from_deny: 0,
                    })
                })
                .collect(),
            _ => vec![],
        };
        let c = Changes {
            paths: self.paths.clone(),
            attrs,
            deep: self.deep,
            unblock: self.unblock,
            values,
            who,
            link: self.new_link(),
            compat: (self.compat != self.old_compat).then(|| self.compat.clone()),
            rename,
            label: self.new_label(),
            close,
        };
        (self.busy, self.note) = (true, String::new());
        self.denied = false;
        // A folder still being counted would hold files open for no reason.
        self.cancel.store(true, Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.job(move |say| say(run(c)));
    }

    // ------------------------------------------------------------ input

    fn at(&self, x: f32, y: f32) -> Option<H> {
        self.hits.iter().rev().find(|h| h.0.has(x, y)).map(|h| h.1.clone())
    }
    fn below(&self, h: &H) -> POINT {
        let q = self.hits.iter().find(|x| x.1 == *h).map_or(r(40.0, 40.0, 0.0, 0.0), |x| x.0);
        let mut p = POINT { x: (q.x * self.s) as i32, y: ((q.bottom() + 2.0) * self.s) as i32 };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut p);
        }
        p
    }

    fn turn_to(&mut self, i: usize) {
        self.commit_value();
        (self.cur, self.scroll) = (i, 0.0);
        // Asking a file server takes a moment, so not before it is wanted.
        if self.pages[i] == Page::Versions && self.versions.is_none() {
            self.find_versions();
        }
    }

    fn click(&mut self, h: H) {
        if self.busy {
            return;
        }
        if !matches!(h, H::Detail(_)) {
            self.commit_value();
        }
        match h {
            H::Page(i) => self.turn_to(i),
            H::Check(i) => {
                if let Some(Ok((b, mixed))) = &self.basic {
                    let bit = CHECKS[i].1;
                    let had = b.attrs & bit != 0;
                    let now = self.attrs.get(&bit).copied().unwrap_or(had);
                    // Back to where it was means nothing to change.
                    if mixed & bit == 0 && !now == had {
                        self.attrs.remove(&bit)
                    } else {
                        self.attrs.insert(bit, !now)
                    };
                }
            }
            H::Deep => self.deep = !self.deep,
            H::Unblock => self.unblock = !self.unblock,
            H::Ok => self.apply(true),
            H::Apply => self.apply(false),
            H::Cancel => self.todo.push(Todo::Close),
            H::Admin => self.todo.push(Todo::Admin),
            H::Defaults => info::open_default_apps(),
            H::CheckDisk => shell::run("cmd.exe", &format!("/k chkdsk {} /scan", &self.paths[0][..2]), "", "runas"),
            H::Optimise => shell::run("dfrgui.exe", "", "", "open"),
            H::CleanUp => shell::run("cleanmgr.exe", &format!("/d {}", &self.paths[0][..2]), "", "open"),
            H::SharedFolders => shell::run("fsmgmt.msc", "", "", "open"),
            H::Share => self.todo.push(Todo::Share),
            H::PickIcon => self.todo.push(Todo::PickIcon),
            H::UsualIcon => self.set_icon(None),
            H::Version(i) => self.version = i,
            H::With(k) => self.with_version(k),
            H::Who(i) => self.who = i,
            H::Grid(right, deny) => {
                if let Some(Ok(s)) = &mut self.security
                    && let Some(w) = s.who.get_mut(self.who)
                {
                    let m = if deny { &mut w.deny } else { &mut w.allow };
                    *m = toggle(*m, right, *m & RIGHTS[right].1 != RIGHTS[right].1);
                    // Allowing and denying the same thing makes no sense.
                    let got = *m & RIGHTS[right].1;
                    if got == RIGHTS[right].1 {
                        let o = if deny { &mut w.allow } else { &mut w.deny };
                        if *o & got != 0 {
                            *o = RIGHTS
                                .iter()
                                .filter(|r| *o & r.1 == r.1 && r.1 & got & 0xffff == 0)
                                .fold(0, |a, r| a | r.1);
                        }
                    }
                    let sid = w.sid.clone();
                    self.touch(sid);
                }
            }
            H::AddWho => {
                let n = self.get_text(ACCOUNT);
                match info::find_account(n.trim()) {
                    Ok(w) => {
                        if let Some(Ok(s)) = &mut self.security {
                            self.note.clear();
                            if let Some(i) = s.who.iter().position(|x| x.sid == w.sid) {
                                self.who = i;
                            } else {
                                let sid = w.sid.clone();
                                s.who.push(w);
                                self.who = s.who.len() - 1;
                                self.scroll = f32::MAX;
                                self.touch(sid);
                            }
                            self.set_text(ACCOUNT, "");
                        }
                    }
                    Err(_) => self.note = format!("There is no account called \"{}\".", n.trim()),
                }
            }
            H::RemoveWho => {
                if let Some(Ok(s)) = &mut self.security
                    && let Some(w) = s.who.get_mut(self.who)
                {
                    (w.allow, w.deny) = (0, 0);
                    let sid = w.sid.clone();
                    if w.from_allow | w.from_deny == 0 {
                        s.who.remove(self.who);
                        self.who = 0;
                    }
                    self.touch(sid);
                }
            }
            H::Detail(i) => {
                self.commit_value();
                if let Some(Ok(d)) = &self.details {
                    let v = self.values.get(&i).unwrap_or(&d[i].value).clone();
                    self.set_text(VALUE, &v);
                    self.editing = Some(i);
                }
            }
            H::Show => {
                let v = [("Normal window", 1), ("Minimised", 7), ("Maximised", 3)]
                    .map(|(l, k)| Row::new(l, Kind::App(k)).check(self.show == k as i32));
                self.todo.push(Todo::Menu(v.into(), self.below(&H::Show)));
            }
            H::Mode => {
                let v = MODES.iter().enumerate().map(|(i, m)| Row::new(m.0, Kind::App(100 + i))).collect();
                self.todo.push(Todo::Menu(v, self.below(&H::Mode)));
            }
            H::OpenTarget => {
                if let Some((d, _)) = shell::split(&self.get_text(TARGET))
                    && let Ok(e) = std::env::current_exe()
                {
                    let _ = std::process::Command::new(e).arg(d).spawn();
                }
            }
            H::Compat(i) => {
                let k = COMPAT[i].1;
                if self.compat.iter().any(|c| c == k) {
                    self.compat.retain(|c| c != k)
                } else {
                    self.compat.push(k.into())
                }
            }
            H::Text(_) => {}
        }
    }
    fn touch(&mut self, sid: Vec<u8>) {
        if !self.changed_who.contains(&sid) {
            self.changed_who.push(sid);
        }
    }

    fn chosen(&mut self, k: Kind) {
        match k {
            Kind::App(i) if i >= 100 => {
                self.compat.retain(|c| !MODES.iter().any(|m| m.1 == c));
                if i > 100 {
                    self.compat.push(MODES[i - 100].1.into());
                }
            }
            Kind::App(i) => self.show = i as i32,
            Kind::Path(p) => shell::clip_text(&p),
            _ => {}
        }
    }

    fn key(&mut self, k: VIRTUAL_KEY) {
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        let back = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        let n = self.pages.len();
        match k {
            VK_ESCAPE if self.editing.is_some() => {
                self.editing = None;
                unsafe {
                    let _ = SetFocus(Some(self.hwnd));
                }
            }
            VK_ESCAPE => self.todo.push(Todo::Close),
            VK_RETURN if self.editing.is_some() => self.commit_value(),
            VK_RETURN => self.apply(true),
            VK_TAB if ctrl => self.turn_to((self.cur + if back { n - 1 } else { 1 }) % n),
            VK_TAB => {
                let ids: Vec<usize> = (NAME..=VALUE).filter(|&i| self.shown[i]).collect();
                let f = unsafe { GetFocus() };
                let at = ids.iter().position(|&i| self.edits[i] == f);
                if !ids.is_empty() {
                    let m = ids.len();
                    let i = at.map_or(0, |a| (a + if back { m - 1 } else { 1 }) % m);
                    unsafe {
                        let _ = SetFocus(Some(self.edits[ids[i]]));
                        SendMessageW(self.edits[ids[i]], EM_SETSEL_, Some(WPARAM(0)), Some(LPARAM(-1)));
                    }
                }
            }
            VK_DOWN | VK_NEXT => self.scroll += if k == VK_NEXT { 300.0 } else { 26.0 },
            VK_UP | VK_PRIOR => self.scroll = (self.scroll - if k == VK_PRIOR { 300.0 } else { 26.0 }).max(0.0),
            _ => {}
        }
    }
}
const EM_SETSEL_: u32 = windows::Win32::UI::Controls::EM_SETSEL;

fn say_compat(p: &Props, path: &str) {
    let q = path.to_string();
    p.job(move |say| say(Got::Compat(info::compat(&q))));
}

fn inside(files: u64, folders: u64) -> String {
    let s = |n: u64, w: &str| format!("{} {w}{}", num(n), if n == 1 { "" } else { "s" });
    format!("{}, {}", s(files, "file"), s(folders, "folder"))
}

pub fn num(v: u64) -> String {
    let s = v.to_string();
    let mut o = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            o.push(',');
        }
        o.push(c);
    }
    o
}

fn run(c: Changes) -> Got {
    let mut errors = vec![];
    let mut paths = c.paths.clone();
    let mut check = |what: &str, r: windows_core::Result<()>| {
        if let Err(e) = r {
            let code = e.code();
            let denied = code == ERROR_ACCESS_DENIED.to_hresult()
                || code == ERROR_PRIVILEGE_NOT_HELD.to_hresult()
                || code == ERROR_ELEVATION_REQUIRED.to_hresult();
            errors.push((denied, format!("{what}: {}", e.message().trim())));
        }
    };
    let attrs = |check: &mut dyn FnMut(&str, windows_core::Result<()>)| {
        if c.attrs != (0, 0) {
            for p in &c.paths {
                check("Attributes", info::set_attrs(p, c.attrs.0, c.attrs.1, c.deep));
            }
        }
    };
    // A read-only file cannot be written to, so clear that first or set it last.
    let first = c.attrs.1 & READONLY != 0;
    if first {
        attrs(&mut check);
    }
    if let Some((new, old)) = &c.link {
        check("Shortcut", info::set_link(&paths[0], new, old));
    }
    for (k, v) in &c.values {
        check("Details", info::set_detail(&paths[0], k, v));
    }
    if c.unblock {
        for p in &paths {
            if info::basic(p).is_ok_and(|b| b.blocked) {
                check("Unblock", info::unblock(p).map_err(Into::into));
            }
        }
    }
    if !c.who.is_empty() {
        check("Permissions", info::set_security(&paths[0], &c.who));
    }
    if let Some(v) = &c.compat {
        check("Compatibility", info::set_compat(&paths[0], v));
    }
    if let Some(l) = &c.label {
        check("Name", info::set_label(&paths[0], l));
    }
    if !first {
        attrs(&mut check);
    }
    if let Some(n) = &c.rename {
        let r = Pidl::parse(&paths[0]).and_then(|p| {
            let d = crate::files::perform(None, Op::Rename(vec![(p, n.clone())]));
            d.error.map_or(Ok(d.created), Err)
        });
        match r {
            Ok(v) if v.len() == 1 => paths = v,
            Ok(_) => check("Name", Err(windows_core::Error::new(E_FAIL, "that name could not be used"))),
            Err(e) => check("Name", Err(e)),
        }
    }
    Got::Applied { errors, paths, close: c.close }
}

unsafe extern "system" fn edit_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, id: usize, parent: usize) -> LRESULT {
    unsafe {
        let k = wp.0 as u16;
        let ours = [VK_RETURN.0, VK_ESCAPE.0, VK_TAB.0];
        match m {
            WM_KEYDOWN if ours.contains(&k) => {
                let _ = PostMessageW(Some(HWND(parent as _)), WM_EDIT_KEY, wp, LPARAM(0));
                return LRESULT(0);
            }
            WM_CHAR if matches!(k, 13 | 27 | 9) => return LRESULT(0),
            WM_GETOBJECT => crate::access::name_box(
                h,
                match id {
                    NAME => "Name",
                    TARGET => "Target",
                    ARGS => "Arguments",
                    START => "Start in",
                    COMMENT => "Comment",
                    ACCOUNT => "User or group",
                    _ => "Value",
                },
            ),
            _ => {}
        }
        DefSubclassProc(h, m, wp, lp)
    }
}

unsafe extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(r) = crate::access::message(h, m, wp, lp) {
        return r;
    }
    let Some(s) = OPEN.with(|o| o.try_borrow().ok().and_then(|o| o.get(&(h.0 as isize)).cloned())) else {
        return unsafe { DefWindowProcW(h, m, wp, lp) };
    };
    unsafe {
        if m == WM_CTLCOLOREDIT {
            let c = |v: u32| COLORREF((v & 0xff) << 16 | v & 0xff00 | (v >> 16) & 0xff);
            let dc = HDC(wp.0 as _);
            SetTextColor(dc, c(s.theme.text));
            SetBkColor(dc, c(s.theme.field));
            return LRESULT(s.brush.0 as isize);
        }
        if m == WM_NCDESTROY {
            let left = OPEN.with(|o| {
                o.borrow_mut().remove(&(h.0 as isize));
                o.borrow().len()
            });
            if let Ok(p) = s.p.try_borrow() {
                p.cancel.store(true, Relaxed);
                let _ = DeleteObject(p.font.into());
            }
            let _ = DeleteObject(s.brush.into());
            if left == 0 && ALONE.get() {
                PostQuitMessage(0);
            }
            return LRESULT(0);
        }
        let done = {
            let Ok(mut p) = s.p.try_borrow_mut() else { return DefWindowProcW(h, m, wp, lp) };
            let done = p.handle(m, wp, lp);
            if done && m != WM_PAINT {
                let _ = InvalidateRect(Some(h), None, false);
            }
            done
        };
        // Menus and closing pump messages, so they run without the borrow.
        while let Some(t) = s.p.try_borrow_mut().ok().and_then(|mut p| (!p.todo.is_empty()).then(|| p.todo.remove(0))) {
            match t {
                Todo::Menu(v, _) if v.is_empty() => {
                    let _ = PostMessageW(Some(h), WM_GOT, WPARAM(0), LPARAM(0));
                }
                Todo::Menu(rows, pt) => {
                    let g = s.p.borrow().g.sibling();
                    if let Some(k) = menu::show(h, &mut Menu { rows, ..Default::default() }, pt, g, s.theme, false) {
                        s.p.borrow_mut().chosen(k);
                    }
                    let _ = InvalidateRect(Some(h), None, false);
                }
                Todo::Share => {
                    let q = s.p.borrow().paths[0].clone();
                    info::share_wizard(h, &q);
                    let p = s.p.borrow();
                    p.job(move |say| say(Got::Shares(info::shares(&q))));
                }
                Todo::PickIcon => {
                    use windows::Win32::UI::Shell::PickIconDlg;
                    let mut b = [0u16; 1024];
                    let w: Vec<u16> = r"C:\Windows\System32\imageres.dll".encode_utf16().collect();
                    b[..w.len()].copy_from_slice(&w);
                    let mut n = 0;
                    if PickIconDlg(Some(h), &mut b, Some(&mut n)) != 0 {
                        let f = String::from_utf16_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(0)]);
                        s.p.borrow_mut().set_icon(Some((f, n)));
                        let _ = InvalidateRect(Some(h), None, false);
                    }
                }
                Todo::Admin => {
                    // A trailing backslash would swallow the closing quote.
                    let args =
                        s.p.borrow()
                            .paths
                            .iter()
                            .map(|p| format!(" \"{p}{}\"", if p.ends_with('\\') { "\\" } else { "" }))
                            .collect::<String>();
                    if let Ok(e) = std::env::current_exe() {
                        shell::run(&e.to_string_lossy(), &format!("--props{args}"), "", "runas");
                    }
                    let _ = DestroyWindow(h);
                    break;
                }
                Todo::Close => {
                    let _ = DestroyWindow(h);
                    break;
                }
            }
        }
        if done { LRESULT(0) } else { DefWindowProcW(h, m, wp, lp) }
    }
}

impl Props {
    /// True when the message is dealt with and the window should be redrawn.
    fn handle(&mut self, m: u32, wp: WPARAM, lp: LPARAM) -> bool {
        let (x, y) = ((lp.0 & 0xffff) as i16 as f32 / self.s, (lp.0 >> 16 & 0xffff) as i16 as f32 / self.s);
        match m {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => {}
            WM_GOT => {
                while let Ok(g) = self.rx.try_recv() {
                    self.take(g);
                }
                // Reports the time when everything was already there.
                if self.log
                    && self.basic.is_some()
                    && self.counted
                    && (self.details.is_some() || !self.pages.contains(&Page::Details))
                {
                    println!("properties complete {:.1} ms", self.start.elapsed().as_secs_f64() * 1000.0);
                    self.log = false;
                }
            }
            WM_MOUSEMOVE => {
                let h = self.at(x, y);
                if h == self.hover {
                    return false;
                }
                self.hover = h;
            }
            WM_LBUTTONDOWN => {
                let h = self.at(x, y);
                let edit = matches!(h, Some(H::Detail(_)));
                match h {
                    Some(h) => self.click(h),
                    None => self.commit_value(),
                }
                if edit {
                    // The box is placed when painting; focus it after that.
                    self.paint();
                    unsafe {
                        let _ = SetFocus(Some(self.edits[VALUE]));
                        SendMessageW(self.edits[VALUE], EM_SETSEL_, Some(WPARAM(0)), Some(LPARAM(-1)));
                    }
                }
            }
            WM_RBUTTONUP => {
                if let Some(H::Text(v)) = self.at(x, y) {
                    let mut p = POINT { x: (x * self.s) as i32, y: (y * self.s) as i32 };
                    unsafe {
                        let _ = ClientToScreen(self.hwnd, &mut p);
                    }
                    self.todo.push(Todo::Menu(vec![Row::new("&Copy", Kind::Path(v)).glyph("\u{E8C8}")], p));
                }
            }
            WM_MOUSEWHEEL => self.scroll = (self.scroll - (wp.0 >> 16) as i16 as f32 / 120.0 * 78.0).max(0.0),
            WM_KEYDOWN | WM_EDIT_KEY => self.key(VIRTUAL_KEY(wp.0 as u16)),
            WM_COMMAND if (wp.0 >> 16) as u32 == EN_CHANGE => {}
            WM_ACTIVATE => {
                if wp.0 & 0xffff == 0 {
                    menu::cancel();
                }
                return false;
            }
            WM_CLOSE => self.todo.push(Todo::Close),
            WM_DPICHANGED => {
                self.s = (wp.0 & 0xffff) as f32 / 96.0;
                self.g.scale = self.s;
                let q = unsafe { *(lp.0 as *const RECT) };
                unsafe {
                    let _ = DeleteObject(self.font.into());
                    self.font = CreateFontW(
                        -(12.5 * self.s).round() as i32,
                        0,
                        0,
                        0,
                        400,
                        0,
                        0,
                        0,
                        DEFAULT_CHARSET,
                        OUT_DEFAULT_PRECIS,
                        CLIP_DEFAULT_PRECIS,
                        CLEARTYPE_QUALITY,
                        0,
                        w!("Segoe UI Variable Text"),
                    );
                    for id in NAME..=VALUE {
                        SendMessageW(self.edits[id], WM_SETFONT, Some(WPARAM(self.font.0 as usize)), Some(LPARAM(1)));
                    }
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        q.left,
                        q.top,
                        q.right - q.left,
                        q.bottom - q.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numbers_and_merging() {
        assert_eq!((num(0).as_str(), num(999).as_str(), num(1234567).as_str()), ("0", "999", "1,234,567"));
        let b = |a: u32, s: u64, t: &str| Basic { attrs: a, size: s, type_name: t.into(), ..Default::default() };
        let (m, mixed) = merge(vec![b(3, 5, "X"), b(2, 7, "X")]).unwrap();
        assert_eq!((m.attrs, mixed, m.size, m.type_name.as_str()), (2, 1, 12, "All of type X"));
        assert_eq!(merge(vec![b(0, 0, "X"), b(0, 0, "Y")]).unwrap().0.type_name, "Several types");
    }
}
