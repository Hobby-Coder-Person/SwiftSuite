//! Everything here works in folders named `swx_…` that the test itself made.
//! In test builds the engine refuses to touch anything else (see `fence`).
use super::*;
use std::collections::BTreeMap;
use std::fs;
use std::os::windows::fs::OpenOptionsExt;

/// Answers from a script; remembers what it was asked.
struct Script {
    pick: Box<dyn Fn(&Clash) -> Option<Pick> + Sync>,
    answer: Answer,
    yes: bool,
    asked: Mutex<Vec<String>>,
}
impl Ui for Script {
    fn clashes(&self, c: &[Clash]) -> Option<Vec<Pick>> {
        self.asked.lock().unwrap().push(format!("clash {}", c.len()));
        c.iter().map(|c| (self.pick)(c)).collect()
    }
    fn trouble(&self, t: &Trouble) -> Answer {
        self.asked.lock().unwrap().push(format!(
            "{:?} {} {:x} {:?}",
            t.what,
            split(&t.path).unwrap().1,
            code(&t.error),
            t.who
        ));
        self.answer
    }
    fn confirm(&self, _: &Confirm) -> bool {
        self.yes
    }
}
fn script(p: Option<Pick>, answer: Answer) -> Script {
    Script { pick: Box::new(move |_| p), answer, yes: true, asked: Default::default() }
}
/// Where Cargo put this test program: on the drive of the project.
fn built() -> PathBuf {
    std::env::current_exe().unwrap().parent().unwrap().to_path_buf()
}
/// Whether the project and temp are on different drives. Moving between them is a copy only then.
fn two_drives() -> bool {
    let drive = |p: PathBuf| p.components().next().unwrap().as_os_str().to_ascii_lowercase();
    drive(built()) != drive(std::env::temp_dir())
}
/// A new folder in temp, or on the drive this project is on.
fn dir(tag: &str, other: bool) -> String {
    let base = if other { built() } else { std::env::temp_dir() };
    let d = base.join(format!("swx_f_{tag}_{}", std::process::id()));
    fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap().to_str().unwrap().trim_start_matches(r"\\?\").to_string()
}
fn put(p: &str, s: &str) {
    fs::create_dir_all(long(&split(p).unwrap().0)).unwrap();
    fs::write(long(p), s).unwrap();
}
fn get(p: &str) -> Option<String> {
    fs::read_to_string(long(p)).ok()
}
/// Every file and folder below, with contents.
fn tree(d: &str) -> BTreeMap<String, Option<String>> {
    let mut out = BTreeMap::new();
    let mut todo = vec![String::new()];
    while let Some(rel) = todo.pop() {
        for e in fs::read_dir(long(&format!("{d}{rel}"))).unwrap() {
            let e = e.unwrap();
            let r = format!("{rel}\\{}", e.file_name().to_str().unwrap());
            if e.file_type().unwrap().is_dir() {
                out.insert(r.clone(), None);
                todo.push(r);
            } else {
                out.insert(r, fs::read_to_string(e.path()).ok());
            }
        }
    }
    out
}
fn go(act: Act, items: &[&str], to: &str, ui: &dyn Ui) -> OpDone {
    carry_out(
        Do::Put { act, items: items.iter().map(|s| s.to_string()).collect(), to: to.into() },
        ui,
        &Live::default(),
    )
}
/// Remove a folder made by `dir`.
fn wipe(d: &str) {
    assert!(d.contains(r"\swx_f_"));
    let o = Mutex::new(Outcome::default());
    run(
        Act::Delete,
        vec![Task { src: d.into(), dst: String::new(), names: Names::Ask, pick: None }],
        &Quiet,
        &Live::default(),
        &o,
    );
    assert!(meta(d).is_err(), "{:?}", o.into_inner().unwrap().error);
}

#[test]
fn copies_a_tree_exactly() {
    for other in [false, true] {
        let (a, b) = (dir("tree", false), dir("treeto", other));
        for i in 0..300 {
            put(&format!(r"{a}\t\many\{i}.txt"), &format!("file {i}"));
        }
        let deep = format!(r"{a}\t\{}\{}\{}", "x".repeat(120), "y".repeat(120), "z".repeat(100));
        put(&format!(r"{deep}\deep 名.txt"), "deep");
        fs::create_dir_all(format!(r"{a}\t\empty")).unwrap();
        put(&format!(r"{a}\t\web.txt"), "w");
        fs::write(format!(r"{a}\t\web.txt:Zone.Identifier"), "[ZoneTransfer]").unwrap();
        put(&format!(r"{a}\t\ro.txt"), "r");
        set_attrs(&format!(r"{a}\t\ro.txt"), 3).unwrap();
        set_attrs(&format!(r"{a}\t\empty"), 2).unwrap();
        fs::write(format!(r"{a}\t\big.bin"), vec![7u8; 40 << 20]).unwrap();
        let old = tree(&a);
        let live = Live::default();
        let d = carry_out(Do::Put { act: Act::Copy, items: vec![format!(r"{a}\t")], to: b.clone() }, &Quiet, &live);
        assert!(d.error.is_none(), "{:?}", d.error);
        assert_eq!(tree(&a), old);
        assert_eq!(tree(&b), old);
        assert_eq!(live.files.load(Relaxed), 304);
        assert_eq!(get(&format!(r"{b}\t\web.txt:Zone.Identifier")).unwrap(), "[ZoneTransfer]");
        for f in ["ro.txt", "empty"] {
            let (x, y) = (meta(&format!(r"{a}\t\{f}")).unwrap(), meta(&format!(r"{b}\t\{f}")).unwrap());
            assert_eq!((x.attrs | 0x2020, x.time), (y.attrs | 0x2020, y.time), "{f}"); // "archive" is set, "not indexed" comes from the folder
        }
        assert_eq!(d.undo, [Undo::Remove { at: format!(r"{b}\t") }]);
        assert_eq!(d.created, [format!(r"{b}\t")]);
        wipe(&a);
        wipe(&b);
    }
}

#[test]
fn choices_are_obeyed() {
    for (other, act) in [(false, Act::Copy), (true, Act::Copy), (false, Act::Move), (true, Act::Move)] {
        for (pick, want) in
            [(Some(Pick::Replace), "new"), (Some(Pick::Skip), "old"), (Some(Pick::Both), "old"), (None, "old")]
        {
            let (a, b) = (dir("pick", false), dir("pickto", other));
            put(&format!(r"{a}\d\f.txt"), "new");
            put(&format!(r"{a}\d\only.txt"), "only");
            put(&format!(r"{b}\d\f.txt"), "old");
            set_attrs(&format!(r"{b}\d\f.txt"), 1).unwrap();
            let ui = script(pick, Answer::Cancel);
            let d = go(act, &[&format!(r"{a}\d")], &b, &ui);
            assert_eq!(*ui.asked.lock().unwrap(), ["clash 1"]);
            assert_eq!(get(&format!(r"{b}\d\f.txt")).unwrap(), want);
            assert_eq!(get(&format!(r"{b}\d\f (2).txt")).as_deref(), (pick == Some(Pick::Both)).then_some("new"));
            // "Cancel" comes before anything is touched.
            assert_eq!(get(&format!(r"{b}\d\only.txt")).is_some(), pick.is_some());
            let kept = act == Act::Copy || matches!(pick, None | Some(Pick::Skip));
            assert_eq!(get(&format!(r"{a}\d\f.txt")).is_some(), kept, "{act:?} {pick:?}");
            assert_eq!(meta(&format!(r"{a}\d")).is_ok(), kept);
            assert_eq!(d.error.is_some(), pick.is_none());
            assert!(!tree(&b).keys().any(|k| k.ends_with(".swift")));
            set_attrs(&format!(r"{b}\d\f.txt"), 0).unwrap();
            wipe(&a);
            wipe(&b);
        }
    }
}

#[test]
fn failures_leave_the_old_file() {
    let (a, b) = (dir("fail", false), dir("failto", true));
    let (src, dst) = (format!(r"{a}\f.txt"), format!(r"{b}\f.txt"));
    put(&src, "new");
    put(&dst, "old");
    for act in [Act::Copy, Act::Move] {
        // The file to replace is open.
        let lock = fs::File::options().read(true).share_mode(1).open(&dst).unwrap();
        let ui = script(Some(Pick::Replace), Answer::Skip);
        go(act, &[&src], &b, &ui);
        let asked = ui.asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 2, "{asked:?}");
        assert!(asked[1].contains("[\""), "names the program: {asked:?}");
        drop(lock);
        // The source cannot be read.
        let lock = fs::File::options().read(true).write(true).share_mode(0).open(&src).unwrap();
        go(act, &[&src], &b, &script(Some(Pick::Replace), Answer::Skip));
        drop(lock);
        assert_eq!((get(&src).unwrap(), get(&dst).unwrap()), ("new".into(), "old".into()));
        assert_eq!(tree(&b).len(), 1);
    }
    // The same with nothing decided beforehand: the clash scan is bypassed, as
    // when a file appears while the copy is running.
    for act in [Act::Copy, Act::Move] {
        let lock = fs::File::options().read(true).write(true).share_mode(0).open(&src).unwrap();
        let o = Mutex::new(Outcome::default());
        let ui = script(None, Answer::Skip);
        let j = Job {
            act,
            ui: &ui,
            live: &Live::default(),
            out: &o,
            picks: HashMap::new(),
            wrote: Default::default(),
            streams: Default::default(),
            memory: Default::default(),
            big: Mutex::new(()),
            serial: AtomicU64::new(0),
        };
        j.work(vec![Node {
            src: src.clone(),
            dst: dst.clone(),
            names: Names::Ask,
            pick: None,
            top: true,
            record: true,
            cross: true,
        }]);
        drop(lock);
        assert_eq!((get(&src).unwrap(), get(&dst).unwrap()), ("new".into(), "old".into()));
    }
    // Readable but not deletable: the source stays. Between drives a copy arrives.
    fs::remove_file(&dst).unwrap();
    let lock = fs::File::options().read(true).share_mode(1).open(&src).unwrap();
    let ui = script(None, Answer::Skip);
    let d = go(Act::Move, &[&src], &b, &ui);
    println!("{:?}", ui.asked);
    assert!(d.error.is_some());
    drop(lock);
    assert_eq!(get(&src).as_deref(), Some("new"));
    assert_eq!(get(&dst).as_deref(), two_drives().then_some("new"));
    wipe(&a);
    wipe(&b);
}

