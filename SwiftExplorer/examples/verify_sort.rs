//! Checks our ordering against the shell: folder grouping per column, and name
//! order over a large real folder.
use std::sync::atomic::AtomicBool;
use swiftexplorer::engine::*;
use swiftexplorer::shell::*;
use windows::Win32::Foundation::LPARAM;
use windows::Win32::System::Com::IBindCtx;
use windows::Win32::UI::Shell::{BHID_SFObject, ILFindLastID, IShellFolder, StrCmpLogicalW};
use windows_core::PCWSTR;

fn main() {
    com_init();
    let d = std::env::temp_dir().join(format!("swx_sort_{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("a_old_file.txt"), b"x").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1200));
    std::fs::create_dir(d.join("z_new_folder")).unwrap();
    let dir = d.canonicalize().unwrap().to_str().unwrap().trim_start_matches(r"\\?\").to_string();
    let p = pidls_in(&dir, &[("z_new_folder".into(), 0), ("a_old_file.txt".into(), 0)]);
    unsafe {
        let sf: IShellFolder =
            Pidl::parse(&dir).unwrap().item().unwrap().BindToHandler(None::<&IBindCtx>, &BHID_SFObject).unwrap();
        for (c, n) in [(0, "name"), (1, "size"), (2, "type"), (3, "modified")] {
            let r = sf.CompareIDs(LPARAM(c), ILFindLastID(p[0].0), ILFindLastID(p[1].0));
            println!("{n}: folder vs file = {}", (r.0 & 0xffff) as i16);
        }
    }
    std::fs::remove_dir_all(&d).unwrap();
    for dir in [r"C:\Windows\System32", r"C:\Windows\WinSxS"] {
        let l = list_dir(dir, &AtomicBool::new(false), |_| true).unwrap();
        let mut idx: Vec<u32> = (0..l.len() as u32).collect();
        sort(&l, &mut idx, SortBy::Name, false, &|_| 0, false);
        let mut bad = Vec::new();
        for w in idx.windows(2) {
            let (a, b) = (l.entries[w[0] as usize], l.entries[w[1] as usize]);
            let (x, y) = (wide(&l.name(w[0] as usize)), wide(&l.name(w[1] as usize)));
            if a.is_dir() == b.is_dir() && unsafe { StrCmpLogicalW(PCWSTR(x.as_ptr()), PCWSTR(y.as_ptr())) } > 0 {
                bad.push((l.name(w[0] as usize), l.name(w[1] as usize)));
            }
        }
        println!(
            "{dir}: {} items, {} neighbours out of shell order {:?}",
            l.len(),
            bad.len(),
            &bad[..bad.len().min(6)]
        );
    }
}
