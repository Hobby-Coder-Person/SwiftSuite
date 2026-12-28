//! Times Explorer's own folder view (IExplorerBrowser, hosted in a window here).
//! Reads one path per line; prints milliseconds until every item is in the view.
use std::io::Write;
use std::time::{Duration, Instant};
use swiftexplorer::{engine, shell};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::w;

fn main() {
    shell::com_init();
    unsafe {
        let h = CreateWindowExW(
            WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!("Explorer view"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            60,
            60,
            1280,
            800,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        let b: IExplorerBrowser = CoCreateInstance(&ExplorerBrowser, None, CLSCTX_INPROC_SERVER).unwrap();
        let fs = FOLDERSETTINGS { ViewMode: FVM_DETAILS.0 as u32, fFlags: 0 };
        b.Initialize(h, &RECT { left: 0, top: 0, right: 1260, bottom: 760 }, Some(&fs)).unwrap();
        for line in std::io::stdin().lines() {
            let path = line.unwrap();
            let hidden = engine::ATTR_HIDDEN | engine::ATTR_SYSTEM;
            let l = engine::list_dir(&path, &Default::default(), |_| true).unwrap();
            let want = l.entries.iter().filter(|e| e.attrs & hidden != hidden).count() as i32;
            let id = shell::Pidl::parse(&path).unwrap();
            let start = Instant::now();
            b.BrowseToIDList(id.0, 0).unwrap();
            let mut got;
            loop {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
                got = b
                    .GetCurrentView::<IFolderView>()
                    .ok()
                    .filter(|v| {
                        v.GetFolder::<IShellItem>()
                            .ok()
                            .and_then(|f| f.GetDisplayName(SIGDN_FILESYSPATH).ok())
                            .is_some_and(|n| shell::take(n).eq_ignore_ascii_case(&path))
                    })
                    .and_then(|v| v.ItemCount(SVGIO_ALLVIEW).ok())
                    .unwrap_or(-1);
                if got >= want || start.elapsed() > Duration::from_secs(10) {
                    break;
                }
                MsgWaitForMultipleObjects(None, false, 1, QS_ALLINPUT);
            }
            println!("{got} of {want} items {:.1} ms", start.elapsed().as_secs_f64() * 1000.0);
            std::io::stdout().flush().unwrap();
        }
        let _ = b.Destroy();
    }
}
