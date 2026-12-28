//! The tray icon and its menu.
use crate::engine::{self, Cmd, Handle};
use crate::graph::Graph;
use crate::{auth, data_dir, ipc, popup, shell};
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering::Relaxed};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{PCWSTR, w};

const TRAY: u32 = WM_APP + 1;
const SHOW: u32 = WM_APP + 2;
const PAUSE: u32 = WM_APP + 3;
static WINDOW: AtomicIsize = AtomicIsize::new(0);
static TASKBAR: AtomicU32 = AtomicU32::new(0);
thread_local!(static APP: RefCell<Option<App>> = const { RefCell::new(None) });

struct App {
    h: Handle,
    shown: String,
    held: bool,
    /// Resume by itself at this time.
    until: Option<std::time::Instant>,
    /// The newest activity already written to the file.
    kept: i64,
}

pub fn message(t: &str) {
    let t = crate::cf::wides(t);
    unsafe { MessageBoxW(None, PCWSTR(t.as_ptr()), w!("SwiftDrive"), MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND) };
}
pub fn quit() {
    let w = WINDOW.load(Relaxed);
    if w == 0 {
        std::process::exit(0)
    }
    unsafe {
        let _ = PostMessageW(Some(HWND(w as _)), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

/// Open the window above the icon. Can be called from any thread.
pub fn show() {
    let w = WINDOW.load(Relaxed);
    if w != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(w as _)), SHOW, WPARAM(0), LPARAM(0));
        }
    }
}
/// When a pause made elsewhere ends: after so many hours, or not by itself (0).
pub fn pause_ends(hours: u64) {
    let w = WINDOW.load(Relaxed);
    if w != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(w as _)), PAUSE, WPARAM(hours as usize), LPARAM(0));
        }
    }
}
/// Time left of a pause that ends by itself.
pub fn resumes() -> Option<std::time::Duration> {
    APP.with(|a| a.try_borrow().ok()?.as_ref()?.until).map(|t| t.saturating_duration_since(std::time::Instant::now()))
}

/// What the engine reports. Only these words are read back from the file.
const WORDS: [&str; 10] = [
    "Created folder",
    "Moved",
    "Uploaded",
    "Deleted from the cloud",
    "Deleted here",
    "Downloaded",
    "Freed up",
    "Moved here",
    "Updated",
    "Kept both copies",
];

/// Recent files survive a restart.
fn remember(sh: &engine::Shared) {
    let t = std::fs::read_to_string(data_dir().join("activity.txt")).unwrap_or_default();
    let mut s = sh.status.lock().unwrap();
    for l in t.lines() {
        let mut w = l.splitn(3, '\t');
        if let (Some(at), Some(what), Some(rel)) = (w.next().and_then(crate::time::from_iso), w.next(), w.next())
            && let Some(what) = WORDS.iter().find(|x| **x == what)
        {
            s.activity.push_back((at, what, rel.into()));
        }
    }
    s.activity.truncate(100);
}
fn keep(sh: &engine::Shared, kept: &mut i64) {
    let t: String = {
        let s = sh.status.lock().unwrap();
        let new = s.activity.front().map_or(0, |a| a.0);
        if new == *kept {
            return;
        }
        *kept = new;
        s.activity.iter().map(|(t, what, rel)| format!("{}\t{what}\t{rel}\n", crate::time::to_iso(*t))).collect()
    };
    let _ = std::fs::write(data_dir().join("activity.txt"), t);
}

/// Menus follow the dark or light setting of Windows.
fn theme_menus() {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    unsafe {
        let Ok(m) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        // Without a name: SetPreferredAppMode.
        if let Some(f) = GetProcAddress(m, windows_core::PCSTR(135 as _)) {
            let f: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            f(1);
        }
    }
}

