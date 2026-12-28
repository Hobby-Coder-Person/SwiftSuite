//! A small process without a window of its own that stands by while we take
//! Explorer's place. A program that starts `explorer.exe C:\folder` directly
//! asks nobody which file manager to use, so the window that appears is closed
//! before it is seen, and ours opens at the same place. Nothing is put into
//! Explorer: windows are watched from outside, as screen readers do.
use crate::handover;
use crate::shell::Pidl;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{PCWSTR, w};

const CLASS: PCWSTR = w!("SwiftExplorerHelper");

pub fn start() {
    start_with(std::env::current_exe().unwrap_or_default().to_string_lossy().into_owned());
}
pub fn start_with(exe: String) {
    // With ordinary rights only; the next ordinary window sees to it otherwise.
    if !crate::files::raised() && unsafe { FindWindowExW(None, None, CLASS, None) }.is_err() {
        let _ = std::process::Command::new(exe).arg("--helper").spawn();
    }
}
pub fn stop() {
    unsafe {
        let Ok(h) = FindWindowExW(None, None, CLASS, None) else { return };
        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
        let t = Instant::now();
        while IsWindow(Some(h)).as_bool() && t.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

const OPEN: usize = 0x5377_4f70;
/// Has the helper, which has the user's ordinary rights, open it instead.
pub fn pass_on(what: &str) -> bool {
    let s: Vec<u16> = what.encode_utf16().collect();
    let d = COPYDATASTRUCT { dwData: OPEN, cbData: (s.len() * 2) as u32, lpData: s.as_ptr() as _ };
    unsafe {
        let Ok(h) = FindWindowExW(None, None, CLASS, None) else { return false };
        let mut done = 0;
        SendMessageTimeoutW(
            h,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&raw const d as isize),
            SMTO_ABORTIFHUNG,
            3000,
            Some(&mut done),
        );
        done == 1
    }
}

pub fn run() {
    unsafe {
        let Ok(_one) = CreateMutexW(None, true, w!("Local\\SwiftExplorerHelper")) else { return };
        // The one before may be on its way out.
        if GetLastError() == ERROR_ALREADY_EXISTS
            && !matches!(WaitForSingleObject(_one, 2500), WAIT_OBJECT_0 | WAIT_ABANDONED)
        {
            return;
        }
        let inst = GetModuleHandleW(None).unwrap_or_default();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: inst.into(),
            lpszClassName: CLASS,
            ..Default::default()
        });
        let Ok(_h) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(inst.into()),
            None,
        ) else {
            return;
        };
        SetWinEventHook(
            EVENT_OBJECT_CREATE,
            EVENT_OBJECT_CREATE,
            None,
            Some(made),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            DispatchMessageW(&m);
        }
    }
}
extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if m == WM_COPYDATA {
            let d = &*(l.0 as *const COPYDATASTRUCT);
            if d.dwData != OPEN || d.lpData.is_null() {
                return LRESULT(0);
            }
            let s = std::slice::from_raw_parts(d.lpData as *const u16, d.cbData as usize / 2);
            let started = std::env::current_exe()
                .and_then(|e| std::process::Command::new(e).arg("--open").arg(String::from_utf16_lossy(s)).spawn());
            if let Ok(p) = &started {
                touch();
                let _ = AllowSetForegroundWindow(p.id());
            }
            return LRESULT(started.is_ok() as isize);
        }
        if m == WM_DESTROY {
            PostQuitMessage(0);
        }
        DefWindowProcW(h, m, w, l)
    }
}

