use std::path::Path;
use swiftdrive::{cf, db::Item, time};
fn main() {
    cf::expose_placeholders();
    // A new folder on an NTFS drive.
    let b = std::env::args().nth(1).expect("usage: pin <new folder>");
    let b = Path::new(&b);
    assert!(!b.exists());
    std::fs::create_dir_all(b).unwrap();
    println!("{:?}", cf::register(b));
    let p = b.join("a.txt");
    for (name, bit) in [("free up", "+U"), ("keep", "+P"), ("hidden", "+H"), ("readonly", "+R")] {
        let _ = std::process::Command::new("attrib").args(["-R", "-H"]).arg(&p).status();
        let _ = std::fs::remove_file(&p);
        std::fs::write(&p, "12345").unwrap();
        std::process::Command::new("attrib").arg(bit).arg(&p).status().unwrap();
        let a = || format!("{:#x}", cf::stat(&p).unwrap().attrs);
        let x = a();
        let r1 = cf::convert(&cf::open_meta(&p, true).unwrap(), "id1");
        let y = a();
        let i = Item {
            name: "a.txt".into(),
            id: "id1".into(),
            size: 5,
            mtime: time::now(),
            ctime: time::now(),
            ..Default::default()
        };
        let r2 = cf::mark(&cf::open_meta(&p, true).unwrap(), Some(&i), None);
        println!("{name}: before {x}, linked {r1:?} {y}, details updated {r2:?} {}", a());
    }
    let _ = std::process::Command::new("attrib").args(["-R", "-H"]).arg(&p).status();
    println!("{:?} {:?}", cf::unregister(b), std::fs::remove_dir_all(b));
}
