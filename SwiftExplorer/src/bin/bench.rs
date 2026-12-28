//! Times listing + sorting against the way Explorer does it (one shell object
//! per file). `bench [folder]`; without a folder it makes a temporary one with
//! 20,000 files. Read-only on real folders.
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;
use swiftexplorer::{engine::*, shell};
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::*;

fn best(n: usize, mut f: impl FnMut() -> usize) -> (f64, usize) {
    let mut b = f64::MAX;
    let mut c = 0;
    for _ in 0..n {
        let t = Instant::now();
        c = f();
        b = b.min(t.elapsed().as_secs_f64() * 1000.0);
    }
    (b, c)
}

fn shell_way(dir: &str) -> usize {
    unsafe {
        let sf: IShellFolder =
            shell::Pidl::parse(dir).unwrap().item().unwrap().BindToHandler(None::<&IBindCtx>, &BHID_SFObject).unwrap();
        let mut en = None;
        let _ = sf.EnumObjects(
            HWND::default(),
            (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0 | SHCONTF_INCLUDEHIDDEN.0 | SHCONTF_INCLUDESUPERHIDDEN.0) as u32,
            &mut en,
        );
        let en: IEnumIDList = en.unwrap();
        let mut v: Vec<*mut ITEMIDLIST> = Vec::new();
        loop {
            let mut got = [std::ptr::null_mut(); 64];
            let mut n = 0u32;
            let _ = en.Next(&mut got, Some(&mut n));
            if n == 0 {
                break;
            }
            v.extend(&got[..n as usize]);
        }
        v.sort_by(|a, b| ((sf.CompareIDs(LPARAM(0), *a, *b).0 & 0xffff) as i16).cmp(&0));
        let n = v.len();
        v.iter().for_each(|p| CoTaskMemFree(Some(*p as _)));
        n
    }
}

fn main() {
    shell::com_init();
    expose_placeholders();
    let arg = std::env::args().nth(1);
    let made = arg.is_none().then(|| {
        let d = std::env::temp_dir().join(format!("swx_bench_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for i in 0..20000 {
            std::fs::write(
                d.join(format!(
                    "report {} final ({}).{}",
                    i * 7919 % 20000,
                    i % 13,
                    ["txt", "jpg", "docx", "rs"][i % 4]
                )),
                b"",
            )
            .unwrap();
        }
        d
    });
    let dir = arg.unwrap_or_else(|| {
        made.as_ref().unwrap().canonicalize().unwrap().to_str().unwrap().trim_start_matches(r"\\?\").to_string()
    });
    let no = AtomicBool::new(false);
    let (list, n) = best(5, || list_dir(&dir, &no, |_| true).unwrap().len());
    let l = list_dir(&dir, &no, |_| true).unwrap();
    let (srt, _) = best(5, || {
        let mut i: Vec<u32> = (0..l.len() as u32).collect();
        sort(&l, &mut i, SortBy::Name, false, &|_| 0, false);
        i.len()
    });
    let (sh, m) = best(3, || shell_way(&dir));
    println!(
        "{n} items: list {list:.1} ms + sort {srt:.1} ms = {:.1} ms; shell objects ({m}) {sh:.1} ms; {:.1}x faster",
        list + srt,
        sh / (list + srt)
    );
    let hits = AtomicUsize::new(0);
    let t = Instant::now();
    search(&dir, "*.txt", true, &no, &|h| {
        hits.fetch_add(h.len(), Relaxed);
    });
    println!("recursive search *.txt: {} hits in {:.0} ms", hits.load(Relaxed), t.elapsed().as_secs_f64() * 1000.0);
    if let Some(d) = made {
        std::fs::remove_dir_all(d).unwrap();
    }
}
