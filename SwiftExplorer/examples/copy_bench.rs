//! Our copy engine against the shell's, both without windows.
//! Usage: copy_bench <new folder> <new folder on another drive>
use std::time::Instant;
use swiftexplorer::shell::{self, Op, OpDone, Pidl};
use swiftexplorer::{engine, files};

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [one, two] = &a[..] else { return println!("two new folders, please") };
    assert!(!std::fs::exists(one).unwrap() && !std::fs::exists(two).unwrap(), "the folders must not exist yet");
    engine::expose_placeholders();
    shell::com_init();
    let src = format!("{one}\\src");
    for d in 0..12 {
        std::fs::create_dir_all(format!("{src}\\small\\{d}")).unwrap();
        for f in 0..50 {
            std::fs::write(format!("{src}\\small\\{d}\\{f}.txt"), vec![b'a' + (f % 26) as u8; 200 + f * 300]).unwrap();
        }
    }
    let mut x = 1u32;
    std::fs::write(
        format!("{src}\\large"),
        (0..200 << 20)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 24) as u8
            })
            .collect::<Vec<u8>>(),
    )
    .unwrap();
    std::fs::create_dir_all(two).unwrap();
    let time = |f: &dyn Fn() -> OpDone| {
        let t = Instant::now();
        let d = f();
        assert!(d.error.is_none(), "{:?}", d.error);
        t.elapsed().as_secs_f64() * 1000.0
    };
    let item = |p: &str| vec![Pidl::parse(p).unwrap()];
    for (what, name, to) in [
        ("600 small files, same drive", "small", one),
        ("600 small files, other drive", "small", two),
        ("one 200 MB file, same drive", "large", one),
        ("one 200 MB file, other drive", "large", two),
    ] {
        let (mut ours, mut shells, mut del, mut sdel) = (vec![], vec![], vec![], vec![]);
        // Take turns, so that caches help both alike.
        for i in 0..4 {
            for us in [i % 2 == 0, i % 2 != 0] {
                let dst = format!("{to}\\out{i}{us}");
                std::fs::create_dir_all(&dst).unwrap();
                let op = || Op::Copy { items: item(&format!("{src}\\{name}")), to: dst.clone() };
                if us { &mut ours } else { &mut shells }
                    .push(time(&|| if us { files::perform(None, op()) } else { shell::perform(None, op()) }));
                let op = || Op::Delete { items: item(&dst), permanent: true };
                if us { &mut del } else { &mut sdel }
                    .push(time(&|| if us { files::perform(None, op()) } else { shell::perform(None, op()) }));
            }
        }
        let m = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            format!("{:7.0} ms ({:.0}-{:.0})", (v[1] + v[2]) / 2.0, v[0], v[3])
        };
        println!("{what}\n  copy    ours {}   shell {}", m(&mut ours), m(&mut shells));
        println!("  delete  ours {}   shell {}", m(&mut del), m(&mut sdel));
    }
    for d in [one, two] {
        let _ = files::perform(None, Op::Delete { items: item(d), permanent: true });
    }
}