unsafe extern "system" fn made(_: HWINEVENTHOOK, _: u32, h: HWND, object: i32, _: i32, _: u32, _: u32) {
    if object != OBJID_WINDOW.0 || handover::class_of(h) != "CabinetWClass" {
        return;
    }
    // Shift held: Explorer itself is wanted.
    if unsafe { GetAsyncKeyState(VK_SHIFT.0 as i32) } < 0 {
        return;
    }
    show(h, false);
    let h = h.0 as isize;
    std::thread::spawn(move || {
        let h = HWND(h as _);
        crate::shell::com_init();
        let ok = asked(h).is_some_and(|path| {
            off_taskbar(h);
            let ours = open(&path);
            if let Some(o) = ours {
                pass_selection(h, o);
                unsafe {
                    let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            ours.is_some()
        });
        if !ok {
            show(h, true);
        }
    });
}

/// See-through rather than hidden: Explorer shows its window itself, later.
fn show(h: HWND, on: bool) {
    unsafe {
        let s = GetWindowLongW(h, GWL_EXSTYLE);
        if on {
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
            SetWindowLongW(h, GWL_EXSTYLE, s & !(WS_EX_LAYERED.0 as i32));
        } else {
            SetWindowLongW(h, GWL_EXSTYLE, s | WS_EX_LAYERED.0 as i32);
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 0, LWA_ALPHA);
        }
    }
}

/// The place that the new window is to show, if that is one for us.
fn asked(h: HWND) -> Option<String> {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(5) {
        if !unsafe { IsWindow(Some(h)) }.as_bool() {
            return None;
        }
        let Some(v) = handover::browser_of(h).and_then(|b| handover::view_of(&b).ok()) else {
            std::thread::sleep(Duration::from_millis(15));
            continue;
        };
        let path = handover::place_of(&v).ok()?.name(SIGDN_DESKTOPABSOLUTEPARSING)?;
        return handover::ours(&path).then_some(path);
    }
    None
}

fn off_taskbar(h: HWND) {
    unsafe {
        if let Ok(t) = CoCreateInstance::<_, ITaskbarList>(&TaskbarList, None, CLSCTX_INPROC_SERVER) {
            let _ = t.HrInit().and_then(|_| t.DeleteTab(h));
        }
    }
}

/// What Explorer was asked to select it has selected once it has read the
/// folder. It is then selected in our window.
fn pass_selection(from: HWND, to: HWND) {
    let Some(v) = handover::browser_of(from).and_then(|b| handover::view_of(&b).ok()) else { return };
    let (t, mut count) = (Instant::now(), -1);
    while t.elapsed() < Duration::from_millis(1500) {
        let chosen: Vec<Pidl> = unsafe {
            v.Items::<IShellItemArray>(SVGIO_SELECTION)
                .and_then(|a| (0..a.GetCount()?).map(|i| SHGetIDListFromObject(&a.GetItemAt(i)?).map(Pidl)).collect())
                .unwrap_or_default()
        };
        if chosen.is_empty() {
            // Nothing selected and no more items coming: nothing was asked for.
            // The sooner it closes the better, as programs can still find it.
            let n = unsafe { v.ItemCount(SVGIO_ALLVIEW) }.unwrap_or(-1);
            if n == count && t.elapsed() > Duration::from_millis(80) {
                return;
            }
            count = n;
            std::thread::sleep(Duration::from_millis(40));
            continue;
        }
        // Ours enters the list of windows a moment after it appears.
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end {
            if let Some(o) = handover::browser_of(to).and_then(|b| handover::view_of(&b).ok()) {
                let ids: Vec<_> = chosen.iter().map(|p| unsafe { ILFindLastID(p.0) } as *const _).collect();
                let _ = unsafe {
                    o.SelectAndPositionItems(
                        ids.len() as u32,
                        ids.as_ptr(),
                        None,
                        (SVSI_SELECT.0 | SVSI_DESELECTOTHERS.0 | SVSI_ENSUREVISIBLE.0) as u32,
                    )
                };
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        return;
    }
}

/// Counts as input from the user, and does nothing.
pub fn touch() {
    unsafe { SendInput(&[INPUT { r#type: INPUT_MOUSE, ..Default::default() }], size_of::<INPUT>() as i32) };
}

/// Our window at that place, once it is in front.
fn open(path: &str) -> Option<HWND> {
    let exe = std::env::current_exe().ok()?;
    let p = std::process::Command::new(exe).arg("--show").arg(path).spawn().ok()?;
    unsafe {
        // Only who had the last input may bring a window to the front. An empty
        // input makes that us, and we pass it on.
        touch();
        let _ = AllowSetForegroundWindow(p.id());
        // Until ours is there, the other one keeps its place in front.
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(4) {
            let f = GetForegroundWindow();
            let mut id = 0;
            GetWindowThreadProcessId(f, Some(&mut id));
            if id == p.id() {
                return Some(f);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        // Something else took the front meanwhile. Ours is there all the same.
        let mut next = None;
        while let Ok(w) = FindWindowExW(None, next, w!("SwiftExplorer"), None) {
            let mut id = 0;
            GetWindowThreadProcessId(w, Some(&mut id));
            if id == p.id() {
                return Some(w);
            }
            next = Some(w);
        }
    }
    None
}