pub fn run() -> Result<(), String> {
    // Started again: show the running one.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    if ipc::request(&["show"]).is_ok() {
        return Ok(());
    }
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    theme_menus();
    let mut cfg = ipc::config();
    // `SWIFTDRIVE_MOCK=<address>` talks to the stand-in cloud instead (demo and tests).
    let mock = std::env::var("SWIFTDRIVE_MOCK").ok();
    if mock.is_some() {
        cfg.recycle = false
    }
    if mock.is_none() && !auth::signed_in() {
        return Err("Sign in first: sdctl login <client-id>. The README explains how to get one.".into());
    }
    let g = match mock {
        Some(u) => Graph::new(&u, Box::new(|_| Ok("test".into()))),
        None => Graph::new("https://graph.microsoft.com/v1.0", auth::source()),
    };
    let h = engine::start(cfg, Arc::new(g), &data_dir().join("sync.db"))?;
    ipc::serve(&h)?;
    remember(&h.shared);
    unsafe {
        let m = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let c = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: m.into(),
            lpszClassName: w!("SwiftDriveTray"),
            ..Default::default()
        };
        RegisterClassW(&c);
        let win = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            c.lpszClassName,
            w!("SwiftDrive"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(m.into()),
            None,
        )
        .map_err(|e| e.to_string())?;
        TASKBAR.store(RegisterWindowMessageW(w!("TaskbarCreated")), Relaxed);
        popup::create(h.shared.clone(), Box::new(h.asker())).map_err(|e| e.to_string())?;
        APP.set(Some(App { h, shown: String::new(), held: false, until: None, kept: 0 }));
        WINDOW.store(win.0 as isize, Relaxed);
        icon(win, NIM_ADD, "SwiftDrive", None);
        SetTimer(Some(win), 1, 1000, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    popup::destroy();
    if let Some(mut a) = APP.take() {
        keep(&a.h.shared, &mut a.kept)
    }
    Ok(())
}

fn icon(win: HWND, what: NOTIFY_ICON_MESSAGE, tip: &str, balloon: Option<&str>) {
    let mut d = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: win,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: TRAY,
        ..Default::default()
    };
    unsafe {
        static ICON: AtomicIsize = AtomicIsize::new(0);
        if ICON.load(Relaxed) == 0 {
            let mut small = HICON::default();
            ExtractIconExW(w!("imageres.dll"), -1043, None, Some(&mut small), 1);
            if small.is_invalid() {
                small = LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
            }
            ICON.store(small.0 as isize, Relaxed);
        }
        d.hIcon = HICON(ICON.load(Relaxed) as _);
        let put = |to: &mut [u16], s: &str| {
            let n = to.len() - 1;
            for (a, b) in to[..n].iter_mut().zip(s.encode_utf16()) {
                *a = b
            }
        };
        put(&mut d.szTip, tip);
        if let Some(b) = balloon {
            d.uFlags |= NIF_INFO;
            put(&mut d.szInfo, b);
            put(&mut d.szInfoTitle, "SwiftDrive");
        }
        let _ = Shell_NotifyIconW(what, &d);
    }
}

unsafe extern "system" fn proc(win: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_TIMER => APP.with_borrow_mut(|a| {
                let Some(a) = a else { return };
                if a.until.is_some_and(|t| std::time::Instant::now() >= t) {
                    a.until = None;
                    a.h.shared.pause(false);
                }
                keep(&a.h.shared, &mut a.kept);
                let (k, t) = ipc::state(&a.h.shared);
                let held = k == "held";
                let news = (held && !a.held).then_some("Many items were deleted on this PC. They are still in OneDrive. Click the cloud to delete them there too, or to bring them back.");
                a.held = held;
                if t != a.shown || news.is_some() {
                    icon(win, NIM_MODIFY, &format!("SwiftDrive\n{t}"), news);
                    a.shown = t;
                }
            }),
            TRAY if lp.0 as u32 == WM_LBUTTONUP => popup::toggle(win),
            TRAY if matches!(lp.0 as u32, WM_RBUTTONUP | WM_CONTEXTMENU) => {
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                menu(win, p, false);
            }
            SHOW => popup::show(win),
            PAUSE => APP.with_borrow_mut(|a| if let Some(a) = a { a.until = (wp.0 > 0).then(|| std::time::Instant::now() + std::time::Duration::from_secs(wp.0 as u64 * 3600)) }),
            WM_CLOSE => {
                icon(win, NIM_DELETE, "", None);
                let _ = DestroyWindow(win);
            }
            WM_DESTROY => PostQuitMessage(0),
            _ if m != 0 && m == TASKBAR.load(Relaxed) => icon(win, NIM_ADD, "SwiftDrive", None),
            _ => return DefWindowProcW(win, m, wp, lp),
        }
        LRESULT(0)
    }
}

