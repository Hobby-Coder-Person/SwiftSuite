//! Our own windows for mapping and disconnecting network drives. Passwords are
//! asked for by Windows itself, never here.
use crate::engine::wide;
use crate::gfx::{F, Gfx, R, Theme, r, text_box};
use crate::menu::{self, Kind, Menu, Row};
use crate::shell;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::NetworkManagement::WNet::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::SetWindowTheme;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{PCWSTR, PWSTR, w};

const W: f32 = 500.0;
const H: f32 = 330.0;
const ROW: f32 = 44.0;
const FOLDER: R = R { x: 90.0, y: 112.0, w: 300.0, h: 32.0 };
const WM_GOT: u32 = WM_APP + 1;
const WM_EDIT_KEY: u32 = WM_APP + 2;

// ---------------------------------------------------------------- the network

#[derive(Clone, Debug, PartialEq)]
pub struct Mapped {
    /// "Z:", or empty for a connection without a letter.
    pub drive: String,
    pub remote: String,
    /// False when it is only remembered for the next sign-in.
    pub live: bool,
}
impl Mapped {
    fn name(&self) -> &str {
        if self.drive.is_empty() { &self.remote } else { &self.drive }
    }
}

/// Connections with a drive letter, open or remembered.
pub fn mapped() -> Vec<Mapped> {
    let mut v: Vec<Mapped> = vec![];
    for (scope, live) in [(RESOURCE_CONNECTED, true), (RESOURCE_REMEMBERED, false)] {
        unsafe {
            let mut h = HANDLE::default();
            if WNetOpenEnumW(scope, RESOURCETYPE_DISK, WNET_OPEN_ENUM_USAGE(0), None, &mut h).is_err() {
                continue;
            }
            // Of 8-byte pieces, as the entries hold pointers.
            let mut b = vec![0u64; 8 << 10];
            loop {
                let (mut n, mut size) = (u32::MAX, (b.len() * 8) as u32);
                let e = WNetEnumResourceW(h, &mut n, b.as_mut_ptr() as _, &mut size);
                if e == ERROR_MORE_DATA && size as usize > b.len() * 8 {
                    b.resize(size as usize / 8 + 1, 0);
                    continue;
                }
                if e.is_err() || n == 0 {
                    break;
                }
                for r in std::slice::from_raw_parts(b.as_ptr() as *const NETRESOURCEW, n as usize) {
                    let s = |p: PWSTR| if p.is_null() { String::new() } else { p.to_string().unwrap_or_default() };
                    let m = Mapped { drive: s(r.lpLocalName).to_uppercase(), remote: s(r.lpRemoteName), live };
                    if !m.drive.is_empty() && !v.iter().any(|x| x.drive == m.drive) {
                        v.push(m);
                    }
                }
            }
            let _ = WNetCloseEnum(h);
        }
    }
    v.sort_by(|a, b| a.drive.cmp(&b.drive));
    v
}

/// Letters a drive could still get, last ones first, as Windows offers them.
fn free_letters(used: u32, mapped: &[Mapped]) -> Vec<char> {
    ('A'..='Z')
        .rev()
        .filter(|c| used & 1 << (*c as u32 - 65) == 0 && !mapped.iter().any(|m| m.drive.starts_with(*c)))
        .collect()
}

/// What the user typed, as a connection wants it; or why it cannot work.
fn tidy(s: &str) -> Result<String, &'static str> {
    let t = s.trim().trim_matches('"').trim();
    if t.starts_with("http://") || t.starts_with("https://") {
        return Ok(t.into());
    }
    let t = t.replace('/', "\\");
    let t = t.trim_end_matches('\\');
    let p: Vec<&str> = t.strip_prefix(r"\\").unwrap_or("").split('\\').collect();
    if p.len() < 2 || p.iter().any(|x| x.is_empty()) {
        return Err(r"Type the folder as \\server\share.");
    }
    Ok(t.into())
}

