//! End to end: real Windows cloud files, a stand-in cloud.
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use swiftdrive::engine::{self, Cmd, Config, Handle};
use swiftdrive::graph::Graph;
use swiftdrive::mock::{Mock, ROOT};
use swiftdrive::{cf, rules, time};

struct Rig {
    root: PathBuf,
    db: PathBuf,
    m: Arc<Mock>,
    h: Option<Handle>,
    readonly: bool,
    only: Option<String>,
}
/// Where tests keep their files, whichever way the slashes of the build folder were typed.
fn work() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("e2e").components().collect()
}
impl Rig {
    fn new(name: &str) -> Rig {
        let base = work().join(name);
        let root = base.join("root");
        let _ = cf::unregister(&root);
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&root).unwrap();
        // SAFETY: every test sets the same value before any other thread reads it.
        if std::env::var_os("SWIFTDRIVE_DATA").is_none() {
            unsafe { std::env::set_var("SWIFTDRIVE_DATA", work()) }
        }
        Rig { root, db: base.join("sync.db"), m: Mock::start(), h: None, readonly: false, only: None }
    }
    fn start(&mut self) {
        let mut c = Config::new(&self.root);
        c.poll = Duration::from_millis(250);
        c.settle = Duration::from_millis(150);
        c.recycle = false;
        c.readonly = self.readonly;
        c.only = self.only.clone();
        let g = Graph::new(&self.m.url(), Box::new(|_| Ok("test".into())));
        self.h = Some(engine::start(c, Arc::new(g), &self.db).unwrap());
    }
    fn stop(&mut self) {
        self.h = None;
    }
    fn h(&self) -> &Handle {
        self.h.as_ref().unwrap()
    }
    /// Wait until nothing has been going on for a while.
    fn quiet(&self) {
        let (t, mut calm) = (Instant::now(), 0);
        while calm < 9 {
            std::thread::sleep(Duration::from_millis(100));
            calm = if self.h().ask(Cmd::Busy) == "0" { calm + 1 } else { 0 };
            assert!(
                t.elapsed() < Duration::from_secs(30),
                "never quiet: {} busy, {:?}",
                self.h().ask(Cmd::Busy),
                self.h().shared.status.lock().unwrap().problems.clone()
            );
        }
    }
    fn local(&self) -> BTreeMap<String, Option<Vec<u8>>> {
        fn go(d: &Path, rel: &str, o: &mut BTreeMap<String, Option<Vec<u8>>>) {
            for e in fs::read_dir(d).unwrap() {
                let e = e.unwrap();
                let n = e.file_name().into_string().unwrap();
                if rules::ignored(&n) {
                    continue;
                }
                let r = if rel.is_empty() { n } else { format!("{rel}\\{n}") };
                let at = r.clone();
                if e.file_type().unwrap().is_dir() {
                    go(&e.path(), &r, o);
                    o.insert(r, None);
                } else {
                    o.insert(r, Some(fs::read(e.path()).unwrap_or_else(|x| panic!("{at}: {x}"))));
                }
            }
        }
        let mut o = BTreeMap::new();
        go(&self.root, "", &mut o);
        o
    }
    /// Both sides hold the same things, and everything is marked in sync.
    fn same(&self) {
        self.quiet();
        let cloud: BTreeMap<_, _> =
            self.m.s.lock().unwrap().tree().into_iter().map(|(k, v)| (k, v.map(|d| d.to_vec()))).collect();
        let local = self.local();
        let only = |a: &BTreeMap<String, Option<Vec<u8>>>, b: &BTreeMap<String, Option<Vec<u8>>>| {
            a.keys().filter(|k| !b.contains_key(*k)).cloned().collect::<Vec<_>>()
        };
        let (c, l) = (only(&cloud, &local), only(&local, &cloud));
        assert!(c.is_empty() && l.is_empty(), "only in the cloud: {c:?}\nonly on the PC: {l:?}");
        for (k, v) in &cloud {
            assert!(local[k] == *v, "content of {k} differs");
        }
        let d = engine::scan(&self.root, &self.db, &[String::new()]).unwrap();
        assert!(d.is_empty(), "not in sync: {d:?}");
    }
    fn put(&self, path: &str, data: &[u8]) {
        let p = self.root.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }
    fn cloud(&self, path: &str) -> String {
        self.m.s.lock().unwrap().find(path).unwrap_or_else(|| panic!("{path} is not in the cloud"))
    }
    fn add(&self, parent: &str, name: &str, data: Option<&[u8]>) -> String {
        self.m.s.lock().unwrap().add(parent, name, data.map(<[u8]>::to_vec), time::now() - 864_000_000_000)
    }
    fn attrs(&self, p: &str) -> u32 {
        cf::stat(&self.root.join(p)).unwrap().attrs
    }
}
impl Drop for Rig {
    fn drop(&mut self) {
        self.h = None;
        let _ = cf::unregister(&self.root);
    }
}
fn noise(n: usize, seed: u32) -> Vec<u8> {
    let mut x = seed | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

#[test]
fn first_sync_and_download() {
    let mut r = Rig::new("first");
    r.m.page.store(7, Relaxed);
    let d = r.add(ROOT, "Docs", None);
    let e = r.add(&d, "Übung 日本", None);
    for i in 0..40 {
        r.add(&e, &format!("f{i}.txt"), Some(format!("file {i}").as_bytes()));
    }
    let big = noise(30_000_001, 5);
    let b = r.add(&d, "big.bin", Some(&big));
    r.add(&d, "empty.txt", Some(b""));
    // A folder listed after its content.
    r.m.s.lock().unwrap().rename(&d, ROOT, "Documents");
    r.start();
    r.quiet();
    let st = cf::stat(&r.root.join("Documents\\big.bin")).unwrap();
    assert_eq!(st.size, big.len() as i64);
    assert!(st.attrs & cf::RECALL != 0 && st.in_sync());
    assert!(time::same(st.mtime, r.m.s.lock().unwrap().nodes[&b].mtime));
    // Reading a bit from the middle works before the rest is here.
    use std::os::windows::fs::FileExt;
    let mut buf = [0; 100];
    fs::File::open(r.root.join("Documents\\big.bin")).unwrap().seek_read(&mut buf, 20_000_000).unwrap();
    assert_eq!(buf[..], big[20_000_000..20_000_100]);
    r.same();
}

#[test]
fn damaged_downloads_are_fetched_again() {
    let mut r = Rig::new("damaged");
    r.add(ROOT, "small.bin", Some(&noise(300_000, 1)));
    r.add(ROOT, "large.bin", Some(&noise(20_000_000, 2)));
    r.start();
    r.quiet();
    r.m.corrupt.store(1, Relaxed);
    let _ = fs::read(r.root.join("small.bin"));
    r.m.corrupt.store(1, Relaxed);
    let _ = cf::hydrate(&r.root.join("large.bin"));
    assert_eq!(r.m.corrupt.load(Relaxed), 0);
    // A reader is refused until the damaged part is gone, then gets the real thing.
    let t = Instant::now();
    while fs::read(r.root.join("large.bin")).is_err() {
        assert!(t.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(200));
    }
    r.same();
}

#[test]
fn renaming_online_files_downloads_nothing() {
    let mut r = Rig::new("rename");
    let d = r.add(ROOT, "d", None);
    r.add(&d, "a.bin", Some(&noise(500_000, 4)));
    r.start();
    r.quiet();
    fs::rename(r.root.join("d\\a.bin"), r.root.join("d\\b.bin")).unwrap();
    r.quiet();
    fs::rename(r.root.join("d"), r.root.join("e")).unwrap();
    r.quiet();
    r.m.s.lock().unwrap().rename(&d, ROOT, "f");
    r.quiet();
    assert!(r.attrs("f\\b.bin") & cf::RECALL != 0);
    assert_eq!(r.h().shared.graph.down.load(Relaxed), 0, "a rename must not download");
    assert!(engine::scan(&r.root, &r.db, &[String::new()]).unwrap().is_empty());
    r.same();
}

#[test]
fn local_changes_go_up() {
    let mut r = Rig::new("local");
    r.start();
    r.quiet();
    r.put("a.txt", b"one");
    r.put("x\\y\\z\\deep.txt", b"deep");
    r.put("empty", b"");
    r.put("~$lock.docx", b"ignored");
    let t = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    r.put("dated.txt", b"old");
    fs::File::options().write(true).open(r.root.join("dated.txt")).unwrap().set_modified(t).unwrap();
    r.same();
    let id = r.cloud("dated.txt");
    assert_eq!(time::to_iso(r.m.s.lock().unwrap().nodes[&id].mtime), "2017-07-14T02:40:00.000Z");
    let id = r.cloud("a.txt");
    r.put("a.txt", b"two");
    fs::rename(r.root.join("x\\y"), r.root.join("moved")).unwrap();
    fs::rename(r.root.join("empty"), r.root.join("Empty")).unwrap();
    r.same();
    assert_eq!(r.cloud("a.txt"), id, "an edit must be a new version, not a new file");
    // How Office and many editors save: new file, swap, delete the old one.
    r.put("save.tmp", b"three");
    fs::rename(r.root.join("a.txt"), r.root.join("old.tmp")).unwrap();
    fs::rename(r.root.join("save.tmp"), r.root.join("a.txt")).unwrap();
    fs::remove_file(r.root.join("old.tmp")).unwrap();
    r.same();
    assert_eq!(r.cloud("a.txt"), id, "a safe save must keep the item");
    // Rename over an existing file, and a file replaced by a folder of the same name.
    r.put("b.txt", b"bee");
    r.quiet();
    fs::rename(r.root.join("b.txt"), r.root.join("a.txt")).unwrap();
    fs::remove_file(r.root.join("Empty")).unwrap();
    r.put("Empty\\inside.txt", b"in");
    fs::remove_dir_all(r.root.join("moved")).unwrap();
    r.same();
    assert_eq!(r.local()["a.txt"].as_deref(), Some(&b"bee"[..]));
}

#[test]
fn cloud_changes_come_down() {
    let mut r = Rig::new("remote");
    let d = r.add(ROOT, "d", None);
    let a = r.add(&d, "a.txt", Some(b"aaa"));
    let b = r.add(&d, "b.txt", Some(b"bbb"));
    let c = r.add(&d, "c.txt", Some(b"ccc"));
    r.start();
    r.same(); // also downloads everything
    {
        let mut s = r.m.s.lock().unwrap();
        s.write(&c, b"newer".to_vec());
        // Two names swapped.
        s.rename(&a, &d, "t");
        s.rename(&b, &d, "a.txt");
        s.rename(&a, &d, "b.txt");
        s.rename(&d, ROOT, "D2");
        let e = s.add(ROOT, "e", None, time::now());
        s.add(&e, "new.txt", Some(b"new".to_vec()), time::now());
    }
    r.same();
    assert!(r.attrs("D2\\c.txt") & cf::RECALL == 0, "a file kept here stays here after an update");
    r.m.s.lock().unwrap().delete(&d);
    r.same();
    assert!(!r.root.join("D2").exists());
}

#[test]
fn conflicts_keep_both() {
    let mut r = Rig::new("conflict");
    let a = r.add(ROOT, "a.txt", Some(b"base"));
    r.start();
    r.same();
    r.stop();
    r.put("a.txt", b"mine");
    r.m.s.lock().unwrap().write(&a, b"theirs".to_vec());
    r.put("n.txt", b"n mine");
    r.add(ROOT, "n.txt", Some(b"n theirs"));
    r.put("same.txt", b"identical");
    r.add(ROOT, "same.txt", Some(b"identical"));
    r.put("dir\\p.txt", b"p");
    let d = r.add(ROOT, "dir", None);
    r.add(&d, "q.txt", Some(b"q"));
    r.start();
    r.same();
    let l = r.local();
    let dev = rules::device();
    let get = |k: &str| {
        String::from_utf8(l.get(k).unwrap_or_else(|| panic!("{k} missing: {:?}", l.keys())).clone().unwrap()).unwrap()
    };
    assert_eq!(get("a.txt"), "theirs");
    assert_eq!(get(&format!("a-{dev}.txt")), "mine");
    assert_eq!(get("n.txt"), "n theirs");
    assert_eq!(get(&format!("n-{dev}.txt")), "n mine");
    assert_eq!(l.len(), 8, "{:?}", l.keys());
}

#[test]
fn changes_while_stopped() {
    let mut r = Rig::new("offline");
    r.start();
    r.put("k\\one.txt", b"1");
    r.put("k\\two.txt", b"2");
    r.put("gone.txt", b"g");
    r.same();
    let id = r.cloud("k/one.txt");
    r.stop();
    fs::create_dir(r.root.join("m")).unwrap();
    fs::rename(r.root.join("k\\one.txt"), r.root.join("m\\uno.txt")).unwrap();
    fs::remove_file(r.root.join("gone.txt")).unwrap();
    r.put("k\\two.txt", b"22");
    r.add(ROOT, "remote.txt", Some(b"r"));
    r.start();
    r.same();
    assert_eq!(r.cloud("m/uno.txt"), id, "a move made while stopped is still a move");
    assert_eq!(r.local().len(), 5);
}

#[test]
fn many_deletes_need_a_yes() {
    let mut r = Rig::new("mass");
    r.start();
    for i in 0..250 {
        r.put(&format!("many\\{i}.txt"), format!("{i}").as_bytes());
    }
    r.same();
    fs::remove_dir_all(r.root.join("many")).unwrap();
    r.quiet();
    assert_eq!(r.m.s.lock().unwrap().tree().len(), 251, "nothing may be deleted before the go-ahead");
    assert_eq!(r.h().shared.status.lock().unwrap().held, 1);
    r.h().ask(Cmd::RestoreDeletes);
    r.same();
    assert_eq!(r.local().len(), 251);
    fs::remove_dir_all(r.root.join("many")).unwrap();
    r.quiet();
    r.h().ask(Cmd::ConfirmDeletes);
    r.same();
    assert_eq!(r.local().len(), 0);
}

/// The content of a folder goes one level up and the empty folder is deleted.
fn emptied(name: &str, n: usize) -> Rig {
    let mut r = Rig::new(name);
    let a = r.add(ROOT, "a", None);
    let b = r.add(&a, "a", None);
    for i in 0..n {
        r.add(&b, &format!("{i}.txt"), Some(format!("{i}").as_bytes()));
    }
    let d = r.add(&b, "deep", None);
    r.add(&d, "x.txt", Some(b"x"));
    r.start();
    r.quiet();
    r
}
fn move_up(r: &Rig) {
    let a = r.root.join("a");
    for e in fs::read_dir(a.join("a")).unwrap() {
        let e = e.unwrap();
        fs::rename(e.path(), a.join(e.file_name())).unwrap();
    }
    fs::remove_dir(a.join("a")).unwrap();
}

#[test]
fn moved_items_do_not_count_as_deleted() {
    let r = emptied("emptied", 250);
    let id = r.cloud("a/a/7.txt");
    r.h().shared.pause(true);
    move_up(&r);
    let (t, mut held) = (Instant::now(), 0);
    while t.elapsed() < Duration::from_secs(3) {
        held = held.max(r.h().shared.status.lock().unwrap().held);
        std::thread::sleep(Duration::from_millis(20));
    }
    r.h().shared.pause(false);
    r.same();
    assert_eq!(held, 0, "asked about items that were only moved");
    assert_eq!(r.cloud("a/7.txt"), id);
    assert_eq!(r.local().len(), 253);
}

#[test]
fn an_emptied_folder_is_deleted_after_the_moves() {
    for i in 0..6 {
        let r = emptied(&format!("emptied-{i}"), 4);
        let id = r.cloud("a/a/3.txt");
        r.h().shared.pause(true);
        move_up(&r);
        std::thread::sleep(Duration::from_millis(1200));
        r.m.latency.store(60, Relaxed);
        r.h().shared.pause(false);
        r.same();
        assert_eq!(r.local().len(), 7, "round {i}");
        assert_eq!(r.cloud("a/3.txt"), id, "round {i}: the file was sent again");
    }
}

#[test]
fn an_emptied_folder_is_replaced_after_the_moves() {
    for i in 0..4 {
        let mut r = emptied(&format!("replaced-{i}"), 4);
        let new = r.add(ROOT, "new", None);
        r.add(&new, "n.txt", Some(b"n"));
        r.stop();
        r.start();
        r.quiet();
        let id = r.cloud("a/a/3.txt");
        r.h().shared.pause(true);
        move_up(&r);
        let at = r.root.join("a\\a");
        if i % 2 == 0 {
            fs::rename(r.root.join("new"), at).unwrap()
        } else {
            fs::write(at, b"a file now").unwrap()
        }
        std::thread::sleep(Duration::from_millis(1200));
        r.m.latency.store(60, Relaxed);
        r.h().shared.pause(false);
        r.same();
        assert_eq!(r.local().len(), if i % 2 == 0 { 9 } else { 10 }, "round {i}");
        assert_eq!(r.cloud("a/3.txt"), id, "round {i}: the file was sent again");
    }
}

/// Windows won't renew the registration of a folder that was changed in a file transaction, and deletes it instead.
#[test]
fn a_transaction_in_the_folder_does_not_stop_a_restart() {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::*;
    let mut r = Rig::new("transaction");
    r.add(ROOT, "online.bin", Some(&noise(200_000, 3)));
    r.start();
    r.quiet();
    r.stop();
    let name: Vec<u16> = r.root.join("made.txt").to_string_lossy().encode_utf16().chain([0]).collect();
    unsafe {
        let t = CreateTransaction(std::ptr::null_mut(), std::ptr::null_mut(), 0, 0, 0, 0, None).unwrap();
        let f = CreateFileTransactedW(
            windows_core::PCWSTR(name.as_ptr()),
            0x4000_0000,
            FILE_SHARE_READ,
            None,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            None,
            t,
            None,
            None,
        )
        .unwrap();
        CloseHandle(f).unwrap();
        CommitTransaction(t).unwrap();
        CloseHandle(t).unwrap();
    }
    r.start();
    r.quiet();
    r.same();
    assert_eq!(fs::read(r.root.join("online.bin")).unwrap(), noise(200_000, 3));
    assert!(r.root.join("made.txt").exists());
}

/// Windows once refused to register the folder, and left it marked as ours but without a record of whose it is.
#[test]
fn a_lost_registration_is_mended() {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::IO::DeviceIoControl;
    let mut r = Rig::new("lost");
    r.add(ROOT, "online.bin", Some(&noise(200_000, 3)));
    r.start();
    r.put("mine.txt", b"mine");
    r.quiet();
    r.h().shared.pause(true);
    // Giving up the registration would take the online-only file along.
    let aside = r.root.parent().unwrap().join("aside.bin");
    fs::rename(r.root.join("online.bin"), &aside).unwrap();
    r.stop();
    let open =
        |p: &Path| fs::OpenOptions::new().access_mode(0x180).share_mode(7).custom_flags(0x0220_0000).open(p).unwrap();
    let tag = |p: &Path| {
        let (f, mut b, mut n) = (open(p), vec![0u8; 16384], 0);
        // FSCTL_GET_REPARSE_POINT
        unsafe {
            DeviceIoControl(
                HANDLE(f.as_raw_handle()),
                0x900A8,
                None,
                0,
                Some(b.as_mut_ptr() as _),
                16384,
                Some(&mut n),
                None,
            )
        }
        .unwrap();
        b.truncate(n as usize);
        b
    };
    let old = tag(&r.root);
    cf::unregister(&r.root).unwrap();
    // FSCTL_SET_REPARSE_POINT
    unsafe {
        DeviceIoControl(
            HANDLE(open(&r.root).as_raw_handle()),
            0x900A4,
            Some(old.as_ptr() as _),
            old.len() as u32,
            None,
            0,
            None,
            None,
        )
    }
    .unwrap();
    assert_eq!(cf::provider(&r.root).as_deref(), Some(""));
    fs::rename(&aside, r.root.join("online.bin")).unwrap();
    assert!(r.attrs("online.bin") & cf::RECALL != 0);
    let id = r.cloud("online.bin");
    r.start();
    r.quiet();
    assert_eq!(cf::provider(&r.root).as_deref(), Some("SwiftDrive"));
    assert!(r.attrs("online.bin") & cf::RECALL != 0, "still online-only");
    r.same();
    assert_eq!(r.cloud("online.bin"), id);
    assert_eq!(r.local()["online.bin"].as_ref().unwrap().len(), 200_000);
}

#[test]
fn keep_and_free_up() {
    let mut r = Rig::new("pin");
    let d = r.add(ROOT, "d", None);
    r.add(&d, "a.bin", Some(&noise(100_000, 3)));
    r.start();
    r.quiet();
    assert!(r.attrs("d\\a.bin") & cf::RECALL != 0);
    cf::set_pin(&r.root.join("d"), true, true).unwrap();
    r.quiet();
    assert!(r.attrs("d\\a.bin") & cf::RECALL == 0, "always keep must download");
    cf::set_pin(&r.root.join("d"), false, true).unwrap();
    r.quiet();
    assert!(r.attrs("d\\a.bin") & cf::RECALL != 0, "free up must drop the content");
    r.same();
}

#[test]
fn bad_network() {
    let mut r = Rig::new("network");
    r.m.fail_every.store(7, Relaxed);
    r.m.drop_every.store(4, Relaxed);
    let big = noise(40_000_000, 9);
    r.add(ROOT, "down.bin", Some(&big));
    r.start();
    r.put("up.bin", &noise(35_000_000, 11));
    for i in 0..60 {
        r.put(&format!("s{}\\{i}.txt", i % 5), format!("small {i}").as_bytes());
    }
    r.same();
}

#[test]
fn change_list_expired() {
    let mut r = Rig::new("expired");
    let a = r.add(ROOT, "a.txt", Some(b"a"));
    r.add(ROOT, "b.txt", Some(b"b"));
    r.start();
    r.same();
    r.stop();
    {
        let mut s = r.m.s.lock().unwrap();
        s.delete(&a);
        s.add(ROOT, "c.txt", Some(b"c".to_vec()), time::now());
        s.forget_before = 1 << 40;
    }
    r.start();
    std::thread::sleep(Duration::from_millis(500));
    r.m.s.lock().unwrap().forget_before = 0;
    r.same();
    assert_eq!(r.local().keys().collect::<Vec<_>>(), ["b.txt", "c.txt"]);
}

#[test]
fn unsent_work_survives_a_cloud_delete() {
    let mut r = Rig::new("dirty");
    let d = r.add(ROOT, "d", None);
    let e = r.add(&d, "e", None);
    r.add(&e, "work.txt", Some(b"v1"));
    r.add(&d, "other.txt", Some(b"o"));
    r.start();
    r.same();
    r.stop();
    r.put("d\\e\\work.txt", b"v2, not sent yet");
    r.m.s.lock().unwrap().delete(&d);
    r.start();
    r.same();
    assert_eq!(r.local()["d\\e\\work.txt"].as_deref(), Some(&b"v2, not sent yet"[..]));
    assert!(!r.local().contains_key("d\\other.txt"));
}

#[test]
fn read_only_mode_never_writes() {
    let mut r = Rig::new("readonly");
    r.readonly = true;
    r.add(ROOT, "a.txt", Some(b"a"));
    r.start();
    r.quiet();
    r.put("mine.txt", b"m");
    fs::remove_file(r.root.join("a.txt")).unwrap();
    r.quiet();
    assert_eq!(r.m.s.lock().unwrap().tree().keys().collect::<Vec<_>>(), ["a.txt"]);
}

/// Random changes on both sides at once. In the end both must agree, and no
/// content that was the last word on its file may be lost.
fn storm(name: &str, seed: u32) {
    let mut r = Rig::new(name);
    r.start();
    r.quiet();
    let mut x = seed;
    let mut rnd = move |n: usize| {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as usize % n
    };
    for round in 0..6 {
        for k in 0..25 {
            let (dirs, files): (Vec<_>, Vec<_>) = {
                let mut v = vec![];
                let mut st = vec![r.root.clone()];
                while let Some(d) = st.pop() {
                    v.push((true, d.clone()));
                    for e in fs::read_dir(&d).into_iter().flatten().flatten() {
                        if e.path().is_dir() { st.push(e.path()) } else { v.push((false, e.path())) }
                    }
                }
                v.into_iter().partition(|x| x.0)
            };
            let dir = dirs[rnd(dirs.len())].1.clone();
            let file = (!files.is_empty()).then(|| files[rnd(files.len())].1.clone());
            let tag = format!("{round}-{k}");
            match rnd(9) {
                0..=2 => drop(fs::write(dir.join(format!("f{}.txt", rnd(12))), &tag)),
                3 => drop(fs::create_dir(dir.join(format!("d{}", rnd(6))))),
                4 => drop(file.map(|f| fs::write(f, &tag))),
                5 => drop(file.map(|f| fs::rename(&f, dir.join(format!("m{}.txt", rnd(12)))))),
                6 if dirs.len() > 1 => {
                    let d = &dirs[1 + rnd(dirs.len() - 1)].1;
                    if !dir.starts_with(d) {
                        let to = dir.join(format!("r{}", rnd(6)));
                        // A folder renamed to the name it has loses its mark, and Windows tells nobody.
                        if to != *d {
                            let _ = fs::rename(d, to);
                        }
                    }
                }
                7 => drop(file.map(fs::remove_file)),
                _ => {}
            }
            let mut s = r.m.s.lock().unwrap();
            let live: Vec<(String, bool)> =
                s.nodes.iter().filter(|(_, n)| !n.gone).map(|(k, n)| (k.clone(), n.dir)).collect();
            let ds: Vec<&String> = live.iter().filter(|n| n.1).map(|n| &n.0).collect();
            let fs_: Vec<&String> = live.iter().filter(|n| !n.1).map(|n| &n.0).collect();
            let d = ds[rnd(ds.len())].clone();
            let nm = format!("{}{}.txt", ["f", "m", "c"][rnd(3)], rnd(12));
            match rnd(8) {
                0 | 1 if s.child(&d, &nm).is_none() => {
                    drop(s.add(&d, &nm, Some(format!("cloud {tag}").into_bytes()), time::now()))
                }
                2 if !fs_.is_empty() => s.write(fs_[rnd(fs_.len())], format!("cloud edit {tag}").into_bytes()),
                3 if !fs_.is_empty() && s.child(&d, &nm).is_none() => s.rename(fs_[rnd(fs_.len())], &d, &nm),
                4 if !fs_.is_empty() => s.delete(fs_[rnd(fs_.len())]),
                5 if s.child(&d, &format!("d{}", rnd(6))).is_none() => {
                    let n = format!("e{}", rnd(6));
                    if s.child(&d, &n).is_none() {
                        s.add(&d, &n, None, time::now());
                    }
                }
                _ => {}
            }
            drop(s);
            std::thread::sleep(Duration::from_millis(rnd(40) as u64));
        }
        r.same();
    }
}
/// `STORM=<seed>` runs any other sequence.
#[test]
fn storm_n() {
    if let Some(n) = std::env::var("STORM").ok().and_then(|s| s.parse::<u32>().ok()) {
        storm(&format!("stormn{n}"), n.wrapping_mul(2_654_435_761))
    }
}
#[test]
fn storm_1() {
    storm("storm1", 12345)
}
#[test]
fn storm_2() {
    storm("storm2", 777)
}
#[test]
fn storm_3() {
    storm("storm3", 987_654_321)
}

#[test]
fn slow_line_hands_over_pieces() {
    let mut r = Rig::new("slow");
    let d = noise(3_000_001, 9);
    r.add(ROOT, "film.bin", Some(&d));
    r.m.speed.store(600_000, Relaxed);
    r.start();
    r.quiet();
    use std::io::Read;
    let mut f = fs::File::open(r.root.join("film.bin")).unwrap();
    let (mut b, t) = (vec![0; 4096], Instant::now());
    f.read_exact(&mut b).unwrap();
    assert!(b == d[..4096] && t.elapsed() < Duration::from_secs(4), "the start took {:?}", t.elapsed());
    let mut rest = vec![];
    f.read_to_end(&mut rest).unwrap();
    assert!(rest == d[4096..]);
    r.same();
}

#[test]
fn large_upload_goes_on_after_a_restart() {
    let mut r = Rig::new("resume");
    r.start();
    r.quiet();
    r.m.latency.store(400, Relaxed);
    let n = 45 << 20;
    r.put("large.bin", &noise(n, 77));
    let t = Instant::now();
    while r.h().shared.graph.up.load(Relaxed) < 20 << 20 {
        assert!(t.elapsed() < Duration::from_secs(20), "the upload never began");
        std::thread::sleep(Duration::from_millis(10));
    }
    r.stop();
    r.m.latency.store(0, Relaxed);
    r.start();
    r.same();
    let again = r.h().shared.graph.up.load(Relaxed) as usize;
    assert!(again <= n - (10 << 20), "sent {again} of {n} bytes after the restart");
}

/// Begin a large upload, do something to the file, and see how much is sent all the same.
fn during_upload(name: &str, act: impl FnOnce(&Rig, &Path)) -> (Rig, usize, usize) {
    let mut r = Rig::new(name);
    r.start();
    r.quiet();
    // The file is looked at once a second: slow enough that few pieces go out in between.
    r.m.latency.store(800, Relaxed);
    let n = 95 << 20;
    r.put("in\\large.bin", &noise(n, 78));
    let t = Instant::now();
    while r.h().shared.graph.up.load(Relaxed) < 20 << 20 {
        assert!(t.elapsed() < Duration::from_secs(20), "the upload never began");
        std::thread::sleep(Duration::from_millis(10));
    }
    act(&r, &r.root.join("in\\large.bin"));
    std::thread::sleep(Duration::from_millis(500));
    r.quiet();
    r.m.latency.store(0, Relaxed);
    let sent = r.h().shared.graph.up.load(Relaxed) as usize;
    (r, sent, n)
}
#[test]
fn deleted_while_it_is_sent() {
    let (r, sent, n) = during_upload("sent_deleted", |_, p| fs::remove_file(p).unwrap());
    assert!(sent < n / 2, "{sent} of {n} bytes were sent for a file that was gone");
    assert!(r.m.s.lock().unwrap().sessions.is_empty(), "the service still keeps the part that was sent");
    assert!(r.h().shared.status.lock().unwrap().problems.is_empty());
    r.same();
}
#[test]
fn moved_away_while_it_is_sent() {
    // The Recycle Bin does the same: the file lives on elsewhere on the drive.
    let (r, sent, n) = during_upload("sent_away", |r, p| fs::rename(p, r.root.with_file_name("outside.bin")).unwrap());
    assert!(sent < n / 2, "{sent} of {n} bytes were sent for a file that was gone");
    assert!(r.m.s.lock().unwrap().sessions.is_empty(), "the service still keeps the part that was sent");
    r.same();
}
#[test]
fn renamed_while_it_is_sent() {
    let (r, ..) = during_upload("sent_renamed", |_, p| fs::rename(p, p.with_file_name("other.bin")).unwrap());
    r.cloud("in/other.bin");
    r.same();
}
#[test]
fn grows_while_it_is_sent() {
    use std::io::Write;
    let (r, sent, n) = during_upload("sent_grown", |_, p| {
        fs::OpenOptions::new().append(true).open(p).unwrap().write_all(b"more").unwrap()
    });
    assert!(sent < n + n / 2, "sent {sent} bytes for {n}: the old upload should have ended at once");
    r.same();
}

#[test]
fn listing_goes_on_after_a_restart() {
    let mut r = Rig::new("listing");
    // Its folder is never listed, like a page inside a notebook.
    let stray = r.add("M!notebook", "page.one", Some(b"x"));
    // Its folder is listed last.
    let late = r.add(ROOT, "late", None);
    r.add(&late, "early.txt", Some(b"early"));
    for i in 0..400 {
        r.add(ROOT, &format!("f{i}.txt"), Some(format!("{i}").as_bytes()));
    }
    r.m.s.lock().unwrap().rename(&late, ROOT, "Late");
    r.m.page.store(10, Relaxed);
    r.m.latency.store(40, Relaxed);
    r.start();
    let t = Instant::now();
    while r.h().shared.status.lock().unwrap().items < 200 {
        assert!(t.elapsed() < Duration::from_secs(20), "the listing never got going");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!r.h().shared.status.lock().unwrap().ready);
    r.stop();
    let before = r.m.requests.load(Relaxed);
    r.start();
    while !r.h().shared.status.lock().unwrap().ready {
        assert!(t.elapsed() < Duration::from_secs(20), "the listing never ended");
        std::thread::sleep(Duration::from_millis(5));
    }
    // 41 pages in all, and at least 19 were done.
    let again = r.m.requests.load(Relaxed) - before;
    assert!(again <= 27, "{again} requests after the restart");
    r.m.latency.store(0, Relaxed);
    r.m.s.lock().unwrap().nodes.remove(&stray);
    r.add(ROOT, "last.txt", Some(b"last"));
    r.same();
    assert_eq!(fs::read(r.root.join("Late").join("early.txt")).unwrap(), b"early");
}

/// Files as `path -> content` below a folder; names only for what cannot be read.
fn contents(d: &Path) -> BTreeMap<String, Vec<u8>> {
    fn go(d: &Path, rel: &str, o: &mut BTreeMap<String, Vec<u8>>) {
        for e in fs::read_dir(d).unwrap().map(Result::unwrap) {
            let r = format!("{rel}{}", e.file_name().to_string_lossy());
            if e.file_type().unwrap().is_dir() {
                go(&e.path(), &format!("{r}\\"), o)
            } else {
                o.insert(r, fs::read(e.path()).unwrap());
            }
        }
    }
    let mut o = BTreeMap::new();
    go(d, "", &mut o);
    o
}
/// The rig reads the cloud's list with a folder of its own, then moves to `<name>\old`.
fn hand_over(r: &mut Rig) -> swiftdrive::takeover::Report {
    r.stop();
    let folder = r.root.with_file_name("old");
    let db = swiftdrive::db::Db::open(&r.db).unwrap();
    let rep = swiftdrive::takeover::check(&folder, &db).unwrap();
    drop(db);
    let new = r.db.with_file_name("taken.db");
    swiftdrive::takeover::seed(&r.db, &new, &folder).unwrap();
    cf::unregister(&r.root).unwrap();
    (r.root, r.db) = (folder, new);
    rep
}

#[test]
fn takeover_keeps_everything() {
    let mut r = Rig::new("takeover");
    let sub = r.add(ROOT, "Sub", None);
    for (p, n, d) in [
        (ROOT, "same.txt", "same"),
        (ROOT, "size.txt", "cloud, longer"),
        (ROOT, "content.txt", "cloud"),
        (ROOT, "away.txt", "only online"),
        (&*sub, "deep.txt", "deep"),
    ] {
        r.add(p, n, Some(d.as_bytes()));
    }
    r.start();
    r.quiet();
    let old = r.root.with_file_name("old");
    fs::create_dir_all(old.join("sub")).unwrap();
    fs::create_dir_all(old.join("Mine").join("Deeper")).unwrap();
    for (p, d) in [
        ("same.txt", "same"),
        ("size.txt", "here"),
        ("content.txt", "local"),
        (r"sub\deep.txt", "deep"),
        (r"sub\mine.txt", "mine"),
        (r"Mine\Deeper\a.txt", "a"),
        (r"Mine\empty", ""),
        ("skip.tmp", "tmp"),
    ] {
        fs::write(old.join(p), d).unwrap();
    }
    let before = contents(&old);
    let cloud = r.m.s.lock().unwrap().tree();
    let rep = hand_over(&mut r);
    assert_eq!(
        (rep.files, rep.alike, rep.differ.len(), rep.only, rep.absent, rep.ignored, rep.linked),
        (8, 3, 1, 3, 1, 1, 0),
        "{rep:?}"
    );
    assert!(rep.blockers().is_empty());
    // Read-only first: the cloud stays as it is, and what was here still is.
    r.readonly = true;
    r.start();
    r.quiet();
    assert_eq!(r.m.s.lock().unwrap().tree(), cloud);
    let now: Vec<_> = contents(&old).into_values().collect();
    for (p, d) in &before {
        assert!(now.contains(d), "{p} is gone")
    }
    r.stop();
    r.readonly = false;
    r.start();
    r.same();
    // The folder is `sub` here and `Sub` in the cloud; the spelling on the PC wins.
    let t: BTreeMap<_, _> = r.m.s.lock().unwrap().tree().into_iter().map(|(k, v)| (k.to_lowercase(), v)).collect();
    let dev = rules::device();
    for (p, d) in [
        ("same.txt".into(), "same"),
        ("size.txt".into(), "cloud, longer"),
        (format!("size-{dev}.txt"), "here"),
        ("content.txt".into(), "cloud"),
        (format!("content-{dev}.txt"), "local"),
        ("away.txt".into(), "only online"),
        (r"Sub\deep.txt".into(), "deep"),
        (r"Sub\mine.txt".into(), "mine"),
        (r"Mine\Deeper\a.txt".into(), "a"),
        (r"Mine\empty".into(), ""),
    ] {
        assert_eq!(t.get(&p.to_lowercase()).and_then(|x| x.as_ref()).map(|x| x.as_slice()), Some(d.as_bytes()), "{p}");
    }
    assert_eq!(fs::read(old.join("skip.tmp")).unwrap(), b"tmp");
}

#[test]
fn takeover_refuses_a_folder_in_use() {
    let mut r = Rig::new("takeover_used");
    r.add(ROOT, "a.txt", Some(b"a"));
    r.start();
    r.quiet();
    // The rig's own folder stands for one another program still holds.
    let db = swiftdrive::db::Db::open(&r.db).unwrap();
    let rep = swiftdrive::takeover::check(&r.root, &db).unwrap();
    assert_eq!((rep.linked, rep.online, rep.blockers().len()), (1, 1, 1));
    db.c.execute("DELETE FROM items WHERE name='a.txt'", []).unwrap();
    let rep = swiftdrive::takeover::check(&r.root, &db).unwrap();
    assert_eq!((rep.lost, rep.linked), (vec!["a.txt".to_string()], 1));
}

/// Random folders, a bad connection, and stops in the middle: no content may ever be lost.
#[test]
fn takeover_storm() {
    let seed = std::env::var("TAKEOVER_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1u64);
    let mut x = seed.wrapping_mul(0x9E3779B97F4A7C15) | 1;
    let mut rnd = move |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let mut r = Rig::new(&format!("takeover_storm{seed}"));
    let old = r.root.with_file_name("old");
    fs::create_dir_all(&old).unwrap();
    let mut dirs = vec![(ROOT.to_string(), String::new())];
    for i in 0..250 {
        let (id, rel) = dirs[rnd(dirs.len() as u64) as usize].clone();
        let (cloud, here) = (rnd(4) > 0, rnd(4) > 0);
        if rnd(6) == 0 {
            let p = format!("{rel}dir{i}\\");
            if here {
                fs::create_dir_all(old.join(&p)).unwrap()
            }
            // Folders only here have no cloud ID: what is put below them is only here too.
            let id = if cloud && !id.is_empty() { r.add(&id, &format!("dir{i}"), None) } else { String::new() };
            dirs.push((id, p));
            continue;
        }
        let data = noise(rnd(3000) as usize, i);
        if cloud && !id.is_empty() {
            r.add(&id, &format!("f{i}.dat"), Some(&data));
        }
        if here {
            let d = match rnd(5) {
                0 => noise(data.len(), i + 1000),
                1 => noise(data.len() + 1, i + 2000),
                _ => data,
            };
            fs::create_dir_all(old.join(&rel)).unwrap();
            fs::write(old.join(format!("{rel}f{i}.dat")), d).unwrap();
        }
    }
    r.start();
    r.quiet();
    let before = contents(&old);
    let cloud: Vec<Vec<u8>> = r.m.s.lock().unwrap().tree().into_values().flatten().map(|d| d.to_vec()).collect();
    hand_over(&mut r);
    let hard = std::env::var_os("TAKEOVER_HARD").is_some();
    r.m.fail_every.store(if hard { 3 } else { 7 }, Relaxed);
    r.m.latency.store(if hard { 8 } else { 3 }, Relaxed);
    for _ in 0..if hard { 8 } else { 4 } {
        r.start();
        std::thread::sleep(Duration::from_millis(rnd(500)));
        r.stop();
    }
    r.m.fail_every.store(0, Relaxed);
    r.m.latency.store(0, Relaxed);
    r.start();
    r.same();
    let t: std::collections::HashSet<Vec<u8>> =
        r.m.s.lock().unwrap().tree().into_values().flatten().map(|d| d.to_vec()).collect();
    for (p, d) in &before {
        assert!(t.contains(d), "{p} is not in the cloud")
    }
    for d in &cloud {
        assert!(t.contains(d), "something the cloud had is gone")
    }
}

/// With a limit, nothing outside the folder reaches the cloud: not even moves across its border.
#[test]
fn only_one_folder_is_uploaded() {
    let mut r = Rig::new("only");
    let t = r.add(ROOT, "Test", None);
    r.add(&t, "in.txt", Some(b"in"));
    r.add(&t, "leaves.txt", Some(b"leaves"));
    r.add(&t, "goes.txt", Some(b"goes"));
    for n in ["enters.txt", "edited.txt", "deleted.txt", "renamed.txt"] {
        r.add(ROOT, n, Some(n.as_bytes()));
    }
    let d = r.add(ROOT, "Test two", None);
    r.add(&d, "x.txt", Some(b"x"));
    r.only = Some("test".into());
    r.start();
    r.quiet();
    for f in ["edited.txt", "enters.txt", "Test\\leaves.txt"] {
        fs::read(r.root.join(f)).unwrap();
    }
    r.quiet();
    r.put("outside.txt", b"o");
    r.put("Test two\\new.txt", b"o");
    r.put("Testing\\new.txt", b"o");
    r.put("edited.txt", b"changed here");
    fs::remove_file(r.root.join("deleted.txt")).unwrap();
    fs::rename(r.root.join("renamed.txt"), r.root.join("other.txt")).unwrap();
    fs::rename(r.root.join("enters.txt"), r.root.join("Test\\enters.txt")).unwrap();
    fs::rename(r.root.join("Test\\leaves.txt"), r.root.join("leaves.txt")).unwrap();
    r.put("Test\\new\\deep.txt", b"deep");
    r.put("Test\\in.txt", b"in, changed");
    fs::remove_file(r.root.join("Test\\goes.txt")).unwrap();
    let want = |r: &Rig| {
        let t = r.m.s.lock().unwrap().tree();
        let v: Vec<(String, String)> =
            t.into_iter().filter_map(|(k, v)| Some((k, String::from_utf8(v?.to_vec()).unwrap()))).collect();
        let v: Vec<(&str, &str)> = v.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        assert_eq!(
            v,
            [
                ("Test two\\x.txt", "x"),
                ("Test\\in.txt", "in, changed"),
                ("Test\\leaves.txt", "leaves"),
                ("Test\\new\\deep.txt", "deep"),
                ("deleted.txt", "deleted.txt"),
                ("edited.txt", "edited.txt"),
                ("enters.txt", "enters.txt"),
                ("renamed.txt", "renamed.txt")
            ]
        );
    };
    r.quiet();
    want(&r);
    // The scan after a restart finds the same differences and must hold them back too.
    r.stop();
    r.start();
    r.quiet();
    want(&r);
    // An empty limit allows nothing.
    r.stop();
    r.only = Some(String::new());
    r.start();
    r.put("Test\\late.txt", b"late");
    r.quiet();
    want(&r);
    // Without the limit everything held back is sent.
    r.stop();
    r.only = None;
    r.start();
    r.same();
    assert!(r.m.s.lock().unwrap().tree().contains_key("Testing\\new.txt"));
}

/// Files marked "Free up space" are sent first and only then freed.
#[test]
fn marked_files_are_freed_after_upload() {
    let mut r = Rig::new("marked");
    r.readonly = true;
    r.start();
    r.quiet();
    let p = r.root.join("big.bin");
    fs::write(&p, noise(300_000, 5)).unwrap();
    assert!(std::process::Command::new("attrib").args(["+U"]).arg(&p).status().unwrap().success());
    r.quiet();
    assert_eq!(cf::stat(&p).unwrap().attrs & cf::RECALL, 0, "freed without being in the cloud");
    r.stop();
    r.readonly = false;
    r.start();
    r.quiet();
    assert_eq!(r.m.s.lock().unwrap().tree()["big.bin"].as_ref().unwrap().as_slice(), noise(300_000, 5));
    assert_ne!(cf::stat(&p).unwrap().attrs & cf::RECALL, 0, "not freed");
    assert_eq!(fs::read(&p).unwrap(), noise(300_000, 5));
}

/// What the user set on a file outlives new dates and new content from the cloud.
#[test]
fn updates_keep_the_marks_of_a_file() {
    let mut r = Rig::new("marks");
    let ids: Vec<String> =
        ["keep.txt", "free.txt", "hidden.txt", "locked.txt"].iter().map(|n| r.add(ROOT, n, Some(b"one"))).collect();
    r.start();
    r.quiet();
    for (n, a) in [("keep.txt", "+P"), ("free.txt", "+U"), ("hidden.txt", "+H"), ("locked.txt", "+R")] {
        assert!(std::process::Command::new("attrib").arg(a).arg(r.root.join(n)).status().unwrap().success());
    }
    r.quiet();
    for id in &ids {
        r.m.s.lock().unwrap().write(id, b"two, longer".to_vec());
    }
    let t = Instant::now();
    while ["keep.txt", "free.txt", "hidden.txt", "locked.txt"]
        .iter()
        .any(|n| cf::stat(&r.root.join(n)).unwrap().size != 11)
    {
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "the new versions did not arrive: {:?}, {:?}",
            ["keep.txt", "free.txt", "hidden.txt", "locked.txt"].map(|n| cf::stat(&r.root.join(n)).map(|s| (
                s.size,
                s.attrs,
                s.in_sync()
            ))),
            r.h().shared.status.lock().unwrap().problems
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    r.quiet();
    let a = |n: &str| cf::stat(&r.root.join(n)).unwrap().attrs;
    assert_eq!(a("keep.txt") & (cf::PINNED | cf::RECALL), cf::PINNED, "kept files stay here");
    assert_eq!(a("free.txt") & (cf::UNPINNED | cf::RECALL), cf::UNPINNED | cf::RECALL);
    assert_eq!(a("hidden.txt") & 2, 2);
    assert_eq!(a("locked.txt") & 1, 1);
    assert_eq!(fs::read(r.root.join("keep.txt")).unwrap(), b"two, longer");
}

/// Git keeps its files read-only. They are sent, freed and read back like any other.
#[test]
fn read_only_files_are_freed_too() {
    let mut r = Rig::new("readonly_files");
    r.start();
    r.quiet();
    let p = r.root.join("object");
    let t = r.root.join("later");
    for (p, s) in [(&p, 7), (&t, 8)] {
        fs::write(p, noise(50_000, s)).unwrap();
    }
    assert!(std::process::Command::new("attrib").args(["+R", "+U"]).arg(&p).status().unwrap().success());
    assert!(std::process::Command::new("attrib").arg("+R").arg(&t).status().unwrap().success());
    let when = cf::stat(&p).unwrap().mtime;
    r.quiet();
    assert!(std::process::Command::new("attrib").arg("+U").arg(&t).status().unwrap().success());
    r.quiet();
    for (p, seed) in [(&p, 7), (&t, 8)] {
        let s = cf::stat(p).unwrap();
        assert_eq!(s.attrs & (cf::RECALL | 1), cf::RECALL | 1, "not freed, or no longer read-only: {:x}", s.attrs);
        assert!(s.in_sync());
        assert_eq!(fs::read(p).unwrap(), noise(50_000, seed));
    }
    assert!(swiftdrive::time::same(cf::stat(&p).unwrap().mtime, when));
    assert!(r.h().shared.status.lock().unwrap().problems.is_empty());
}

/// Stopped after a folder was made in the cloud and linked, but before that was noted down.
#[test]
fn contents_of_a_half_finished_folder_are_sent() {
    let mut r = Rig::new("half");
    // Many folders: the scan after a start is still busy when the change list tells of the new one.
    for i in 0..1500 {
        r.add(ROOT, &format!("d{i}"), None);
    }
    r.start();
    r.quiet();
    r.stop();
    let id = r.add(ROOT, "Half", None);
    r.put("Half\\sub\\a.txt", b"a");
    cf::convert(&cf::open_meta(&r.root.join("Half"), true).unwrap(), &id).unwrap();
    r.m.latency.store(10, Relaxed);
    r.start();
    // A local change starts the scan before the change list is here.
    r.put("kick.txt", b"k");
    r.quiet();
    r.m.latency.store(0, Relaxed);
    r.same();
}

/// The numbers move while a large file is on its way, not only when a piece of it is done.
#[test]
fn progress_is_continuous_and_adds_up() {
    let mut r = Rig::new("progress");
    r.start();
    r.quiet();
    r.m.speed.store(12 << 20, Relaxed);
    let sizes = [25usize << 20, 6 << 20];
    for (i, n) in sizes.iter().enumerate() {
        fs::write(r.root.join(format!("big{i}.bin")), noise(*n, i as u32 + 1)).unwrap();
    }
    for i in 0..40 {
        r.put(&format!("many\\{i}.txt"), &noise(500, i));
    }
    let (t, mut seen, mut whole, mut speeds) = (Instant::now(), vec![0i64], false, 0);
    let sh = r.h().shared.clone();
    loop {
        if let Some(v) = sh.copy.view(&sh.graph) {
            if v.bytes != *seen.last().unwrap() {
                seen.push(v.bytes)
            }
            if let Some((f, b)) = v.left
                && f > 0
                && v.files + f == 42
                && v.bytes + b == (31 << 20) + 20_000
            {
                whole = true
            }
            if v.speed > 1e6 {
                speeds += 1
            }
            if !v.active {
                break;
            }
        }
        assert!(t.elapsed() < Duration::from_secs(25), "never over: {:?}", sh.copy.view(&sh.graph));
        std::thread::sleep(Duration::from_millis(30));
    }
    let step = seen.windows(2).map(|w| w[1] - w[0]).max().unwrap();
    assert!(step < 3 << 20 && seen.len() > 25, "{} steps, the largest {step}", seen.len());
    assert!(whole, "the total was never right");
    assert!(speeds > 5);
    let v = sh.copy.view(&sh.graph).unwrap();
    assert_eq!((v.files, v.bytes, v.left, v.now), (42, (31 << 20) + 20_000, Some((0, 0)), 0));
    r.m.speed.store(0, Relaxed);
    r.same();
}

/// When the service asks for a break, it gets one, the status says so, and the work goes on after it.
#[test]
fn a_requested_break_is_kept_and_shown() {
    let mut r = Rig::new("break");
    r.start();
    r.quiet();
    r.m.retry_after.store(5, Relaxed);
    r.m.fail_every.store(1, Relaxed);
    r.put("a.txt", b"one");
    let sh = r.h().shared.clone();
    let (t, mut shown) = (Instant::now(), false);
    while t.elapsed() < Duration::from_secs(10) && !shown {
        shown = swiftdrive::ipc::state(&sh).1.starts_with("Microsoft asked to wait");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(shown, "{:?}", swiftdrive::ipc::state(&sh));
    r.m.fail_every.store(0, Relaxed);
    let n = r.m.requests.load(Relaxed);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(r.m.requests.load(Relaxed) - n <= 1, "requests went out during the break");
    r.same();
}

/// What file managers ask for over the pipe: storage, files on their way, earlier versions.
#[test]
fn requests_of_file_managers() {
    let mut r = Rig::new("requests");
    let id = r.add(ROOT, "a.txt", Some(b"first"));
    r.start();
    r.quiet();
    let (sh, ask) = (r.h().shared.clone(), r.h().asker());
    let p = r.root.join("a.txt").to_string_lossy().into_owned();
    let say = |w: &[&str]| swiftdrive::ipc::answer(&sh, &ask, w);
    // Never waits for the service, however slow it is.
    r.m.latency.store(800, Relaxed);
    let t = Instant::now();
    assert_eq!(say(&["drive"]), "error\tnot known yet\n");
    assert!(t.elapsed() < Duration::from_millis(300));
    r.m.latency.store(0, Relaxed);
    while say(&["drive"]).starts_with("error") {
        assert!(t.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(50))
    }
    assert!(say(&["drive"]).starts_with("ok\nused\t1\ntotal\t1099511627776\nowner\t"));
    assert_eq!(say(&["moves"]), "ok\n");
    assert_eq!(say(&["versions", &p]), "ok\n");

    r.m.s.lock().unwrap().write(&id, b"second one".to_vec());
    r.quiet();
    r.put("a.txt", b"third");
    r.quiet();
    let v = say(&["versions", &p]);
    let rows: Vec<Vec<&str>> = v.lines().skip(1).map(|l| l.split('\t').collect()).collect();
    assert_eq!(rows.iter().map(|x| (x[0], x[2])).collect::<Vec<_>>(), [("2.0", "10"), ("1.0", "5")], "{v}");
    for (n, want) in [("1.0", "first"), ("2.0", "second one"), ("1.0", "first")] {
        let got = say(&["getversion", &p, n]);
        assert_eq!(fs::read_to_string(got.strip_prefix("ok\t").unwrap().trim()).unwrap(), want);
    }
    assert!(say(&["getversion", &p, "9.0"]).starts_with("error"));
    assert!(say(&["getversion", &p]).starts_with("error"));
    assert!(say(&["versions", "C:\\elsewhere.txt"]).starts_with("error"));

    // Work that was not sent yet is not put at risk.
    sh.pause(true);
    r.put("a.txt", b"unsent");
    assert!(say(&["restoreversion", &p, "1.0"]).contains("not sent yet"));
    sh.pause(false);
    r.quiet();
    assert!(say(&["restoreversion", &p, "2.0"]).starts_with("ok"));
    let t = Instant::now();
    while fs::read(&p).ok().as_deref() != Some(b"second one") {
        assert!(t.elapsed() < Duration::from_secs(10), "the version did not arrive");
        std::thread::sleep(Duration::from_millis(50));
    }
    r.same();

    // A file that is being sent shows up, with how far it is.
    r.m.speed.store(4 << 20, Relaxed);
    r.put("big.bin", &noise(6 << 20, 3));
    let (t, mut seen) = (Instant::now(), false);
    while !seen && t.elapsed() < Duration::from_secs(10) {
        seen = say(&["moves"]).lines().any(|l| l.starts_with("up\t") && l.ends_with("\t6291456\tbig.bin"));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(seen);
    r.m.speed.store(0, Relaxed);
    r.quiet();
    assert!(say(&["pause", "0"]).starts_with("error") && !sh.paused.load(Relaxed));
    assert!(say(&["pause", "2"]).starts_with("ok") && sh.paused.load(Relaxed));
    assert!(say(&["resume"]).starts_with("ok") && !sh.paused.load(Relaxed));
}

#[test]
fn versions_are_restored_only_where_changes_are_allowed() {
    let mut r = Rig::new("versions_ro");
    let id = r.add(ROOT, "a.txt", Some(b"first"));
    r.m.s.lock().unwrap().write(&id, b"second".to_vec());
    r.readonly = true;
    r.start();
    r.quiet();
    let p = r.root.join("a.txt").to_string_lossy().into_owned();
    let try_it = |r: &Rig| swiftdrive::ipc::answer(&r.h().shared, &r.h().asker(), &["restoreversion", &p, "1.0"]);
    let a = try_it(&r);
    assert!(a.starts_with("error\tRead-only"), "{a}");
    // Nor outside the one folder that may be changed.
    r.stop();
    r.readonly = false;
    r.only = Some("Elsewhere".into());
    r.start();
    r.quiet();
    let a = try_it(&r);
    assert!(a.contains("limited to another folder"), "{a}");
    assert_eq!(**r.m.s.lock().unwrap().tree()["a.txt"].as_ref().unwrap(), b"second".to_vec());
}

/// Large files on a slow line do not hold up everything else.
#[test]
fn short_work_does_not_wait_for_large_files() {
    let mut r = Rig::new("lanes");
    for i in 0..5 {
        r.add(ROOT, &format!("old{i}.txt"), Some(b"x"));
    }
    r.start();
    r.quiet();
    r.m.speed.store(1 << 20, Relaxed);
    for i in 0..20 {
        fs::write(r.root.join(format!("big{i}.bin")), noise(8 << 20, i + 1)).unwrap();
    }
    std::thread::sleep(Duration::from_millis(1500));
    let t = Instant::now();
    for i in 0..5 {
        fs::remove_file(r.root.join(format!("old{i}.txt"))).unwrap();
    }
    for i in 0..20 {
        r.put(&format!("small{i}.txt"), b"small");
    }
    loop {
        let m = r.m.s.lock().unwrap().tree();
        if !m.keys().any(|k| k.starts_with("old")) && m.keys().filter(|k| k.starts_with("small")).count() == 20 {
            break;
        }
        drop(m);
        assert!(t.elapsed() < Duration::from_secs(5), "held up by the large files");
        std::thread::sleep(Duration::from_millis(30));
    }
    r.m.speed.store(0, Relaxed);
    r.quiet();
    r.same();
}

/// A file saved now does not wait until thousands of old ones are through.
#[test]
fn new_files_go_before_a_long_queue() {
    use std::os::windows::fs::FileTimesExt;
    let mut r = Rig::new("fresh");
    r.start();
    r.quiet();
    r.m.latency.store(100, Relaxed);
    let old = std::time::SystemTime::now() - Duration::from_secs(86400 * 30);
    let away = r.root.parent().unwrap().join("fresh_old");
    fs::create_dir_all(&away).unwrap();
    for i in 0..1200 {
        let p = away.join(format!("old{i}.txt"));
        fs::write(&p, b"old").unwrap();
        fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(old).set_created(old))
            .unwrap();
    }
    for i in 0..1200 {
        fs::rename(away.join(format!("old{i}.txt")), r.root.join(format!("old{i}.txt"))).unwrap();
    }
    fs::remove_dir(&away).unwrap();
    std::thread::sleep(Duration::from_millis(2500));
    r.put("new\\now.txt", b"now");
    let t = Instant::now();
    loop {
        let m = r.m.s.lock().unwrap().tree();
        if m.contains_key("new\\now.txt") {
            let n = m.keys().filter(|k| k.starts_with("old")).count();
            assert!(n < 1100, "the queue was already through: {n}");
            break;
        }
        drop(m);
        assert!(t.elapsed() < Duration::from_secs(5), "waited behind old files");
        std::thread::sleep(Duration::from_millis(30));
    }
    r.m.latency.store(0, Relaxed);
    r.quiet();
    r.same();
}

/// OneDrive now and then refuses to make a folder, and does it a moment later. The next try does not
/// wait until a long queue is through, and nobody is told of a problem.
#[test]
fn a_refused_folder_is_tried_again_soon() {
    use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
    let mut r = Rig::new("refused");
    r.start();
    r.quiet();
    r.m.latency.store(100, Relaxed);
    *r.m.refuse.lock().unwrap() = ("format".into(), 2);
    let old = std::time::SystemTime::now() - Duration::from_secs(86400 * 30);
    let away = r.root.parent().unwrap().join("refused_old");
    let age = |p: &Path| {
        let f = fs::File::options().access_mode(0x100).share_mode(7).custom_flags(0x0200_0000).open(p).unwrap();
        f.set_times(fs::FileTimes::new().set_modified(old).set_created(old)).unwrap()
    };
    fs::create_dir_all(away.join("format")).unwrap();
    fs::write(away.join("format\\in.txt"), b"inside").unwrap();
    age(&away.join("format\\in.txt"));
    age(&away.join("format"));
    for i in 0..1500 {
        let p = away.join(format!("old{i}.txt"));
        fs::write(&p, b"old").unwrap();
        age(&p);
    }
    fs::rename(away.join("format"), r.root.join("format")).unwrap();
    for i in 0..1500 {
        fs::rename(away.join(format!("old{i}.txt")), r.root.join(format!("old{i}.txt"))).unwrap();
    }
    fs::remove_dir(&away).unwrap();
    let t = Instant::now();
    loop {
        assert!(r.h().shared.status.lock().unwrap().problems.is_empty(), "a passing refusal is no problem");
        let m = r.m.s.lock().unwrap().tree();
        if m.contains_key("format") {
            let n = m.keys().filter(|k| k.starts_with("old")).count();
            assert!(n < 1200, "it waited for the queue: {n}");
            break;
        }
        drop(m);
        assert!(t.elapsed() < Duration::from_secs(20), "the folder was never made");
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(r.m.refuse.lock().unwrap().1, 0);
    r.m.latency.store(0, Relaxed);
    r.same();
}

/// What OneDrive keeps refusing is shown, and goes through once it is accepted after all.
#[test]
fn a_lasting_refusal_is_shown() {
    let mut r = Rig::new("refused_long");
    r.start();
    r.quiet();
    *r.m.refuse.lock().unwrap() = ("never".into(), usize::MAX);
    r.put("never\\in.txt", b"inside");
    let problems = |r: &Rig| r.h().shared.status.lock().unwrap().problems.clone();
    let t = Instant::now();
    while problems(&r).is_empty() {
        assert!(t.elapsed() < Duration::from_secs(40), "nobody was told");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(problems(&r)["never"].contains("refused"));
    r.m.refuse.lock().unwrap().1 = 0;
    r.h().ask(Cmd::Sync);
    r.same();
    assert!(problems(&r).is_empty());
}

/// A folder takes the name of another one, whose contents were moved into it before.
#[test]
fn a_folder_takes_the_place_of_another() {
    let mut r = Rig::new("place");
    let (a, b) = (r.add(ROOT, "a", None), r.add(ROOT, "b", None));
    r.add(&a, "x.txt", Some(b"x"));
    let d = r.add(&b, "d", None);
    r.add(&d, "in.txt", Some(b"inside"));
    r.start();
    r.quiet();
    let at = |p: &str| r.root.join(p);
    fs::rename(at("b\\d"), at("a\\d")).unwrap();
    fs::remove_dir(at("b")).unwrap();
    fs::rename(at("a"), at("b")).unwrap();
    fs::write(at("b\\new.txt"), b"new").unwrap();
    r.same();
    assert_eq!(r.cloud("b"), a);
    assert_eq!(r.cloud("b/d"), d, "moved, not sent again");
    assert_eq!(r.m.s.lock().unwrap().tree().len(), 5);
}

/// The same, while the cloud deletes the folder that had the name before. That is no reason to touch the new one.
#[test]
fn a_deletion_does_not_hit_what_took_the_place() {
    let mut r = Rig::new("place_deleted");
    let (a, b) = (r.add(ROOT, "a", None), r.add(ROOT, "b", None));
    r.add(&a, "x.txt", Some(b"x"));
    let f = r.add(ROOT, "f.txt", Some(b"first"));
    r.add(ROOT, "g.txt", Some(b"second"));
    r.start();
    r.quiet();
    r.stop();
    fs::remove_dir(r.root.join("b")).unwrap();
    fs::rename(r.root.join("a"), r.root.join("b")).unwrap();
    fs::rename(r.root.join("g.txt"), r.root.join("f.txt")).unwrap();
    r.m.s.lock().unwrap().delete(&b);
    r.m.s.lock().unwrap().delete(&f);
    r.start();
    r.same();
    let m = r.m.s.lock().unwrap().tree();
    assert_eq!(m.keys().collect::<Vec<_>>(), ["b", "b\\x.txt", "f.txt"]);
    assert_eq!(m["f.txt"].as_ref().unwrap().to_vec(), b"second");
}

/// Two online-only files, and two folders, change names with each other. With SwiftDrive running and without.
#[test]
fn names_are_swapped() {
    for running in [true, false] {
        let mut r = Rig::new(&format!("swap_{running}"));
        let (f, g) = (r.add(ROOT, "f.txt", Some(b"first")), r.add(ROOT, "g.txt", Some(b"second one")));
        let (a, b) = (r.add(ROOT, "a", None), r.add(ROOT, "b", None));
        r.add(&a, "in_a.txt", Some(b"in a"));
        r.add(&b, "in_b.txt", Some(b"in b"));
        r.add(&a, "both.txt", Some(b"both, a"));
        r.add(&b, "both.txt", Some(b"both, from b"));
        r.start();
        r.quiet();
        if !running {
            r.stop()
        }
        let away = r.root.join("away");
        for (x, y) in [("f.txt", "g.txt"), ("a", "b")] {
            fs::rename(r.root.join(x), &away).unwrap();
            fs::rename(r.root.join(y), r.root.join(x)).unwrap();
            fs::rename(&away, r.root.join(y)).unwrap();
        }
        if !running {
            r.start()
        }
        r.same();
        let m = r.m.s.lock().unwrap().tree();
        let text = |k: &str| String::from_utf8(m[k].as_ref().unwrap().to_vec()).unwrap();
        assert_eq!((text("f.txt"), text("g.txt")), ("second one".into(), "first".into()));
        assert_eq!((text("b\\in_a.txt"), text("a\\in_b.txt")), ("in a".into(), "in b".into()));
        assert_eq!((text("b\\both.txt"), text("a\\both.txt")), ("both, a".into(), "both, from b".into()));
        assert_eq!(m.len(), 8, "{:?}", m.keys());
        drop(m);
        assert_eq!([r.cloud("g.txt"), r.cloud("f.txt"), r.cloud("b"), r.cloud("a")], [f, g, a, b], "sent again");
    }
}

/// The cloud deletes a folder into which online-only things were just moved here. They were not deleted.
#[test]
fn what_was_moved_into_a_deleted_folder_stays() {
    let mut r = Rig::new("moved_into_deleted");
    let d = r.add(ROOT, "d", None);
    r.add(&d, "old.txt", Some(b"old"));
    r.add(ROOT, "x.txt", Some(b"x"));
    let e = r.add(ROOT, "e", None);
    r.add(&e, "y.txt", Some(b"y"));
    r.start();
    r.quiet();
    r.stop();
    fs::rename(r.root.join("x.txt"), r.root.join("d\\x.txt")).unwrap();
    fs::rename(r.root.join("e"), r.root.join("d\\e")).unwrap();
    r.m.s.lock().unwrap().delete(&d);
    r.start();
    r.same();
    let m = r.m.s.lock().unwrap().tree();
    assert_eq!(m.keys().collect::<Vec<_>>(), ["d", "d\\e", "d\\e\\y.txt", "d\\x.txt"]);
}

/// Another file takes the name of one that gets new content in the cloud at the same time.
#[test]
fn new_content_does_not_hit_what_took_the_place() {
    let mut r = Rig::new("place_edited");
    let f = r.add(ROOT, "f.txt", Some(b"first"));
    let g = r.add(ROOT, "g.txt", Some(b"second one"));
    r.start();
    r.quiet();
    r.stop();
    fs::rename(r.root.join("f.txt"), r.root.join("moved.txt")).unwrap();
    fs::rename(r.root.join("g.txt"), r.root.join("f.txt")).unwrap();
    r.m.s.lock().unwrap().write(&f, b"first, newer".to_vec());
    r.start();
    r.same();
    let m = r.m.s.lock().unwrap().tree();
    assert_eq!(m.keys().collect::<Vec<_>>(), ["f.txt", "moved.txt"]);
    assert_eq!(m["moved.txt"].as_ref().unwrap().to_vec(), b"first, newer");
    assert_eq!(m["f.txt"].as_ref().unwrap().to_vec(), b"second one");
    drop(m);
    assert_eq!([r.cloud("moved.txt"), r.cloud("f.txt")], [f, g]);
}

/// The old file is kept under another name, and a new one is written in its place.
#[test]
fn an_old_version_is_kept_under_another_name() {
    let mut r = Rig::new("old_kept");
    let f = r.add(ROOT, "f.txt", Some(b"the old text"));
    r.start();
    r.quiet();
    for i in 0..5 {
        fs::rename(r.root.join("f.txt"), r.root.join(format!("old{i}.txt"))).unwrap();
        fs::write(r.root.join("f.txt"), format!("text {i}")).unwrap();
        std::thread::sleep(Duration::from_millis(i * 60));
    }
    r.same();
    let m = r.m.s.lock().unwrap().tree();
    assert_eq!(m["old0.txt"].as_ref().unwrap().to_vec(), b"the old text");
    assert_eq!(m["old4.txt"].as_ref().unwrap().to_vec(), b"text 3");
    assert_eq!(m["f.txt"].as_ref().unwrap().to_vec(), b"text 4");
    assert_eq!(m.len(), 6);
    drop(m);
    assert_eq!(r.cloud("old0.txt"), f);
}

/// A program writes to a file just before it is marked as in sync. That must not hide the change.
#[test]
fn a_mark_does_not_hide_a_change() {
    let mut r = Rig::new("late_mark");
    for n in ["same.txt", "other.txt", "longer.txt"] {
        r.add(ROOT, n, Some(b"cloud"));
    }
    r.start();
    r.quiet();
    r.h().shared.pause(true);
    let marked = |n: &str, d: &[u8]| {
        let p = r.root.join(n);
        fs::read(&p).unwrap();
        let was = cf::stat(&p).unwrap();
        fs::write(&p, d).unwrap();
        cf::mark_unchanged(&cf::open_meta(&p, true).unwrap(), &was).unwrap();
        cf::stat(&p).unwrap().in_sync()
    };
    assert!(!marked("same.txt", b"local"));
    assert!(!marked("longer.txt", b"local, longer"));
    let p = r.root.join("other.txt");
    let was = cf::stat(&p).unwrap();
    cf::mark_unchanged(&cf::open_meta(&p, true).unwrap(), &was).unwrap();
    assert!(cf::stat(&p).unwrap().in_sync());
    r.h().shared.pause(false);
    r.same();
    let m = r.m.s.lock().unwrap().tree();
    assert_eq!(m["same.txt"].as_ref().unwrap().to_vec(), b"local");
    assert_eq!(m["longer.txt"].as_ref().unwrap().to_vec(), b"local, longer");
}

/// Files are deleted here while the cloud gives them other names. Nothing may stay behind that cannot be opened.
#[test]
fn deleted_here_while_renamed_there() {
    let mut r = Rig::new("ghosts");
    let ids: Vec<_> = (0..8).map(|i| r.add(ROOT, &format!("f{i}.txt"), Some(b"text"))).collect();
    r.start();
    r.quiet();
    r.m.latency.store(700, Relaxed);
    for (i, id) in ids.iter().enumerate() {
        fs::remove_file(r.root.join(format!("f{i}.txt"))).unwrap();
        std::thread::sleep(Duration::from_millis(550));
        let mut s = r.m.s.lock().unwrap();
        if !s.nodes[id].gone {
            s.rename(id, ROOT, &format!("new{i}.txt"))
        }
    }
    r.m.latency.store(0, Relaxed);
    r.same();
}

/// The cloud renames a file while the last step of its upload is under way, and it is deleted here.
#[test]
fn renamed_there_before_the_upload_ends() {
    let mut r = Rig::new("late_rename");
    r.start();
    r.quiet();
    r.m.latency.store(300, Relaxed);
    for (i, delete) in [(0, true), (1, false), (2, true), (3, false)] {
        let (name, new) = (format!("f{i}.txt"), format!("new{i}.txt"));
        r.put(&name, b"text");
        let t = Instant::now();
        let id = loop {
            assert!(t.elapsed() < Duration::from_secs(10));
            if let Some(id) = r.m.s.lock().unwrap().find(&name) {
                break id;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        r.m.s.lock().unwrap().rename(&id, ROOT, &new);
        if delete {
            fs::remove_file(r.root.join(&name)).unwrap()
        }
    }
    r.m.latency.store(0, Relaxed);
    r.same();
    let m = r.m.s.lock().unwrap().tree();
    assert!(m.contains_key("new1.txt") && m.contains_key("new3.txt"), "{:?}", m.keys());
}

/// The address for a large upload expires before its end. What was sent keeps the name taken for a while.
#[test]
fn an_expired_upload_starts_anew() {
    let mut r = Rig::new("expired_upload");
    r.start();
    r.quiet();
    let d = noise(25_000_000, 5);
    r.m.expire.store(1, Relaxed);
    r.put("large.bin", &d);
    r.same();
    assert_eq!(r.m.taken.lock().unwrap().len(), 1);
    // Nothing helps for now: say so, and go on once the name is free.
    r.m.expire.store(2, Relaxed);
    r.put("other.bin", &d);
    let t = Instant::now();
    while !r.h().shared.status.lock().unwrap().problems.contains_key("other.bin") {
        assert!(t.elapsed() < Duration::from_secs(100), "nobody was told");
        std::thread::sleep(Duration::from_millis(50));
    }
    r.m.taken.lock().unwrap().clear();
    r.h().ask(Cmd::Sync);
    r.same();
    assert!(r.h().shared.status.lock().unwrap().problems.is_empty());
}

/// While such an upload starts anew, somebody else writes to the file it left. Both are kept.
#[test]
fn an_upload_started_anew_replaces_nothing() {
    let mut r = Rig::new("expired_taken");
    r.start();
    r.quiet();
    let d = noise(35_000_000, 6);
    r.m.expire.store(1, Relaxed);
    r.m.speed.store(8 << 20, Relaxed);
    r.put("large.bin", &d);
    let t = Instant::now();
    // The first session expires, the second one replaces what it left.
    let id = loop {
        assert!(t.elapsed() < Duration::from_secs(20));
        let s = r.m.s.lock().unwrap();
        if s.sessions.len() == 2 {
            break s.find("large.bin").unwrap();
        }
        drop(s);
        std::thread::sleep(Duration::from_millis(5));
    };
    r.m.s.lock().unwrap().write(&id, b"from somebody else".to_vec());
    r.m.speed.store(0, Relaxed);
    r.same();
    let m = r.m.s.lock().unwrap().tree();
    assert_eq!(m.len(), 2, "{:?}", m.keys());
    assert_eq!(m["large.bin"].as_ref().unwrap().to_vec(), b"from somebody else");
    assert!(m.values().any(|v| v.as_ref().unwrap().to_vec() == d));
}

/// A file is in the cloud although the list of changes does not say so, as after an upload whose last
/// answer was lost. The same file here belongs to it. Another one with its name is left alone, and shown.
#[test]
fn a_file_the_list_does_not_show() {
    let mut r = Rig::new("unlisted");
    r.start();
    r.quiet();
    let d = noise(12_000_000, 7);
    let ids: Vec<_> = {
        let mut s = r.m.s.lock().unwrap();
        [("large.bin", &d[..]), ("small.txt", b"same"), ("other.txt", b"theirs")]
            .map(|(n, d)| {
                let id = s.add(ROOT, n, Some(d.to_vec()), time::now());
                s.nodes.get_mut(&id).unwrap().seq = 0;
                id
            })
            .into()
    };
    r.put("large.bin", &d);
    r.put("small.txt", b"same");
    r.put("other.txt", b"ours");
    let t = Instant::now();
    while !r.h().shared.status.lock().unwrap().problems.contains_key("other.txt") {
        assert!(t.elapsed() < Duration::from_secs(60), "nobody was told");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(r.h().shared.status.lock().unwrap().problems.len(), 1);
    assert!(r.attrs("large.bin") & cf::RECALL == 0 && cf::stat(&r.root.join("large.bin")).unwrap().in_sync());
    assert!(cf::stat(&r.root.join("small.txt")).unwrap().in_sync());
    assert_eq!(fs::read(r.root.join("other.txt")).unwrap(), b"ours");
    // Once the list has it, both are kept.
    for (id, n) in ids.iter().zip(["large.bin", "small.txt", "other.txt"]) {
        r.m.s.lock().unwrap().rename(id, ROOT, n);
    }
    r.same();
    let m = r.m.s.lock().unwrap().tree();
    assert_eq!(m.len(), 4, "{:?}", m.keys());
    assert_eq!(m["other.txt"].as_ref().unwrap().to_vec(), b"theirs");
    drop(m);
    assert_eq!([r.cloud("large.bin"), r.cloud("small.txt")], [ids[0].clone(), ids[1].clone()]);
}
