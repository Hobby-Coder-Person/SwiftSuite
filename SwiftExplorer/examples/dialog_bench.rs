//! Our Properties window and right-click menu against the stock ones, in one
//! process and on a separate desktop, so nothing appears on the user's screen.
//! Usage: dialog_bench <file or folder>...
use std::time::Instant;
use swiftexplorer::gfx::{Gfx, Theme};
use swiftexplorer::{engine::wide, props, shell};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::IBindCtx;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{BOOL, PCWSTR, PWSTR, w};

unsafe extern "system" fn dialog(h: HWND, l: LPARAM) -> BOOL {
    unsafe {
        let mut b = [0u16; 32];
        let n = GetClassNameW(h, &mut b) as usize;
        if String::from_utf16_lossy(&b[..n]) == "#32770" && IsWindowVisible(h).as_bool() {
            *(l.0 as *mut HWND) = h;
        }
    }
    true.into()
}
fn find() -> HWND {
    let mut h = HWND::default();
    unsafe {
        let _ = EnumWindows(Some(dialog), LPARAM(&mut h as *mut _ as isize));
    }
    h
}
fn pump() {
    unsafe {
        let mut m = MSG::default();
        while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}
fn wait(mut done: impl FnMut() -> bool) -> f64 {
    let t = Instant::now();
    while !done() && t.elapsed().as_secs() < 10 {
        pump();
        std::thread::sleep(std::time::Duration::from_micros(300));
    }
    t.elapsed().as_secs_f64() * 1000.0
}
fn show(what: &str, mut v: Vec<f64>) {
    let all = v.iter().map(|x| format!("{x:.0}")).collect::<Vec<_>>().join(" ");
    let first = v[0];
    v.remove(0);
    v.sort_by(f64::total_cmp);
    println!("  {what:<34} first {first:6.1} ms, then median {:6.1} ms   ({all})", v[v.len() / 2]);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    unsafe {
        if std::env::var_os("SWX_HIDDEN").is_none() {
            std::env::set_var("SWX_HIDDEN", "1");
            let d = CreateDesktopW(w!("swx_bench"), PCWSTR::null(), None, DESKTOP_CONTROL_FLAGS(0), 0x1000_0000, None)
                .unwrap();
            let mut name = wide("swx_bench");
            let si = STARTUPINFOW {
                cb: size_of::<STARTUPINFOW>() as u32,
                lpDesktop: PWSTR(name.as_mut_ptr()),
                ..Default::default()
            };
            let mut pi = PROCESS_INFORMATION::default();
            let mut cl = wide(&format!(
                "\"{}\" {}",
                std::env::current_exe().unwrap().display(),
                args.iter().map(|a| format!("\"{a}\"")).collect::<Vec<_>>().join(" ")
            ));
            CreateProcessW(
                None,
                Some(PWSTR(cl.as_mut_ptr())),
                None,
                None,
                true,
                PROCESS_CREATION_FLAGS(0),
                None,
                None,
                &si,
                &mut pi,
            )
            .unwrap();
            if WaitForSingleObject(pi.hProcess, 55_000) != WAIT_OBJECT_0 {
                println!("took too long; stopped");
                let _ = TerminateProcess(pi.hProcess, 1);
            }
            let _ = CloseDesktop(d);
            return;
        }
        // The hidden desktop has no text input service; every new window would
        // wait two seconds for it, ours and theirs alike.
        windows_core::link!("imm32.dll" "system" fn ImmDisableIME(thread: u32) -> BOOL);
        let _ = ImmDisableIME(u32::MAX);
        shell::com_init();
        let g = Gfx::new().unwrap();
        for p in &args {
            println!("{p}");
            let (mut stock, mut ours, mut menu) = (vec![], vec![], vec![]);
            for _ in 0..5 {
                let t = Instant::now();
                props::open(None, vec![p.clone()], g.sibling(), Theme::new(false, 0xff0067c0), false, false);
                ours.push(t.elapsed().as_secs_f64() * 1000.0);
                let h = FindWindowW(w!("SwiftProps"), None).unwrap();
                wait(|| {
                    false || {
                        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                        pump();
                        !IsWindow(Some(h)).as_bool()
                    }
                });

                let w = wide(p);
                let t = Instant::now();
                let _ = SHObjectProperties(None, SHOP_FILEPATH, PCWSTR(w.as_ptr()), PCWSTR::null());
                let call = t.elapsed().as_secs_f64() * 1000.0;
                stock.push(call + wait(|| !find().is_invalid()));
                let h = find();
                if h.is_invalid() {
                    println!("  the stock window did not appear");
                } else {
                    let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                    wait(|| find().is_invalid());
                }

                // The stock menu cannot be drawn before this has finished.
                let t = Instant::now();
                let cm: IContextMenu = shell::array_of(&[shell::Pidl::parse(p).unwrap()])
                    .unwrap()
                    .BindToHandler(None::<&IBindCtx>, &BHID_SFUIObject)
                    .unwrap();
                let m = CreatePopupMenu().unwrap();
                let _ = cm.QueryContextMenu(m, 0, 1, 0x7fff, CMF_EXPLORE | CMF_CANRENAME);
                menu.push(t.elapsed().as_secs_f64() * 1000.0);
                let _ = DestroyMenu(m);
            }
            show("our Properties", ours);
            show("stock Properties", stock);
            show("stock menu, filling it", menu);
        }
    }
}