pub fn menu(win: HWND, p: POINT, left: bool) {
    // Nothing of the app may stay borrowed while the menu is open: the timer runs on.
    let mut both = None;
    APP.with_borrow(|a| both = a.as_ref().map(|a| (a.h.shared.clone(), a.h.asker())));
    let Some((sh, ask)) = both else { return };
    let (kind, text) = ipc::state(&sh);
    let paused = kind == "paused";
    let auto = shell::autostarts();
    let pick = unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let add = |id: usize, t: &str, grey: bool| {
            let t = crate::cf::wides(&t.replace('&', "&&"));
            let _ = AppendMenuW(m, if grey { MF_STRING | MF_GRAYED } else { MF_STRING }, id, PCWSTR(t.as_ptr()));
        };
        let line = || drop(AppendMenuW(m, MF_SEPARATOR, 0, None));
        add(0, &text, true);
        line();
        if kind == "held" {
            add(1, "Delete them from OneDrive too", false);
            add(2, "Bring the deleted items back", false);
            line();
        }
        add(3, "Open folder", false);
        add(4, "View online", false);
        add(5, "Sync now", false);
        if !sh.status.lock().unwrap().problems.is_empty() {
            add(6, "Show what can't be synced", false)
        }
        line();
        if paused {
            add(7, "Resume syncing", false)
        } else {
            add(8, "Pause for 2 hours", false);
            add(9, "Pause for 8 hours", false);
            add(10, "Pause for 24 hours", false);
        }
        line();
        add(12, if auto { "Don't start with Windows" } else { "Start with Windows" }, false);
        add(11, "Quit SwiftDrive", false);
        let _ = SetForegroundWindow(win);
        let r = TrackPopupMenu(
            m,
            if left { TPM_RIGHTALIGN } else { TPM_LEFTALIGN } | TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            p.x,
            p.y,
            None,
            win,
            None,
        )
        .0;
        let _ = DestroyMenu(m);
        r
    };
    let pause = |hours: u64| {
        sh.pause(true);
        APP.with_borrow_mut(|a| {
            if let Some(a) = a {
                a.until = Some(std::time::Instant::now() + std::time::Duration::from_secs(hours * 3600))
            }
        });
    };
    match pick {
        1 => drop(ask(Cmd::ConfirmDeletes)),
        2 => drop(ask(Cmd::RestoreDeletes)),
        3 => shell::open(&sh.cfg.root.to_string_lossy()),
        4 => shell::open(crate::graph::HOME),
        5 => drop(ask(Cmd::Sync)),
        6 => {
            let t: Vec<String> =
                sh.status.lock().unwrap().problems.iter().take(25).map(|(r, w)| format!("{r}\n    {w}")).collect();
            std::thread::spawn(move || message(&t.join("\n")));
        }
        7 => sh.pause(false),
        8 => pause(2),
        9 => pause(8),
        10 => pause(24),
        11 => quit(),
        12 => {
            if let Err(e) = shell::autostart(!auto) {
                message(&e)
            }
        }
        _ => {}
    }
}