fn connect(owner: isize, letter: char, to: &str, keep: bool, other: bool) -> WIN32_ERROR {
    let (mut l, mut t) = (wide(&format!("{letter}:")), wide(to));
    let n = NETRESOURCEW {
        dwType: RESOURCETYPE_DISK,
        lpLocalName: PWSTR(l.as_mut_ptr()),
        lpRemoteName: PWSTR(t.as_mut_ptr()),
        ..Default::default()
    };
    let mut f = CONNECT_INTERACTIVE.0 | if keep { CONNECT_UPDATE_PROFILE } else { CONNECT_TEMPORARY }.0;
    if other {
        f |= CONNECT_PROMPT.0;
    }
    unsafe { WNetAddConnection3W(Some(HWND(owner as _)), &n, PCWSTR::null(), PCWSTR::null(), NET_CONNECT_FLAGS(f)) }
}
fn disconnect(name: &str, force: bool) -> WIN32_ERROR {
    unsafe { WNetCancelConnection2W(PCWSTR(wide(name).as_ptr()), CONNECT_UPDATE_PROFILE, force) }
}
fn explain(e: WIN32_ERROR) -> String {
    match e {
        ERROR_BAD_NETPATH | ERROR_BAD_NET_NAME | ERROR_NO_NET_OR_BAD_PATH => {
            "That folder could not be found. Check the name, and that the other computer is on.".into()
        }
        ERROR_ACCESS_DENIED => "You don't have permission for that folder. Try a different account.".into(),
        ERROR_SESSION_CREDENTIAL_CONFLICT => {
            "You are already connected to that computer with another account. Disconnect from it first.".into()
        }
        ERROR_ALREADY_ASSIGNED | ERROR_DEVICE_ALREADY_REMEMBERED => "That drive letter is already in use.".into(),
        e => windows_core::Error::from(e.to_hresult()).message().trim().to_string(),
    }
}

// ---------------------------------------------------------------- the window

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Letter,
    Browse,
    Keep,
    Other,
    Drive(usize),
    Go,
    Cancel,
}
enum Got {
    List(Vec<Mapped>),
    Folder(Option<String>),
    Connected(char, WIN32_ERROR),
    /// What could not be disconnected, and why.
    Gone(Vec<(String, WIN32_ERROR)>),
}
struct Net {
    hwnd: HWND,
    g: Gfx,
    theme: Theme,
    s: f32,
    map: bool,
    drives: Option<Vec<Mapped>>,
    picked: Vec<String>,
    letter: Option<char>,
    keep: bool,
    other: bool,
    /// Asked once more because files are open.
    force: bool,
    busy: bool,
    note: String,
    edit: HWND,
    font: HFONT,
    brush: HBRUSH,
    hits: Vec<(R, Hit)>,
    hover: Option<Hit>,
    /// None while the text box has it.
    focus: Option<Hit>,
    menu: bool,
    close: bool,
    tx: Sender<Got>,
    rx: Receiver<Got>,
    opened: fn(String),
    leave: fn(&[String]),
}
thread_local! {
    static WIN: RefCell<Option<Rc<RefCell<Net>>>> = const { RefCell::new(None) };
}

