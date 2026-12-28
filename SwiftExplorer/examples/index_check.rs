//! Compares the elevated NTFS index with a normal scan. Read-only; one UAC prompt.
//! Usage: index_check <folder to compare> [more folders]
use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::Instant;
use swiftexplorer::{engine, mft};

fn collect(run: impl FnOnce(&(dyn Fn(engine::Listing) + Sync))) -> HashSet<String> {
    let out = Mutex::new(HashSet::new());
    run(&|l: engine::Listing| {
        out.lock().unwrap().extend((0..l.len()).map(|i| l.name(i).trim_matches('\\').to_lowercase()))
    });
    out.into_inner().unwrap()
}

/// Bytes under a folder, not following links. Second value: folders that could not be read.
fn walk(p: &str, denied: &mut u32) -> u64 {
    let Ok(l) = engine::list_dir(p, &AtomicBool::new(false), |_| true) else {
        *denied += 1;
        return 0;
    };
    (0..l.len())
        .map(|i| {
            let e = &l.entries[i];
            match (e.is_dir(), e.attrs & 0x400 != 0) {
                (true, true) => 0,
                (true, false) => walk(&format!("{}\\{}", p.trim_end_matches('\\'), l.name(i)), denied),
                _ => e.size,
            }
        })
        .sum()
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a[0] == "--index-helper" {
        return mft::helper::serve(&a[1]);
    }
    engine::expose_placeholders();
    let no = AtomicBool::new(false);
    for root in &a {
        let t = Instant::now();
        let ix = match mft::helper::index(root.chars().next().unwrap()) {
            Ok(ix) => ix,
            Err(e) => {
                println!("{root}: index failed: {e}");
                continue;
            }
        };
        println!(
            "{root}: drive index of {} items by method {} in {:.2} s (first one includes the prompt)",
            ix.len(),
            ix.method,
            t.elapsed().as_secs_f64()
        );
        let t = Instant::now();
        drop(mft::helper::index(root.chars().next().unwrap()));
        println!("  again: {:.2} s", t.elapsed().as_secs_f64());
        let rel = root[2..].trim_matches('\\').to_string();
        for q in ["*.dll", "read", "*.json"] {
            let t = Instant::now();
            let fast = collect(|s| ix.search(q, &rel, true, &no, s));
            let tf = t.elapsed();
            let t = Instant::now();
            let slow = collect(|s| engine::search(root, q, true, &no, s));
            let ts = t.elapsed();
            let only_f: Vec<_> = fast.difference(&slow).take(4).collect();
            let only_s: Vec<_> = slow.difference(&fast).take(4).collect();
            println!(
                "  {q}: index {} in {tf:.0?}, scan {} in {ts:.0?}; only index {} {only_f:?}; only scan {} {only_s:?}",
                fast.len(),
                slow.len(),
                fast.difference(&slow).count(),
                slow.difference(&fast).count()
            );
        }
        let sizes = ix.child_sizes(&rel);
        let l = engine::list_dir(root, &no, |_| true).unwrap();
        let start = Instant::now();
        for i in (0..l.len()).filter(|&i| l.entries[i].is_dir() && l.entries[i].attrs & 0x400 == 0) {
            if start.elapsed().as_secs() > 15 {
                break;
            }
            let n = l.name(i);
            let mut denied = 0;
            let s = walk(&format!("{}\\{n}", root.trim_end_matches('\\')), &mut denied);
            let f = sizes.get(&n.to_lowercase()).copied();
            if f != Some(s) {
                println!("  size {n}: index {f:?}, scan {s}, unreadable folders {denied}");
            } else {
                println!("  size {n}: same, {}", engine::format_size(s));
            }
        }
    }
}
