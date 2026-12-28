//! Measurements against the stand-in cloud, which runs as a process of its own.
//!   sdbench [items] [folder]     measure
//!   sdbench mock [items]         only the stand-in; prints its address, runs until Enter
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use swiftdrive::{
    cf,
    engine::{self, Cmd, Config, Handle},
    graph::Graph,
    mock::{Mock, ROOT},
    time,
};

const BIG: usize = 512 << 20;

fn mock(n: usize) {
    let m = Mock::start();
    {
        let mut s = m.s.lock().unwrap();
        let t = time::now() - 864_000_000_000;
        // Five files to a folder, folders ten to a level: the shape of a real account.
        let mut dirs = vec![ROOT.to_string()];
        for i in 0..n {
            let p = dirs[(i / 6) / 10].clone();
            if i % 6 == 0 {
                dirs.push(s.add(&p, &format!("Folder {i}"), None, t))
            } else {
                let d = dirs.last().unwrap().clone();
                s.add(&d, &format!("Document {i}.txt"), Some(format!("This is document {i}.").into_bytes()), t);
            }
        }
        if n > 0 {
            s.add(
                ROOT,
                "big.bin",
                Some((0..BIG / 8).flat_map(|i| (i as u64).wrapping_mul(0x9E3779B97F4A7C15).to_le_bytes()).collect()),
                t,
            );
        }
        if let Ok(p) = std::env::var("SDBENCH_PICTURE") {
            s.add(ROOT, "picture.jpg", Some(std::fs::read(p).unwrap()), t);
        }
    }
    println!("{}", m.url());
    let _ = std::io::stdout().flush();
    // Commands for the measurement: write <path>, stat <path>, speed <bytes per second>.
    for l in std::io::stdin().lock().lines().map_while(Result::ok) {
        match l.split_once(' ') {
            Some(("write", p)) => {
                let mut s = m.s.lock().unwrap();
                let id = s.find(p).unwrap();
                s.write(&id, b"changed in the cloud".to_vec());
                println!("ok");
            }
            Some(("stat", p)) => {
                let s = m.s.lock().unwrap();
                println!("{}", s.find(p).map_or(-1, |i| s.nodes[&i].data.len() as i64));
            }
            Some(("speed", n)) => {
                m.speed.store(n.parse().unwrap_or(0), std::sync::atomic::Ordering::Relaxed);
                println!("ok");
            }
            _ => break,
        }
        let _ = std::io::stdout().flush();
    }
}

