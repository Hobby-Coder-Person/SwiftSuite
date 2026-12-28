//! Checks drag and drop end to end by calling the window's registered drop
//! target on its own thread. Usage: drop_check <empty work folder>
use std::cell::Cell;
use swiftexplorer::{app, shell};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{Interface, w};

thread_local!(static STEP: Cell<u32> = const { Cell::new(0) });

fn drop(h: HWND, file: &str, x: f32, y: f32, keys: MODIFIERKEYS_FLAGS) -> DROPEFFECT {
    unsafe {
        let raw = GetPropW(h, w!("OleDropTargetInterface")).0;
        let t = IDropTarget::from_raw_borrowed(&raw).expect("drop target registered").clone();
        let s = GetDpiForWindow(h) as f32 / 96.0;
        let mut p = POINT { x: (x * s) as i32, y: (y * s) as i32 };
        let _ = ClientToScreen(h, &mut p);
        let pt = POINTL { x: p.x, y: p.y };
        let d = shell::data_object(&[shell::Pidl::parse(file).unwrap()]).unwrap();
        let mut e = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        t.DragEnter(&d, keys | MK_LBUTTON, pt, &mut e).unwrap();
        e = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        t.DragOver(keys | MK_LBUTTON, pt, &mut e).unwrap();
        let shown = e;
        e = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        t.Drop(&d, keys, pt, &mut e).unwrap();
        shown
    }
}

fn root() -> String {
    std::env::args().nth(1).unwrap()
}

unsafe extern "system" fn tick(_: HWND, _: u32, _: usize, _: u32) {
    unsafe {
        let h = FindWindowW(w!("SwiftExplorer"), None).unwrap_or_default();
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid != std::process::id() {
            return;
        }
        let r = root();
        let n = STEP.get();
        STEP.set(n + 1);
        let has = |p: &str| std::path::Path::new(&format!("{r}\\{p}")).exists();
        match n {
            // Row 1 is the folder "target"; the space below the rows is the open folder.
            0 => println!(
                "move onto folder: effect {}",
                drop(h, &format!("{r}\\view\\one.txt"), 300.0, 176.0, MODIFIERKEYS_FLAGS(0)).0
            ),
            1 => println!("  moved: {}", !has("view\\one.txt") && has("view\\target\\one.txt")),
            2 => println!(
                "ctrl copy onto folder: effect {}",
                drop(h, &format!("{r}\\view\\two.txt"), 300.0, 176.0, MK_CONTROL).0
            ),
            3 => println!("  copied: {}", has("view\\two.txt") && has("view\\target\\two.txt")),
            4 => println!(
                "move into open folder: effect {}",
                drop(h, &format!("{r}\\outside.txt"), 300.0, 600.0, MODIFIERKEYS_FLAGS(0)).0
            ),
            5 => println!("  moved: {}", !has("outside.txt") && has("view\\outside.txt")),
            6 => println!(
                "move onto its own folder: effect {}",
                drop(h, &format!("{r}\\view\\two.txt"), 300.0, 600.0, MODIFIERKEYS_FLAGS(0)).0
            ),
            7 => println!("  untouched: {}", has("view\\two.txt") && !has("view\\two - Copy.txt")),
            // With the right button, our own menu asks; M is "Move here".
            8 => println!(
                "right-button drop: effect {}",
                drop(h, &format!("{r}\\right.txt"), 300.0, 600.0, MK_RBUTTON).0
            ),
            9 => {
                println!(
                    "  asked first: {}",
                    has("right.txt") && FindWindowW(w!("SwiftMenu"), None).is_ok_and(|m| IsWindowVisible(m).as_bool())
                );
                let _ = PostMessageW(Some(h), WM_KEYDOWN, WPARAM(b'M' as usize), LPARAM(1));
            }
            10 => println!("  moved: {}", !has("right.txt") && has("view\\right.txt")),
            // The window closes while this is being copied.
            11 => {
                drop(h, &format!("{r}\\large.bin"), 300.0, 600.0, MK_CONTROL);
                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            _ => {}
        }
    }
}

fn main() {
    let r = root();
    std::fs::create_dir_all(format!("{r}\\view\\target")).unwrap();
    for f in ["view\\one.txt", "view\\two.txt", "outside.txt", "right.txt"] {
        std::fs::write(format!("{r}\\{f}"), "x").unwrap();
    }
    std::fs::write(format!("{r}\\large.bin"), vec![1u8; 700 << 20]).unwrap();
    unsafe { SetTimer(None, 0, 1200, Some(tick)) };
    app::run(vec![format!("{r}\\view")], false).unwrap();
    let size = |p: &str| std::fs::metadata(format!("{r}\\{p}")).map_or(0, |m| m.len());
    println!("copy finished after the window closed: {}", size("view\\large.bin") == size("large.bin"));
}
