//! Times a normal (unelevated) name search. Usage: scan_time <folder> <query>
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let t = std::time::Instant::now();
    let n = AtomicUsize::new(0);
    swiftexplorer::engine::search(&a[0], &a[1], true, &AtomicBool::new(false), &|l| {
        n.fetch_add(l.len(), Relaxed);
    });
    println!("{} hits in {:.2} s", n.into_inner(), t.elapsed().as_secs_f64());
}