fn memory() -> (f64, f64) {
    use windows::Win32::System::{ProcessStatus::*, Threading::GetCurrentProcess};
    let mut c = PROCESS_MEMORY_COUNTERS::default();
    let _ = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut c, size_of_val(&c) as u32) };
    (c.WorkingSetSize as f64 / 1048576.0, c.PeakWorkingSetSize as f64 / 1048576.0)
}
fn cpu() -> f64 {
    use windows::Win32::{Foundation::FILETIME, System::Threading::*};
    let mut t = [FILETIME::default(); 4];
    let [a, b, k, u] = &mut t;
    let _ = unsafe { GetProcessTimes(GetCurrentProcess(), a, b, k, u) };
    [k, u].iter().map(|t| ((t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64) as f64 / 1e7).sum()
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.first().is_some_and(|x| x == "mock") {
        return mock(a.get(1).and_then(|x| x.parse().ok()).unwrap_or(0));
    }
    let n: usize = a.first().and_then(|x| x.parse().ok()).unwrap_or(100_000);
    let base = Path::new(a.get(1).map_or("target/bench", String::as_str)).to_path_buf();
    let base = std::path::absolute(base).unwrap();
    if std::env::var_os("SDBENCH_INNER").is_none() {
        // The measured process keeps files open until its end, so this one cleans up.
        assert!(!base.exists(), "{} already exists", base.display());
        let ok = std::process::Command::new(std::env::current_exe().unwrap())
            .args(&a)
            .env("SDBENCH_INNER", "1")
            .status()
            .unwrap()
            .success();
        let _ = cf::unregister(&base.join("root"));
        std::fs::remove_dir_all(&base).unwrap();
        std::process::exit(!ok as i32);
    }
    let root = base.join("root");
    std::fs::create_dir_all(&root).unwrap();
    // The log stays open until the end, so it lives elsewhere.
    unsafe { std::env::set_var("SWIFTDRIVE_DATA", std::env::temp_dir()) };
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["mock", &n.to_string()])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = std::io::BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok);
    let mut inp = child.stdin.take().unwrap();
    let url = out.next().unwrap();
    let mut tell = |s: &str| {
        writeln!(inp, "{s}").unwrap();
        out.next().unwrap()
    };
    let start = || {
        let mut c = Config::new(&root);
        c.poll = Duration::from_millis(500);
        c.recycle = false;
        engine::start(c, Arc::new(Graph::new(&url, Box::new(|_| Ok("test".into())))), &base.join("sync.db")).unwrap()
    };
    let idle = |h: &Handle| {
        while !h.shared.status.lock().unwrap().ready || h.ask(Cmd::Busy) != "0" {
            std::thread::sleep(Duration::from_millis(5))
        }
    };
    let secs = |t: Instant| t.elapsed().as_secs_f64();

    let t = Instant::now();
    let h = start();
    idle(&h);
    let s = secs(t);
    println!("first sync of {n} items      {s:8.2} s   {:.0} items/s", n as f64 / s);
    println!("processor time               {:8.2} s", cpu());
    println!("memory now / at most         {:8.0} / {:.0} MB", memory().0, memory().1);
    let c = cpu();
    std::thread::sleep(Duration::from_secs(5));
    println!("processor when idle          {:8.2} %   of one core, asking twice a second", (cpu() - c) / 5.0 * 100.0);
    drop(h);
    println!(
        "database                     {:8.1} MB",
        std::fs::metadata(base.join("sync.db")).unwrap().len() as f64 / 1048576.0
    );

    let t = Instant::now();
    let h = start();
    idle(&h);
    println!("restart, everything checked  {:8.2} s", secs(t));

    let t = Instant::now();
    let f = std::fs::read(root.join("big.bin")).unwrap();
    assert_eq!(f.len(), BIG);
    drop(f);
    println!("open an online 512 MB file   {:8.2} s   {:.0} MB/s", secs(t), 512.0 / secs(t));

    let lag = |f: &mut dyn FnMut() -> bool| {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed().as_secs() < 30, "change did not arrive");
            std::thread::sleep(Duration::from_millis(2));
        }
        secs(t)
    };
    std::fs::write(root.join("Folder 0").join("new.txt"), b"hello").unwrap();
    println!(
        "new file reaches the cloud   {:8.2} s   includes the {:.1} s settling time",
        lag(&mut || tell("stat Folder 0/new.txt") == "5"),
        h.shared.cfg.settle.as_secs_f64()
    );
    tell("write Folder 0/Document 1.txt");
    let p = root.join("Folder 0").join("Document 1.txt");
    println!(
        "cloud change reaches the PC  {:8.2} s   includes waiting for the next question",
        lag(&mut || std::fs::metadata(&p).is_ok_and(|m| m.len() == 20))
    );

    let (d, k) = (root.join("Many"), 2000);
    std::fs::create_dir(&d).unwrap();
    let t = Instant::now();
    for i in 0..k {
        std::fs::write(d.join(format!("{i}.txt")), format!("small file {i}")).unwrap()
    }
    while tell(&format!("stat Many/{}.txt", k - 1)) == "-1" || h.ask(Cmd::Busy) != "0" {
        std::thread::sleep(Duration::from_millis(20))
    }
    println!("upload {k} small files      {:8.2} s   {:.0} files/s", secs(t), k as f64 / secs(t));
    println!("problems                     {:8}", h.shared.status.lock().unwrap().problems.len());
    println!(
        "requests' bytes up / down    {} / {}",
        h.shared.graph.up.load(Relaxed),
        h.shared.graph.down.load(Relaxed)
    );
    drop(h);
    cf::unregister(&root).unwrap();
    drop(tell);
    drop(inp);
    let _ = child.wait();
}