#[test]
fn cancel_in_the_middle() {
    for act in [Act::Copy, Act::Move] {
        if act == Act::Move && !two_drives() {
            continue; // done at once, with no middle
        }
        for old in [false, true] {
            let (a, b) = (dir("stop", false), dir("stopto", true));
            let (src, dst) = (format!(r"{a}\big.bin"), format!(r"{b}\big.bin"));
            fs::write(&src, vec![1u8; 200 << 20]).unwrap();
            if old {
                put(&dst, "old");
            }
            let live = Live::default();
            std::thread::scope(|s| {
                s.spawn(|| {
                    while live.bytes.load(Relaxed) < 5 << 20 {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    live.cancel.store(true, Relaxed);
                });
                let d = carry_out(
                    Do::Put { act, items: vec![src.clone()], to: b.clone() },
                    &script(Some(Pick::Replace), Answer::Cancel),
                    &live,
                );
                assert_eq!(code(&d.error.unwrap()), 1223);
            });
            assert_eq!(meta(&src).unwrap().size, 200 << 20);
            assert_eq!(tree(&b).len(), old as usize);
            assert_eq!(get(&dst).as_deref(), old.then_some("old"));
            wipe(&a);
            wipe(&b);
        }
    }
}

fn junction(at: &str, to: &str) {
    assert!(
        std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J", at, to])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    );
}
#[test]
fn links_are_only_links() {
    for other in [false, true] {
        let (a, b, t) = (dir("link", false), dir("linkto", other), dir("target", false));
        put(&format!(r"{t}\precious.txt"), "keep");
        put(&format!(r"{a}\d\f.txt"), "f");
        junction(&format!(r"{a}\d\j"), &t);
        junction(&format!(r"{a}\d\loop"), &format!(r"{a}\d"));
        let ui = script(None, Answer::Cancel);
        let d = go(Act::Copy, &[&format!(r"{a}\d")], &b, &ui);
        assert!(d.error.is_none(), "{:?} {:?}", d.error, ui.asked);
        assert!(meta(&format!(r"{b}\d\j")).unwrap().link && meta(&format!(r"{b}\d\loop")).unwrap().link);
        assert_eq!(get(&format!(r"{b}\d\j\precious.txt")).unwrap(), "keep");
        wipe(&b);
        fs::create_dir_all(&b).unwrap();
        assert_eq!(get(&format!(r"{t}\precious.txt")).unwrap(), "keep");
        let d = go(Act::Move, &[&format!(r"{a}\d")], &b, &Quiet);
        assert!(d.error.is_none() && meta(&format!(r"{a}\d")).is_err(), "{:?}", d.error);
        wipe(&b);
        assert_eq!(get(&format!(r"{t}\precious.txt")).unwrap(), "keep");
        wipe(&a);
        wipe(&t);
    }
}

/// The same folder under two names must not eat its own files.
#[test]
fn onto_itself() {
    let a = dir("self", false);
    put(&format!(r"{a}\d\f.txt"), "1");
    put(&format!(r"{a}\d\sub\g.txt"), "2");
    junction(&format!(r"{a}\alias"), &format!(r"{a}\d"));
    for act in [Act::Move, Act::Copy] {
        for src in [r"d\f.txt", r"d\sub", r"alias\f.txt", r"alias\sub"] {
            for to in ["d", "alias"] {
                go(act, &[&format!(r"{a}\{src}")], &format!(r"{a}\{to}"), &script(Some(Pick::Replace), Answer::Skip));
                assert_eq!(get(&format!(r"{a}\d\f.txt")).as_deref(), Some("1"), "{act:?} {src} {to}");
                assert_eq!(get(&format!(r"{a}\d\sub\g.txt")).as_deref(), Some("2"), "{act:?} {src} {to}");
            }
        }
    }
    assert_eq!(get(&format!(r"{a}\d\f - Copy (2).txt")).as_deref(), Some("1"));
    assert_eq!(get(&format!(r"{a}\d\sub - Copy\g.txt")).as_deref(), Some("2"));
    // Into itself, directly and round the corner.
    for to in [r"d", r"d\sub", r"alias\sub"] {
        let ui = script(None, Answer::Skip);
        let d = go(Act::Move, &[&format!(r"{a}\d")], &format!(r"{a}\{to}"), &ui);
        assert!(d.error.is_some() && ui.asked.lock().unwrap()[0].starts_with("Inside"));
    }
    assert_eq!(get(&format!(r"{a}\d\sub\g.txt")).as_deref(), Some("2"));
    wipe(&a);
}

#[test]
fn files_against_folders() {
    for (act, other) in [(Act::Copy, false), (Act::Move, false), (Act::Move, true)] {
        let (a, b) = (dir("kind", false), dir("kindto", other));
        put(&format!(r"{a}\x"), "file");
        put(&format!(r"{b}\x\in.txt"), "in");
        put(&format!(r"{a}\y\in.txt"), "in");
        put(&format!(r"{b}\y"), "file");
        go(act, &[&format!(r"{a}\x"), &format!(r"{a}\y")], &b, &script(Some(Pick::Replace), Answer::Skip));
        assert_eq!(get(&format!(r"{b}\x\in.txt")).as_deref(), Some("in"));
        assert_eq!(get(&format!(r"{b}\y")).as_deref(), Some("file"));
        go(act, &[&format!(r"{a}\x"), &format!(r"{a}\y")], &b, &script(Some(Pick::Both), Answer::Skip));
        assert_eq!(get(&format!(r"{b}\x (2)")).as_deref(), Some("file"));
        assert_eq!(get(&format!(r"{b}\y (2)\in.txt")).as_deref(), Some("in"));
        wipe(&a);
        wipe(&b);
    }
}

#[test]
fn renames() {
    let a = dir("ren", false);
    let ren = |x: &str, y: &str, ui: &dyn Ui| {
        carry_out(Do::Rename(vec![(format!(r"{a}\{x}"), y.into())]), ui, &Live::default())
    };
    put(&format!(r"{a}\one.txt"), "1");
    put(&format!(r"{a}\two.txt"), "2");
    fs::create_dir_all(format!(r"{a}\d1")).unwrap();
    put(&format!(r"{a}\d2\x.txt"), "x");
    let d = ren("one.txt", "ONE.txt", &Quiet);
    assert!(d.error.is_none() && tree(&a).contains_key(r"\ONE.txt"));
    // A taken name never replaces or merges, whatever is answered.
    for p in [None, Some(Pick::Replace), Some(Pick::Skip)] {
        ren("ONE.txt", "two.txt", &script(p, Answer::Skip));
        ren("d2", "d1", &script(p, Answer::Skip));
        assert_eq!(get(&format!(r"{a}\two.txt")).as_deref(), Some("2"));
        assert!(meta(&format!(r"{a}\d2\x.txt")).is_ok() && meta(&format!(r"{a}\ONE.txt")).is_ok());
    }
    let d = ren("ONE.txt", "two.txt", &script(Some(Pick::Both), Answer::Skip));
    assert_eq!(d.created, [format!(r"{a}\two (2).txt")]);
    carry_out(Do::Undo(d.undo), &Quiet, &Live::default());
    assert_eq!(get(&format!(r"{a}\ONE.txt")).as_deref(), Some("1"));
    // Changing the ending is asked about.
    let ui = Script { yes: false, ..script(None, Answer::Skip) };
    assert!(ren("two.txt", "two.exe", &ui).error.is_some() && meta(&format!(r"{a}\two.txt")).is_ok());
    wipe(&a);
}

#[test]
fn undo_and_redo() {
    crate::shell::com_init();
    for other in [false, true] {
        let (a, b) = (dir("undo", false), dir("undoto", other));
        put(&format!(r"{a}\d\1.txt"), "1");
        put(&format!(r"{a}\d\s\2.txt"), "2");
        put(&format!(r"{b}\d\3.txt"), "3");
        let (x, y) = (tree(&a), tree(&b));
        // A move that merges into a folder, there and back and there again.
        let d = go(Act::Move, &[&format!(r"{a}\d")], &b, &Quiet);
        assert!(d.error.is_none());
        let after = tree(&b);
        assert_eq!(after.len(), 5);
        let r = carry_out(Do::Undo(d.undo), &Quiet, &Live::default());
        assert!(r.error.is_none(), "{:?}", r.error);
        assert_eq!((tree(&a), tree(&b)), (x.clone(), y.clone()));
        carry_out(Do::Undo(r.undo), &Quiet, &Live::default());
        assert_eq!(tree(&b), after);
        wipe(&a);
        wipe(&b);
    }
    // Recycle and restore one test folder, leaving nothing behind in the bin.
    let a = dir("undobin", false);
    put(&format!(r"{a}\d\1.txt"), "1");
    let d = carry_out(Do::Delete { items: vec![format!(r"{a}\d")], permanent: false }, &Quiet, &Live::default());
    assert!(d.error.is_none() && meta(&format!(r"{a}\d")).is_err());
    let Undo::MoveBack { at, .. } = &d.undo[0] else { panic!() };
    let (at, note) = (at.clone(), bin_note(at).unwrap());
    assert_eq!(bin_origin(&at).unwrap(), format!(r"{a}\d"));
    // Copied out of the bin it gets its own name back.
    fs::create_dir_all(format!(r"{a}\out")).unwrap();
    let o = go(Act::Copy, &[&at], &format!(r"{a}\out"), &Quiet);
    assert_eq!(o.created, [format!(r"{a}\out\d")]);
    let r = carry_out(Do::Undo(d.undo), &Quiet, &Live::default());
    assert_eq!(get(&format!(r"{a}\d\1.txt")).as_deref(), Some("1"));
    assert!(meta(&note).is_err() && meta(&at).is_err());
    assert_eq!(r.undo, [Undo::Remove { at: format!(r"{a}\d") }]);
    wipe(&a);
}

/// Only the rule is tested. Nothing is ever asked to delete these.
#[test]
fn drives_and_system_folders_are_recognised() {
    let home = std::env::var("USERPROFILE").unwrap();
    for p in [r"C:\", r"D:\", "C:", "", r"\\server\share", r"\\server\share\"] {
        assert!(is_root(p), "{p}");
    }
    for p in [r"C:\Windows", r"c:\windows\", r"C:\Windows\System32", r"C:\Users", &home] {
        assert!(crate::shell::vital(p), "{p}");
    }
    assert!(!is_root(r"C:\a") && !is_root(r"\\server\share\a") && !crate::shell::vital(r"C:\a"));
}

#[test]
fn replacing_keeps_rights() {
    let (a, b) = (dir("acl", false), dir("aclto", false));
    put(&format!(r"{a}\f.txt"), "new");
    put(&format!(r"{b}\f.txt"), "old");
    let ic = |extra: &[&str]| {
        String::from_utf8_lossy(
            &std::process::Command::new("icacls").arg(format!(r"{b}\f.txt")).args(extra).output().unwrap().stdout,
        )
        .to_string()
    };
    ic(&["/deny", "*S-1-5-32-546:(R)"]); // Guests
    assert!(ic(&[]).contains("(DENY)"));
    go(Act::Copy, &[&format!(r"{a}\f.txt")], &b, &script(Some(Pick::Replace), Answer::Cancel));
    assert_eq!(get(&format!(r"{b}\f.txt")).as_deref(), Some("new"));
    assert!(ic(&[]).contains("(DENY)"));
    wipe(&a);
    wipe(&b);
}

#[test]
fn helper_understands_its_arguments() {
    let (a, b) = (dir("helper", false), dir("helperto", false));
    put(&format!(r"{a}\f 名.txt"), "new");
    put(&format!(r"{b}\f 名.txt"), "old");
    put(&format!(r"{a}\gone.txt"), "x");
    let t = |s: String, d: String, pick| Task { src: s, dst: d, names: Names::Ask, pick };
    let v = vec![
        (Act::Copy, t(format!(r"{a}\f 名.txt"), format!(r"{b}\f 名.txt"), Some(Pick::Replace))),
        (Act::Copy, t("folder".into(), format!(r"{b}\made"), None)),
        (Act::Delete, t(format!(r"{a}\gone.txt"), String::new(), None)),
        (Act::Move, t(format!(r"{a}\f 名.txt"), format!(r"{b}\moved.txt"), None)),
    ];
    assert!(run_alone(&helper_args(&v)));
    assert_eq!(
        tree(&b).into_iter().collect::<Vec<_>>(),
        [
            (r"\f 名.txt".into(), Some("new".into())),
            (r"\made".into(), None),
            (r"\moved.txt".into(), Some("new".into()))
        ]
    );
    assert!(tree(&a).is_empty());
    wipe(&a);
    wipe(&b);
}

/// Random trees and answers, checked against a simple model.
#[test]
fn random_trees_lose_nothing() {
    let mut seed = 0x9e3779b97f4a7c15u64;
    let mut rnd = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    for round in 0..120 {
        let (a, b) = (dir("rnd", false), dir("rndto", round % 2 == 1));
        let act = if round % 4 < 2 { Act::Move } else { Act::Copy };
        let mut n = 0;
        for d in [&a, &b] {
            fs::create_dir_all(format!(r"{d}\t")).unwrap();
            for _ in 0..rnd(25) {
                let depth = rnd(4);
                let p = (0..depth).fold(format!(r"{d}\t"), |p, _| format!(r"{p}\d{}", rnd(3)));
                fs::create_dir_all(&p).unwrap();
                n += 1;
                fs::write(format!(r"{p}\f{}", rnd(6)), format!("{round}-{n}")).unwrap();
            }
        }
        let (x, y) = (tree(&a), tree(&b));
        let salt = rnd(1000);
        let choose = move |p: &str| {
            [Pick::Replace, Pick::Skip, Pick::Both][(p.bytes().map(|b| b as u64).sum::<u64>() + salt) as usize % 3]
        };
        let (mut want_a, mut want_b) = (x.clone(), y.clone());
        for (p, v) in &x {
            let Some(v) = v else {
                want_b.entry(p.clone()).or_insert(None);
                continue;
            };
            let pick = y.contains_key(p).then(|| choose(p));
            match pick {
                Some(Pick::Skip) => continue,
                Some(Pick::Both) => want_b.insert(format!("{p} (2)"), Some(v.clone())),
                _ => want_b.insert(p.clone(), Some(v.clone())),
            };
            if act == Act::Move {
                want_a.remove(p);
            }
        }
        if act == Act::Move {
            // Folders go once they are empty.
            while let Some(d) = want_a
                .iter()
                .find(|(p, v)| v.is_none() && !want_a.keys().any(|k| k.starts_with(&format!("{p}\\"))))
                .map(|x| x.0.clone())
            {
                want_a.remove(&d);
            }
        }
        let root = b.clone();
        let ui =
            Script { pick: Box::new(move |c| Some(choose(&c.dst.path[root.len()..]))), ..script(None, Answer::Cancel) };
        let d = go(act, &[&format!(r"{a}\t")], &b, &ui);
        assert!(d.error.is_none(), "{:?}", d.error);
        assert_eq!(tree(&b), want_b, "round {round} {act:?} destination");
        assert_eq!(tree(&a), want_a, "round {round} {act:?} source");
        // Undoing a move brings every moved file back.
        if act == Act::Move && !x.iter().any(|(p, v)| v.is_some() && y.contains_key(p) && choose(p) == Pick::Replace) {
            let r = carry_out(Do::Undo(d.undo), &Quiet, &Live::default());
            assert!(r.error.is_none(), "{:?}", r.error);
            let files =
                |t: BTreeMap<String, Option<String>>| t.into_iter().filter(|x| x.1.is_some()).collect::<Vec<_>>();
            assert_eq!(files(tree(&a)), files(x), "round {round} undone");
        }
        wipe(&a);
        wipe(&b);
    }
}

fn zip_of(path: &str, files: &[(&str, &str)]) {
    use std::io::Write;
    let mut w = zip::ZipWriter::new(fs::File::create(path).unwrap());
    for (n, s) in files {
        w.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
        w.write_all(s.as_bytes()).unwrap();
    }
    w.finish().unwrap();
}
fn take_it(items: &[String], to: &str, cut: bool, ui: &dyn Ui) -> OpDone {
    carry_out(Do::Take { items: items.to_vec(), to: to.into(), cut }, ui, &Live::default())
}
fn members(z: &str) -> Vec<String> {
    let mut v: Vec<String> = archive::names(z).unwrap().into_iter().filter(|x| !x.1.0).map(|x| x.0).collect();
    v.sort();
    v
}

/// A zip that can't be read is said to be so, not just left unpacked.
#[test]
fn a_damaged_zip_is_reported() {
    let d = dir("zipnot", false);
    let (z, to) = (format!("{d}\\z.zip"), format!("{d}\\z"));
    put(&z, "this is not a zip");
    let ui = script(None, Answer::Cancel);
    let live = Live::default();
    let Ready::Ours(job) = prepare(Do::Unzip { zip: z.clone(), to: to.clone() }, &ui, &live) else { panic!() };
    // The zip is on this disk, so nothing is said about a download.
    assert!(!live.counted.load(Relaxed) && live.head.lock().unwrap().is_empty());
    assert!(carry_out(job, &ui, &live).error.is_some());
    assert_eq!(ui.asked.lock().unwrap().len(), 1);
    assert!(meta(&to).is_err());
    wipe(&d);
}

#[test]
fn out_of_a_zip_and_back() {
    let d = dir("zipout", false);
    let z = format!("{d}\\z.zip");
    zip_of(&z, &[("a.txt", "new"), ("s/b.txt", "b"), ("s/c.txt", "c")]);
    let to = format!("{d}\\to");
    put(&format!("{to}\\a.txt"), "old");
    // A name that is taken is asked about. As with any copy, undo takes away
    // what is new and leaves what was replaced.
    let ui = script(Some(Pick::Replace), Answer::Cancel);
    let r = take_it(&[format!("{z}\\a.txt"), format!("{z}\\s")], &to, false, &ui);
    assert!(r.error.is_none(), "{:?}", r.error);
    assert_eq!(*ui.asked.lock().unwrap(), ["clash 1"]);
    assert_eq!(get(&format!("{to}\\a.txt")).unwrap(), "new");
    assert_eq!(tree(&to).len(), 4, "nothing else is left there: {:?}", tree(&to));
    assert!(r.undo.iter().all(|u| !format!("{u:?}").contains("~swiftexplorer")), "{:?}", r.undo);
    assert_eq!(members(&z), ["a.txt", "s/b.txt", "s/c.txt"]);
    let u = carry_out(Do::Undo(r.undo), &Quiet, &Live::default());
    assert!(u.error.is_none(), "{:?}", u.error);
    assert_eq!(tree(&to), BTreeMap::from([("\\a.txt".to_string(), Some("new".to_string()))]));
    // Moving takes it out of the zip, but only what arrived.
    let r = take_it(&[format!("{z}\\a.txt")], &to, true, &script(Some(Pick::Skip), Answer::Cancel));
    assert!(r.error.is_none() && members(&z).len() == 3);
    let r = take_it(&[format!("{z}\\s")], &to, true, &Quiet);
    assert!(r.error.is_none());
    assert_eq!(members(&z), ["a.txt"]);
    assert_eq!(get(&format!("{to}\\s\\c.txt")).unwrap(), "c");
    wipe(&d);
}

#[test]
fn into_a_zip() {
    let d = dir("zipin", false);
    let (z, y) = (format!("{d}\\z.zip"), format!("{d}\\y.zip"));
    zip_of(&z, &[("s/b.txt", "old"), ("k.txt", "k")]);
    zip_of(&y, &[("q/w.txt", "w")]);
    put(&format!("{d}\\s\\b.txt"), "new");
    put(&format!("{d}\\s\\n.txt"), "n");
    let ui = script(Some(Pick::Replace), Answer::Cancel);
    let r = take_it(&[format!("{d}\\s"), format!("{y}\\q")], &z, false, &ui);
    assert!(r.error.is_none(), "{:?}", r.error);
    assert_eq!(*ui.asked.lock().unwrap(), ["clash 1"]);
    assert_eq!(members(&z), ["k.txt", "q/w.txt", "s/b.txt", "s/n.txt"]);
    let one = archive::copy_of(&format!("{z}\\s\\b.txt"), 99).unwrap().unwrap();
    assert_eq!(get(&one).unwrap(), "new");
    // Both kept, in a folder of the zip.
    let r = take_it(&[format!("{d}\\s\\b.txt")], &format!("{z}\\s"), false, &script(Some(Pick::Both), Answer::Cancel));
    assert!(r.error.is_none() && members(&z).contains(&"s/b (2).txt".into()));
    // Not into itself, and a cancel changes nothing.
    let was = fs::read(&z).unwrap();
    assert!(take_it(std::slice::from_ref(&d), &z, false, &Quiet).error.is_some());
    assert!(take_it(&[format!("{d}\\s")], &z, true, &script(None, Answer::Cancel)).error.is_some());
    assert_eq!(fs::read(&z).unwrap(), was);
    assert_eq!(get(&format!("{d}\\s\\n.txt")).unwrap(), "n");
    wipe(&d);
}

/// Moving into a zip: what was skipped must not be taken from where it was.
#[test]
fn skipped_on_the_way_into_a_zip() {
    let d = dir("zipskip", false);
    let (z, y) = (format!("{d}\\z.zip"), format!("{d}\\y.zip"));
    zip_of(&z, &[("a.txt", "old"), ("w.txt", "old")]);
    zip_of(&y, &[("w.txt", "w")]);
    put(&format!("{d}\\a.txt"), "new");
    put(&format!("{d}\\b.txt"), "b");
    let skip = script(Some(Pick::Skip), Answer::Cancel);
    let r = take_it(&[format!("{d}\\a.txt"), format!("{y}\\w.txt")], &z, true, &skip);
    assert!(r.error.is_none(), "{:?}", r.error);
    assert_eq!(get(&format!("{d}\\a.txt")).as_deref(), Some("new"));
    assert_eq!(members(&y), ["w.txt"]);
    assert_eq!(members(&z), ["a.txt", "w.txt"]);
    // Two of one name from different places both arrive.
    put(&format!("{d}\\e\\b.txt"), "other b");
    let r = take_it(&[format!("{d}\\b.txt"), format!("{d}\\e\\b.txt")], &z, false, &Quiet);
    assert!(r.error.is_none(), "{:?}", r.error);
    assert_eq!(members(&z), ["a.txt", "b (2).txt", "b.txt", "w.txt"]);
    wipe(&d);
}

/// "Replace all" for two files on their way to one name replaces the old one
/// once, and never one of the two with the other.
#[test]
fn incoming_files_do_not_replace_each_other() {
    for act in [Act::Copy, Act::Move] {
        for other in [false, true] {
            let (a, b) = (dir("twin", false), dir("twinto", other));
            put(&format!(r"{a}\1\x.txt"), "one");
            put(&format!(r"{a}\2\x.txt"), "two");
            put(&format!(r"{b}\x.txt"), "old");
            let all = [format!(r"{a}\1\x.txt"), format!(r"{a}\2\x.txt")];
            let items: Vec<&str> = all.iter().map(|s| s.as_str()).collect();
            let r = go(act, &items, &b, &script(Some(Pick::Replace), Answer::Cancel));
            assert!(r.error.is_none(), "{:?}", r.error);
            let mut got: Vec<_> = tree(&b).into_values().flatten().collect();
            got.sort();
            assert_eq!(got, ["one", "two"], "{act:?} {other}");
            wipe(&b);
            // Each file gets its own answer.
            let b = dir("twinto", other);
            put(&format!(r"{a}\1\x.txt"), "one");
            put(&format!(r"{a}\2\x.txt"), "two");
            put(&format!(r"{b}\x.txt"), "old");
            let ui = Script {
                pick: Box::new(|c| Some(if c.src.path.contains(r"\1\") { Pick::Replace } else { Pick::Skip })),
                answer: Answer::Cancel,
                yes: true,
                asked: Default::default(),
            };
            go(act, &items, &b, &ui);
            assert_eq!(tree(&b).into_values().flatten().collect::<Vec<_>>(), ["one"]);
            assert_eq!(get(&all[1]).as_deref(), Some("two"));
            wipe(&a);
            wipe(&b);
        }
    }
}

/// Data kept beside the contents goes along, also that of folders, and is not
/// lost without asking.
#[test]
fn extra_data_goes_along() {
    for other in [false, true] {
        let (a, b) = (dir("ads", false), dir("adsto", other));
        put(&format!(r"{a}\d\f.txt"), "f");
        fs::write(long(&format!(r"{a}\d\f.txt:note")), "on file").unwrap();
        fs::write(long(&format!(r"{a}\d:note")), "on folder").unwrap();
        assert_eq!(streams(&format!(r"{a}\d")), [":note:$DATA"]);
        assert_eq!(streams(&format!(r"{a}\d\f.txt")), [":note:$DATA"]);
        let r = go(Act::Copy, &[&format!(r"{a}\d")], &b, &Quiet);
        assert!(r.error.is_none(), "{:?}", r.error);
        assert_eq!(get(&format!(r"{b}\d:note")).as_deref(), Some("on folder"));
        assert_eq!(get(&format!(r"{b}\d\f.txt:note")).as_deref(), Some("on file"));
        // A drive that cannot keep it: "no" leaves everything where it was.
        for yes in [false, true] {
            let ui = Script { yes, ..script(None, Answer::Cancel) };
            let o = Mutex::new(Outcome::default());
            let to = format!(r"{b}\{yes}");
            let j = Job {
                act: Act::Move,
                ui: &ui,
                live: &Live::default(),
                out: &o,
                picks: HashMap::new(),
                wrote: Default::default(),
                streams: Mutex::new([(b.clone(), false), (to.clone(), false)].into()),
                memory: Default::default(),
                big: Mutex::new(()),
                serial: AtomicU64::new(0),
            };
            j.work(vec![Node {
                src: format!(r"{a}\d"),
                dst: to.clone(),
                names: Names::Ask,
                pick: None,
                top: true,
                record: true,
                cross: true,
            }]);
            assert_eq!((meta(&to).is_ok(), meta(&format!(r"{a}\d\f.txt")).is_ok()), (yes, !yes));
        }
        wipe(&a);
        wipe(&b);
    }
}

/// A rename that needs administrator rights must still never merge folders.
#[test]
fn helper_keeps_the_rules_for_names() {
    let a = dir("helpname", false);
    put(&format!(r"{a}\one\f.txt"), "1");
    put(&format!(r"{a}\two\g.txt"), "2");
    let t = |names, pick| (Act::Move, Task { src: format!(r"{a}\one"), dst: format!(r"{a}\two"), names, pick });
    assert!(run_alone(&helper_args(&[t(Names::Rename, Some(Pick::Skip))])));
    assert_eq!(get(&format!(r"{a}\one\f.txt")).as_deref(), Some("1"));
    assert!(run_alone(&helper_args(&[t(Names::Rename, Some(Pick::Both))])));
    assert_eq!(get(&format!(r"{a}\two (2)\f.txt")).as_deref(), Some("1"));
    assert!(meta(&format!(r"{a}\two\f.txt")).is_err());
    wipe(&a);
}

#[test]
fn a_damaged_zip_loses_nothing() {
    let d = dir("zipbad", false);
    let z = format!("{d}\\z.zip");
    zip_of(&z, &[("a.txt", &"some text ".repeat(500))]);
    let mut b = fs::read(&z).unwrap();
    b[45] ^= 0x55; // inside the packed data
    fs::write(&z, &b).unwrap();
    let to = format!("{d}\\to");
    fs::create_dir(&to).unwrap();
    let ui = script(None, Answer::Skip);
    let r = take_it(&[format!("{z}\\a.txt")], &to, true, &ui);
    assert!(r.error.is_some() && ui.asked.lock().unwrap().len() == 1);
    assert!(tree(&to).is_empty() && fs::read(&z).unwrap() == b);
    wipe(&d);
}

#[test]
fn an_earlier_version_comes_back() {
    let d = dir("restore", false);
    let (now, was) = (format!("{d}\\f.txt"), format!("{d}\\old\\f.txt"));
    put(&now, "now");
    put(&was, "was");
    let r = restore(None, was.clone(), now.clone(), false);
    assert!(r.error.is_none(), "{:?}", r.error);
    assert_eq!((get(&now).unwrap(), get(&was).unwrap()), ("was".into(), "was".into()));
    let u = carry_out(Do::Undo(r.undo), &Quiet, &Live::default());
    assert!(u.error.is_none(), "{:?}", u.error);
    assert_eq!(get(&now).unwrap(), "now");
    wipe(&d);
}

#[test]
fn what_the_administrator_copy_reports() {
    let v = vec![
        Undo::MoveBack { at: r"C:\a b\ü".into(), dir: r"\\h\s".into(), name: "n".into() },
        Undo::Remove { at: r"D:\x".into() },
    ];
    assert_eq!(unpack(&pack(&v)), v);
    let b = pack(&v);
    assert!(unpack(&b[..b.len() - 3]).is_empty(), "half a report counts for nothing");
    for bad in ["r\0relative\n", "m\0C:\\a\0C:\\b\0..\\c\n", "x\0C:\\a\n", "r\0C:\\a\0C:\\b\n"] {
        assert!(unpack(bad.as_bytes()).is_empty(), "{bad:?}");
    }
    // Through a real pipe: heard from the right process only.
    let me = std::process::id();
    let e = Ear::new().unwrap();
    say(&e.name, &v);
    assert_eq!(e.hear(me), v);
    let e = Ear::new().unwrap();
    say(&e.name, &v);
    assert!(e.hear(me + 1).is_empty());
    // Nobody spoke: this must not wait for ever.
    assert!(Ear::new().unwrap().hear(me).is_empty());
}