/// `opened` is told the new drive; `leave`, which drives are about to go.
pub fn open(owner: HWND, map: bool, folder: &str, g: Gfx, theme: Theme, opened: fn(String), leave: fn(&[String])) {
    if let Some(n) = WIN.with(|w| w.borrow().clone()) {
        let (h, same) = n.try_borrow().map_or((HWND::default(), true), |n| (n.hwnd, n.map == map));
        unsafe {
            if same {
                let _ = SetForegroundWindow(h);
                return;
            }
            let _ = DestroyWindow(h);
        }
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
            lpszClassName: w!("SwiftNet"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let dpi = GetDpiForWindow(owner).max(96);
        let s = dpi as f32 / 96.0;
        let style = WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
        let mut q = RECT { left: 0, top: 0, right: (W * s) as i32, bottom: (H * s) as i32 };
        let _ = AdjustWindowRectExForDpi(&mut q, style, false, WS_EX_DLGMODALFRAME, dpi);
        let (cw, ch) = (q.right - q.left, q.bottom - q.top);
        let mut b = RECT::default();
        let _ = GetWindowRect(owner, &mut b);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST), &mut mi);
        let a = mi.rcWork;
        let (x, y) = (
            ((b.left + b.right - cw) / 2).clamp(a.left, (a.right - cw).max(a.left)),
            ((b.top + b.bottom - ch) / 2).clamp(a.top, (a.bottom - ch).max(a.top)),
        );
        let title = if map { w!("Map network drive") } else { w!("Disconnect network drives") };
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            w!("SwiftNet"),
            title,
            style,
            x,
            y,
            cw,
            ch,
            Some(owner),
            None,
            Some(inst.into()),
            None,
        ) else {
            return;
        };
        let d = windows_core::BOOL(theme.dark as i32);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &d as *const _ as _, 4);
        let c = theme.field;
        let (tx, rx) = channel();
        let mut n = Net {
            hwnd,
            g,
            theme,
            s,
            map,
            drives: None,
            picked: vec![],
            letter: None,
            keep: true,
            other: false,
            force: false,
            busy: false,
            note: String::new(),
            edit: HWND::default(),
            font: HFONT::default(),
            brush: CreateSolidBrush(COLORREF((c & 0xff) << 16 | c & 0xff00 | (c >> 16) & 0xff)),
            hits: vec![],
            hover: None,
            focus: None,
            menu: false,
            close: false,
            tx,
            rx,
            opened,
            leave,
        };
        n.g.scale = s;
        if map {
            let e = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                0,
                0,
                10,
                10,
                Some(hwnd),
                Some(HMENU(1 as _)),
                Some(inst.into()),
                None,
            )
            .unwrap_or_default();
            let _ = SetWindowSubclass(e, Some(edit_proc), 1, hwnd.0 as usize);
            let _ =
                SetWindowTheme(e, if theme.dark { w!("DarkMode_Explorer") } else { w!("Explorer") }, PCWSTR::null());
            let _ = SetWindowTextW(e, PCWSTR(wide(folder).as_ptr()));
            n.edit = e;
            n.lay();
        } else {
            n.focus = Some(Hit::Cancel);
        }
        n.find();
        let edit = n.edit;
        WIN.set(Some(Rc::new(RefCell::new(n))));
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetFocus(Some(if map { edit } else { hwnd }));
    }
}

impl Net {
    /// Networks can take their time, so nothing of them is asked for here.
    fn job(&self, f: impl FnOnce(isize) -> Got + Send + 'static) {
        let (tx, h) = (self.tx.clone(), self.hwnd.0 as isize);
        std::thread::spawn(move || {
            shell::com_init();
            let _ = tx.send(f(h));
            unsafe {
                let _ = PostMessageW(Some(HWND(h as _)), WM_GOT, WPARAM(0), LPARAM(0));
            }
        });
    }
    fn find(&self) {
        self.job(|_| Got::List(mapped()));
    }
    fn letters(&self) -> Vec<char> {
        free_letters(
            unsafe { windows::Win32::Storage::FileSystem::GetLogicalDrives() },
            self.drives.as_deref().unwrap_or_default(),
        )
    }
    fn text(&self) -> String {
        let mut b = vec![0u16; 2048];
        let n = unsafe { GetWindowTextW(self.edit, &mut b) };
        String::from_utf16_lossy(&b[..n.max(0) as usize])
    }
    fn lay(&mut self) {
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
            SendMessageW(self.edit, WM_SETFONT, Some(WPARAM(self.font.0 as usize)), Some(LPARAM(1)));
            let (x, y, w, h) = text_box(FOLDER.inset(7.0, 1.0), self.s, self.font);
            let _ = SetWindowPos(self.edit, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    fn take(&mut self, g: Got) {
        match g {
            Got::List(v) => {
                self.picked.retain(|p| v.iter().any(|m| m.name() == p));
                self.drives = Some(v);
                let free = self.letters();
                if self.letter.is_none_or(|l| !free.contains(&l)) {
                    self.letter = free.first().copied();
                }
            }
            Got::Folder(f) => {
                self.busy = false;
                if let Some(f) = f {
                    unsafe {
                        let _ = SetWindowTextW(self.edit, PCWSTR(wide(&f).as_ptr()));
                    }
                }
            }
            Got::Connected(l, e) => {
                self.busy = false;
                match e {
                    NO_ERROR => {
                        self.close = true;
                        (self.opened)(format!("{l}:\\"));
                    }
                    ERROR_CANCELLED => {}
                    e => self.note = explain(e),
                }
                self.find();
            }
            Got::Gone(bad) => {
                self.busy = false;
                let open = bad
                    .iter()
                    .any(|b| matches!(b.1, ERROR_OPEN_FILES | ERROR_DEVICE_IN_USE | ERROR_ACTIVE_CONNECTIONS));
                self.force = open;
                self.close = bad.is_empty();
                self.picked = bad.iter().map(|b| b.0.clone()).collect();
                self.note = match bad.first() {
                    None => String::new(),
                    Some((n, _)) if open => format!(
                        "Files on {n} are still open. Changes that are not saved may be lost if you disconnect it."
                    ),
                    Some((n, e)) => format!("{n}: {}", explain(*e)),
                };
                self.find();
            }
        }
    }

    fn ready(&self) -> bool {
        !self.busy && if self.map { self.letter.is_some() } else { !self.picked.is_empty() }
    }
    fn go(&mut self) {
        if !self.ready() {
            return;
        }
        self.note.clear();
        if self.map {
            let (to, l, keep, other) = match tidy(&self.text()) {
                Ok(t) => (t, self.letter.unwrap(), self.keep, self.other),
                Err(e) => return self.note = e.into(),
            };
            self.busy = true;
            return self.job(move |h| Got::Connected(l, connect(h, l, &to, keep, other)));
        }
        let (v, force) = (self.picked.clone(), std::mem::take(&mut self.force));
        self.busy = true;
        (self.leave)(&v);
        self.job(move |_| {
            Got::Gone(
                v.into_iter()
                    .filter_map(|n| {
                        let mut e = disconnect(&n, force);
                        // Our own tabs need a moment to let go of it.
                        for _ in 0..10 {
                            if e != ERROR_OPEN_FILES && e != ERROR_DEVICE_IN_USE {
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(100));
                            e = disconnect(&n, force);
                        }
                        (e != NO_ERROR && e != ERROR_NOT_CONNECTED).then_some((n, e))
                    })
                    .collect(),
            )
        });
    }
    fn click(&mut self, h: Hit) {
        if self.busy && h != Hit::Cancel {
            return;
        }
        match h {
            Hit::Letter => self.menu = true,
            Hit::Browse => {
                self.busy = true;
                self.job(|h| Got::Folder(browse(HWND(h as _))));
            }
            Hit::Keep => self.keep = !self.keep,
            Hit::Other => self.other = !self.other,
            Hit::Drive(i) => {
                if let Some(m) = self.drives.as_ref().and_then(|d| d.get(i)) {
                    let n = m.name().to_string();
                    self.force = false;
                    self.note.clear();
                    match self.picked.iter().position(|p| *p == n) {
                        Some(k) => drop(self.picked.remove(k)),
                        None => self.picked.push(n),
                    }
                }
            }
            Hit::Go => self.go(),
            Hit::Cancel => self.close = true,
        }
    }
    fn key(&mut self, k: VIRTUAL_KEY) {
        match k {
            VK_ESCAPE => self.close = true,
            VK_RETURN if self.focus.is_none() => self.go(),
            VK_RETURN | VK_SPACE => {
                if let Some(f) = self.focus {
                    self.click(f);
                }
            }
            VK_TAB => {
                // The text box comes after the letter.
                let mut v: Vec<Option<Hit>> = self.hits.iter().map(|h| Some(h.1)).collect();
                if self.map {
                    v.insert(1.min(v.len()), None);
                }
                if v.is_empty() {
                    return;
                }
                let back = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
                let at = v.iter().position(|x| *x == self.focus).unwrap_or(0);
                self.focus = v[(at + if back { v.len() - 1 } else { 1 }) % v.len()];
                unsafe {
                    let _ = SetFocus(Some(if self.focus.is_none() { self.edit } else { self.hwnd }));
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------ drawing

    fn button(&mut self, q: R, label: &str, h: Hit, on: bool, main: bool) {
        let t = self.theme;
        self.g.round(q, 4.0, if main && on { t.accent } else { t.field });
        if on && self.hover == Some(h) {
            self.g.round(q, 4.0, t.hover);
        }
        if !main || !on {
            self.g.frame(q, 4.0, t.line, 1.0);
        }
        if self.focus == Some(h) {
            self.g.frame(q.inset(-3.0, -3.0), 6.0, t.text, 1.0);
        }
        let bright = (t.accent >> 16 & 255) * 3 + (t.accent >> 8 & 255) * 6 + (t.accent & 255) > 1500;
        self.g.text(
            label,
            q,
            F::Center,
            if !on {
                t.sub & 0x80ffffff
            } else if !main {
                t.text
            } else if bright {
                0xff000000
            } else {
                0xffffffff
            },
        );
        if on {
            self.hits.push((q, h));
        }
    }
    fn tick(&mut self, q: R, label: &str, on: bool, h: Hit) {
        let t = self.theme;
        if self.hover == Some(h) {
            self.g.round(q, 4.0, t.hover);
        }
        let b = r(q.x + 6.0, q.y + (q.h - 16.0) / 2.0, 16.0, 16.0);
        self.g.round(b, 3.0, if on { t.accent } else { t.field });
        if on {
            self.g.text("\u{E73E}", b, F::IconSmall, 0xffffffff);
        } else {
            self.g.frame(b, 3.0, t.sub, 1.0);
        }
        if self.focus == Some(h) {
            self.g.frame(q, 4.0, t.text, 1.0);
        }
        self.g.text(label, r(q.x + 32.0, q.y, q.w - 36.0, q.h), F::Left, t.text);
        self.hits.push((q, h));
    }
    fn paint(&mut self) {
        let mut ps = PAINTSTRUCT::default();
        let mut c = RECT::default();
        unsafe {
            BeginPaint(self.hwnd, &mut ps);
            let _ = GetClientRect(self.hwnd, &mut c);
        }
        if self.g.begin(self.hwnd, c.right as u32, c.bottom as u32, self.theme.bar).is_ok() {
            self.hits.clear();
            if self.map {
                self.map_page()
            } else {
                self.list_page()
            }
            let t = self.theme;
            self.g.text(
                &if self.busy { "Working on it\u{2026}".to_string() } else { self.note.clone() },
                r(20.0, H - 104.0, W - 40.0, 40.0),
                F::Wrap,
                if self.busy { t.sub } else { t.text },
            );
            let label = if self.map {
                "Connect"
            } else if self.force {
                "Disconnect anyway"
            } else {
                "Disconnect"
            };
            let on = self.ready();
            self.button(r(W - 270.0, H - 48.0, 140.0, 32.0), label, Hit::Go, on, true);
            self.button(r(W - 120.0, H - 48.0, 100.0, 32.0), "Cancel", Hit::Cancel, true, false);
            self.g.end();
            if crate::access::on() {
                use crate::access::{Role, from_text, publish};
                let hits: Vec<(R, bool)> = self.hits.iter().map(|h| (h.0, self.focus == Some(h.1))).collect();
                let v = from_text(&self.g.said.borrow(), &hits, Role::Button);
                publish(self.hwnd, if self.map { "Map network drive" } else { "Disconnect network drives" }, self.s, v);
            }
        }
        unsafe {
            let _ = EndPaint(self.hwnd, &ps);
        }
    }
    fn map_page(&mut self) {
        let t = self.theme;
        self.g.text(
            "Choose a drive letter and the folder it should lead to.",
            r(20.0, 16.0, W - 40.0, 24.0),
            F::Left,
            t.sub,
        );
        self.g.text("Drive", r(20.0, 60.0, 64.0, 32.0), F::Left, t.text);
        let l = self.letter.map_or("None free".into(), |l| format!("{l}:"));
        self.button(r(90.0, 60.0, 90.0, 32.0), &format!("{l}   \u{25BE}"), Hit::Letter, true, false);
        self.g.text("Folder", r(20.0, 112.0, 64.0, 32.0), F::Left, t.text);
        let q = FOLDER;
        self.g.round(q, 4.0, t.field);
        self.g.frame(q, 4.0, if self.focus.is_none() { t.accent } else { t.line }, 1.0);
        self.button(r(400.0, 112.0, 80.0, 32.0), "Browse\u{2026}", Hit::Browse, true, false);
        self.g.text(r"Example: \\server\share", r(97.0, 146.0, 300.0, 20.0), F::SmallLeft, t.sub);
        self.tick(r(84.0, 170.0, 300.0, 26.0), "Reconnect when I sign in", self.keep, Hit::Keep);
        self.tick(r(84.0, 198.0, 300.0, 26.0), "Use a different account", self.other, Hit::Other);
    }
    fn list_page(&mut self) {
        let t = self.theme;
        let v = match &self.drives {
            None => {
                return self.g.text(
                    "Looking for network drives\u{2026}",
                    r(20.0, 16.0, W - 40.0, 24.0),
                    F::Left,
                    t.sub,
                );
            }
            Some(v) if v.is_empty() => {
                return self.g.text("There are no network drives.", r(20.0, 16.0, W - 40.0, 24.0), F::Left, t.sub);
            }
            Some(v) => v.clone(),
        };
        self.g.text("Choose the drives to disconnect.", r(20.0, 16.0, W - 40.0, 24.0), F::Left, t.sub);
        // Two columns once one is full; there are at most 26.
        let room = ((H - 104.0 - 50.0) / ROW) as usize;
        let (cols, tall) = if v.len() <= room { (1, ROW) } else { (v.len().div_ceil(room * 2).clamp(2, 4), ROW / 2.0) };
        let cw = (W - 32.0) / cols as f32;
        let per = ((H - 104.0 - 50.0) / tall) as usize;
        for (i, m) in v.iter().enumerate() {
            let q = r(16.0 + (i / per) as f32 * cw, 46.0 + (i % per) as f32 * tall, cw - 4.0, tall - 2.0);
            let on = self.picked.iter().any(|p| p == m.name());
            self.tick(
                q,
                &format!("{}  {}{}", m.drive, m.remote, if m.live { "" } else { "  (not connected)" }),
                on,
                Hit::Drive(i),
            );
        }
    }
}

/// A folder on the network, picked in Windows' folder window.
fn browse(h: HWND) -> Option<String> {
    use windows::Win32::System::Com::*;
    use windows::Win32::UI::Shell::*;
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        d.SetOptions(FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR).ok()?;
        if let Ok(n) = shell::item_from_path(crate::model::NETWORK) {
            let _ = d.SetDefaultFolder(&n);
        }
        d.Show(Some(h)).ok()?;
        d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok().map(shell::take)
    }
}

unsafe extern "system" fn edit_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _: usize, parent: usize) -> LRESULT {
    unsafe {
        let k = VIRTUAL_KEY(wp.0 as u16);
        match m {
            WM_KEYDOWN if matches!(k, VK_RETURN | VK_ESCAPE | VK_TAB) => {
                let _ = PostMessageW(Some(HWND(parent as _)), WM_EDIT_KEY, wp, LPARAM(0));
                return LRESULT(0);
            }
            WM_CHAR if matches!(wp.0, 9 | 13 | 27) => return LRESULT(0),
            WM_SETFOCUS => {
                let _ = PostMessageW(Some(HWND(parent as _)), WM_EDIT_KEY, WPARAM(0), LPARAM(0));
            }
            WM_GETOBJECT => crate::access::name_box(h, "Folder"),
            _ => {}
        }
        DefSubclassProc(h, m, wp, lp)
    }
}

unsafe extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(r) = crate::access::message(h, m, wp, lp) {
        return r;
    }
    let mine =
        |w: &Option<Rc<RefCell<Net>>>| w.as_ref().filter(|n| n.try_borrow().map_or(true, |n| n.hwnd == h)).cloned();
    let Some(n) = WIN.with(|w| mine(&w.borrow())) else { return unsafe { DefWindowProcW(h, m, wp, lp) } };
    unsafe {
        if m == WM_NCDESTROY {
            if let Some(n) = WIN.take() {
                let n = n.borrow();
                let _ = DeleteObject(n.font.into());
                let _ = DeleteObject(n.brush.into());
            }
            return LRESULT(0);
        }
        let Ok(mut p) = n.try_borrow_mut() else { return DefWindowProcW(h, m, wp, lp) };
        if m == WM_CTLCOLOREDIT {
            let c = |c: u32| COLORREF((c & 0xff) << 16 | c & 0xff00 | (c >> 16) & 0xff);
            let dc = HDC(wp.0 as _);
            SetTextColor(dc, c(p.theme.text));
            SetBkColor(dc, c(p.theme.field));
            return LRESULT(p.brush.0 as isize);
        }
        let at = |p: &Net| {
            let (x, y) = ((lp.0 & 0xffff) as i16 as f32 / p.s, (lp.0 >> 16 & 0xffff) as i16 as f32 / p.s);
            p.hits.iter().rev().find(|q| q.0.has(x, y)).map(|q| q.1)
        };
        match m {
            WM_PAINT => {
                p.paint();
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_GOT => {
                while let Ok(g) = p.rx.try_recv() {
                    p.take(g);
                }
            }
            WM_MOUSEMOVE => {
                let o = at(&p);
                if o == p.hover {
                    return LRESULT(0);
                }
                p.hover = o;
                let mut t = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: h,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut t);
            }
            0x2A3 => p.hover = None, // WM_MOUSELEAVE
            WM_LBUTTONDOWN => {
                if let Some(o) = at(&p) {
                    p.focus = Some(o);
                    p.click(o);
                }
            }
            WM_KEYDOWN => p.key(VIRTUAL_KEY(wp.0 as u16)),
            WM_EDIT_KEY if wp.0 == 0 => p.focus = None,
            WM_EDIT_KEY => p.key(VIRTUAL_KEY(wp.0 as u16)),
            WM_ACTIVATE => {
                if wp.0 & 0xffff == 0 {
                    menu::cancel();
                }
                drop(p);
                return DefWindowProcW(h, m, wp, lp);
            }
            WM_CLOSE => p.close = true,
            WM_DPICHANGED => {
                p.s = (wp.0 & 0xffff) as f32 / 96.0;
                p.g.scale = p.s;
                let q = *(lp.0 as *const RECT);
                p.lay();
                drop(p);
                let _ = SetWindowPos(
                    h,
                    None,
                    q.left,
                    q.top,
                    q.right - q.left,
                    q.bottom - q.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                return LRESULT(0);
            }
            _ => {
                drop(p);
                return DefWindowProcW(h, m, wp, lp);
            }
        }
        let _ = InvalidateRect(Some(h), None, false);
        // Menus and closing send messages of their own, so without the borrow.
        let (close, menu) = (p.close, std::mem::take(&mut p.menu));
        let (g, t, letters, now, s) = (p.g.sibling(), p.theme, p.letters(), p.letter, p.s);
        drop(p);
        if close {
            let _ = DestroyWindow(h);
        } else if menu && !letters.is_empty() {
            let mut pt = POINT { x: (90.0 * s) as i32, y: (94.0 * s) as i32 };
            let _ = ClientToScreen(h, &mut pt);
            let rows = letters
                .iter()
                .map(|l| Row::new(&format!("{l}:"), Kind::Path(l.to_string())).check(Some(*l) == now))
                .collect();
            if let Some(Kind::Path(l)) = menu::show(h, &mut Menu { rows, ..Default::default() }, pt, g, t, false) {
                n.borrow_mut().letter = l.chars().next();
                let _ = InvalidateRect(Some(h), None, false);
            }
        }
        LRESULT(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn addresses() {
        assert_eq!(tidy(r"  \\nas\files\ ").unwrap(), r"\\nas\files");
        assert_eq!(tidy("//nas/files/sub").unwrap(), r"\\nas\files\sub");
        assert_eq!(tidy("\"\\\\nas\\my files\"").unwrap(), r"\\nas\my files");
        assert_eq!(tidy("https://dav.example.com/x/").unwrap(), "https://dav.example.com/x/");
        for bad in ["", "nas", r"\\nas", r"\\nas\", r"\\\files", r"C:\x", r"\\nas\\x"] {
            assert!(tidy(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn letters_left() {
        let m = [Mapped { drive: "Z:".into(), remote: r"\\a\b".into(), live: false }];
        let v = free_letters(0b1101, &m); // A, C and D are there
        assert_eq!((v[0], v.len(), v.contains(&'B'), v.contains(&'C')), ('Y', 22, true, false));
    }
}
