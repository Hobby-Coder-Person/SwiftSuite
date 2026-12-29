//! Background work. The UI thread never touches a disk or a shell extension to
//! draw: everything here reports back through `Msg`.
use crate::archive;
use crate::cloud::CloudState;
use crate::engine::{self, Listing};
use crate::mft::{Index, helper};
use crate::model::Loc;
use crate::preview::{self, Preview};
use crate::shell::{self, Image, Op, OpDone, Pidl, VirtualItem};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows_core::PCWSTR;

pub const WM_WORK: u32 = WM_APP + 1;

pub struct Loaded {
    pub list: Listing,
    pub virt: Vec<VirtualItem>,
    pub sync: bool,
    pub fs: bool,
    pub partial: bool,
    /// The zip file this is inside of.
    pub zip: Option<String>,
}
#[derive(Clone, Debug)]
pub struct NavItem {
    pub label: String,
    pub path: String,
}
#[derive(Clone, Copy, PartialEq)]
pub enum OpKind {
    Do,
    /// As `Do`, with items that only get another name.
    Rename,
    Undo,
    Redo,
}

pub enum Msg {
    TreeChanged(String),
    /// What else there is to say about a file, for the details pane.
    Facts(String, Vec<(String, String)>),
    /// A drive has another name.
    Drives,
    /// Yes, that many files are to be opened.
    OpenAll(bool),
    Tip {
        path: String,
        text: String,
    },
    Loaded {
        tab: u64,
        generation: u64,
        result: Result<Loaded, String>,
    },
    /// What a tab that still has nothing to show is waiting for.
    Waiting {
        tab: u64,
        generation: u64,
        text: String,
    },
    /// The address turned out to be a file: open it.
    IsFile {
        tab: u64,
        generation: u64,
        path: String,
    },
    Unpinned(Option<String>),
    /// A file of a zip as a file of its own; None when only Windows can do it.
    Unpacked {
        path: String,
        result: Result<Option<String>, String>,
    },
    Hits {
        tab: u64,
        generation: u64,
        hits: Listing,
        done: Option<String>,
    },
    Changed {
        tab: u64,
        path: String,
    },
    Image {
        key: String,
        image: Option<Image>,
    },
    FolderState {
        dir: String,
        name: String,
        state: CloudState,
    },
    /// Values of extra columns, by item name.
    Props {
        tab: u64,
        dir: String,
        items: Vec<(String, Vec<(u8, crate::columns::Val)>)>,
        last: bool,
    },
    Preview {
        token: u64,
        path: String,
        what: Preview,
    },
    /// A page of the PDF in the preview pane.
    Page {
        token: u64,
        page: usize,
        image: Option<Image>,
    },
    /// What SwiftDrive is doing; None when there is none.
    Drive(Option<Box<crate::drive::Drive>>),
    /// An address SwiftDrive was asked for; `web` means open it, else copy it.
    Address {
        web: bool,
        result: Result<String, String>,
    },
    /// Where a network device can be set up, if it has a web page.
    Device {
        path: String,
        page: Option<String>,
    },
    /// Whether Windows lets this computer look for others.
    NetVisible(bool),
    /// An error from a background job, for the status bar.
    Note(String),
    Sizes {
        tab: u64,
        dir: String,
        result: Result<HashMap<String, u64>, String>,
    },
    /// `more` when the list is still growing.
    Nav {
        under: String,
        items: Vec<NavItem>,
        more: bool,
    },
    OpDone {
        done: OpDone,
        kind: OpKind,
        rename: bool,
        dir: String,
    },
}

#[derive(Clone)]
pub struct Tx {
    tx: Sender<Msg>,
    hwnd: isize,
}
impl Tx {
    pub fn new(tx: Sender<Msg>, hwnd: HWND) -> Tx {
        Tx { tx, hwnd: hwnd.0 as isize }
    }
    pub fn hwnd(&self) -> HWND {
        HWND(self.hwnd as _)
    }
    pub fn send(&self, m: Msg) {
        if self.tx.send(m).is_ok() {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd()), WM_WORK, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// Do something that may hang, such as asking a server that is gone, without
/// waiting for it longer than this many milliseconds. It goes on regardless.
pub fn within<T: Send + 'static>(ms: u64, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        shell::com_init();
        let _ = tx.send(f());
    });
    rx.recv_timeout(Duration::from_millis(ms)).ok()
}

fn reason(e: &windows_core::Error) -> String {
    match WIN32_ERROR(e.code().0 as u32 & 0xffff) {
        ERROR_ACCESS_DENIED => "You don't have permission to open this folder.".into(),
        ERROR_PATH_NOT_FOUND | ERROR_FILE_NOT_FOUND | ERROR_INVALID_NAME => {
            "This location can't be found. It may have been moved or deleted.".into()
        }
        ERROR_NOT_READY => "There is no disk in this drive.".into(),
        _ => e.message().trim().to_string(),
    }
}

pub fn load(tx: Tx, tab: u64, generation: u64, loc: Loc, cols: Vec<u8>, cancel: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let send = |result| tx.send(Msg::Loaded { tab, generation, result });
        // Trying a zip as a folder would download one that is online-only.
        let zip = || archive::looks(&loc.path) && archive::inside(&loc.path).is_some();
        if loc.fs && !zip() {
            let start = Instant::now();
            let mut last = start;
            let r = engine::list_dir(&loc.path, &cancel, |l| {
                // Show slow folders while they are still arriving.
                if start.elapsed() > Duration::from_millis(150) && last.elapsed() > Duration::from_millis(400) {
                    last = Instant::now();
                    send(Ok(Loaded { list: l.clone(), virt: vec![], sync: false, fs: true, partial: true, zip: None }));
                }
                true
            });
            match r {
                Ok(list) => {
                    let sync = crate::cloud::in_sync_root(&loc.path);
                    return send(Ok(Loaded { list, virt: vec![], sync, fs: true, partial: false, zip: None }));
                }
                Err(_) if cancel.load(Relaxed) => return,
                Err(e) => {
                    let is_file = std::fs::metadata(&loc.path).is_ok_and(|m| m.is_file());
                    if !is_file {
                        return send(Err(reason(&e)));
                    }
                }
            }
        }
        shell::com_init();
        if loc.path == crate::model::BACKGROUNDS {
            let (list, virt) = crate::backdrop::list(&cancel);
            return send(Ok(Loaded { list, virt, sync: false, fs: false, partial: false, zip: None }));
        }
        if let Some((z, at)) = archive::inside(&loc.path) {
            let say = |text| tx.send(Msg::Waiting { tab, generation, text });
            if let Err(e) = bring(&z, &cancel, &say) {
                if !cancel.load(Relaxed) {
                    send(Err(format!("This zip file can't be downloaded. {}", e.message().trim())));
                }
                return;
            }
            match archive::list(&z, &at) {
                Ok(Some((list, virt))) => {
                    return send(Ok(Loaded { list, virt, sync: false, fs: false, partial: false, zip: Some(z) }));
                }
                Ok(None) => return tx.send(Msg::IsFile { tab, generation, path: loc.path }),
                // Windows may still make sense of it.
                Err(_) => {}
            }
        }
        let r = Pidl::parse(&loc.path).and_then(|p| {
            use windows::Win32::System::SystemServices::SFGAO_FOLDER;
            let folder = unsafe { p.item()?.GetAttributes(SFGAO_FOLDER) }.is_ok_and(|a| a.contains(SFGAO_FOLDER));
            if !folder {
                return Ok(None);
            }
            // Items that take long to find are shown as they come. A second
            // thread does that, since this one is stuck until the next is found.
            let got = Mutex::new((Listing::default(), Vec::<VirtualItem>::new()));
            let done = AtomicBool::new(false);
            let r = std::thread::scope(|s| {
                let t = s.spawn(|| {
                    let (mut shown, mut wait) = (0, 150);
                    while !done.load(Relaxed) && !cancel.load(Relaxed) {
                        std::thread::park_timeout(Duration::from_millis(wait));
                        let g = got.lock().unwrap();
                        if g.1.len() > shown && !done.load(Relaxed) {
                            shown = g.1.len();
                            let (list, virt) = (g.0.clone(), g.1.clone());
                            drop(g);
                            send(Ok(Loaded { list, virt, sync: false, fs: false, partial: true, zip: None }));
                            // Copying a long list over and over would slow it down.
                            wait = 150 + shown as u64 / 10;
                        }
                    }
                });
                let r = shell::each_virtual(&p, &cols, &mut |n, e, v| {
                    let mut g = got.lock().unwrap();
                    g.0.push(n, e);
                    g.1.push(v);
                    !cancel.load(Relaxed)
                });
                done.store(true, Relaxed);
                t.thread().unpark();
                r
            });
            r.map(|_| Some(got.into_inner().unwrap()))
        });
        if cancel.load(Relaxed) {
            return;
        }
        match r {
            Ok(Some((list, virt))) => {
                send(Ok(Loaded { list, virt, sync: false, fs: false, partial: false, zip: None }))
            }
            Ok(None) => tx.send(Msg::IsFile { tab, generation, path: loc.path }),
            Err(e) => send(Err(reason(&e))),
        }
    });
}

/// Download an online-only file, saying how far it is. Leaving for another
/// folder stops that.
fn bring(path: &str, cancel: &Arc<AtomicBool>, say: &dyn Fn(String)) -> windows_core::Result<()> {
    let live = crate::files::Live { cancel: cancel.clone(), ..Default::default() };
    std::thread::scope(|s| {
        let t = s.spawn(|| crate::cloud::fetch(path, &live));
        let mut said = String::new();
        while !t.is_finished() {
            std::thread::sleep(Duration::from_millis(10));
            if live.fetching.load(Relaxed) {
                let (n, all) = (live.bytes.load(Relaxed), live.all_bytes.load(Relaxed));
                let size = engine::format_bytes;
                let text = format!("Downloading from the cloud: {} of {}", size(n), size(all));
                if text != said {
                    say(text.clone());
                    said = text;
                }
            }
        }
        t.join().unwrap_or_else(|_| Err(crate::files::err(1223)))
    })
}

/// A zip changes when something in its folder does.
pub fn watch_zip(tx: Tx, tab: u64, zip: &str, path: String, stop: Arc<AtomicBool>) {
    if let Some((d, _)) = shell::split(zip) {
        watch_as(tx, tab, d, path, stop);
    }
}
/// Unpack one file of a zip to where a program can open it.
pub fn unpack(tx: Tx, path: String) {
    std::thread::spawn(move || {
        shell::com_init();
        let result = archive::copy_of(&path, u64::MAX).map_err(|e| e.message().trim().to_string());
        tx.send(Msg::Unpacked { path, result });
    });
}

/// The Recycle Bin is a folder on each drive.
pub fn watch_bin(tx: Tx, tab: u64, stop: Arc<AtomicBool>) {
    let Some(me) = crate::info::my_sid() else { return };
    for d in engine::fixed_drives() {
        watch_as(
            tx.clone(),
            tab,
            format!(r"{}\$Recycle.Bin\{me}", d.trim_end_matches('\\')),
            crate::model::RECYCLE.into(),
            stop.clone(),
        );
    }
}

/// Tell the tab when its folder changes, until `stop` is set.
pub fn watch(tx: Tx, tab: u64, path: String, stop: Arc<AtomicBool>) {
    watch_as(tx, tab, path.clone(), path, stop);
}
fn watch_as(tx: Tx, tab: u64, dir: String, path: String, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || unsafe {
        let w = engine::extended(&if dir.ends_with(':') { format!("{dir}\\") } else { dir });
        let Ok(h) = CreateFileW(
            PCWSTR(w.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            None,
        ) else {
            return;
        };
        let Ok(ev) = CreateEventW(None, true, false, PCWSTR::null()) else {
            let _ = CloseHandle(h);
            return;
        };
        let mut buf = vec![0u32; 4096];
        let what = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_ATTRIBUTES
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_LAST_WRITE;
        'run: while !stop.load(Relaxed) {
            let mut ov = OVERLAPPED { hEvent: ev, ..Default::default() };
            let _ = ResetEvent(ev);
            if ReadDirectoryChangesW(h, buf.as_mut_ptr() as _, 16384, false, what, None, Some(&mut ov), None).is_err() {
                break;
            }
            let mut n = 0;
            while WaitForSingleObject(ev, 200) == WAIT_TIMEOUT {
                if stop.load(Relaxed) {
                    // The kernel owns `buf` and `ov` until the cancel completes.
                    let _ = CancelIoEx(h, Some(&ov));
                    let _ = GetOverlappedResult(h, &ov, &mut n, true);
                    break 'run;
                }
            }
            if GetOverlappedResult(h, &ov, &mut n, false).is_err() {
                tx.send(Msg::Changed { tab, path: path.clone() });
                break;
            }
            // Let a burst settle, and cap refreshes of busy folders.
            std::thread::sleep(Duration::from_millis(120));
            tx.send(Msg::Changed { tab, path: path.clone() });
            std::thread::sleep(Duration::from_millis(200));
        }
        let _ = CloseHandle(ev);
        let _ = CloseHandle(h);
    });
}

type Indexes = HashMap<char, (Arc<Index>, Instant)>;
static INDEXES: Mutex<Option<Indexes>> = Mutex::new(None);

/// Volume index, at most 30 seconds old.
fn index_for(path: &str) -> Result<(Arc<Index>, String), String> {
    let mut c = path.chars();
    let (Some(d), Some(':')) = (c.next(), c.next()) else { return Err("only local drives can be indexed".into()) };
    let d = d.to_ascii_uppercase();
    let rel = path[2..].trim_matches('\\').to_string();
    let mut g = INDEXES.lock().unwrap();
    let m = g.get_or_insert_default();
    if let Some((ix, at)) = m.get(&d)
        && at.elapsed() < Duration::from_secs(30)
    {
        return Ok((ix.clone(), rel));
    }
    let ix = Arc::new(helper::index(d).map_err(|e| e.to_string())?);
    m.insert(d, (ix.clone(), Instant::now()));
    Ok((ix, rel))
}

fn index_ready(path: &str) -> bool {
    let d = path.chars().next().unwrap_or(' ').to_ascii_uppercase();
    INDEXES
        .try_lock()
        .is_ok_and(|g| g.as_ref().and_then(|m| m.get(&d)).is_some_and(|x| x.1.elapsed() < Duration::from_secs(30)))
}

pub fn search(
    tx: Tx,
    tab: u64,
    generation: u64,
    root: String,
    query: String,
    hidden: bool,
    fast: bool,
    flat: bool,
    cancel: Arc<AtomicBool>,
) {
    std::thread::spawn(move || {
        let start = Instant::now();
        let held = Mutex::new((Listing::default(), Instant::now(), 0usize));
        let sink = |l: Listing| {
            let mut h = held.lock().unwrap();
            h.2 += l.len();
            h.0.append(&l);
            if h.1.elapsed() > Duration::from_millis(120) {
                h.1 = Instant::now();
                let hits = std::mem::take(&mut h.0);
                tx.send(Msg::Hits { tab, generation, hits, done: None });
            }
        };
        let mut how = String::new();
        let mut indexed = false;
        // Building an index takes seconds on a big drive, longer than scanning
        // one folder, so below the top level only use one that is ready.
        let q = crate::query::Query::new(&query);
        let opens = q.reads_files();
        // What Windows knows of the inside of files comes at the same time.
        let within = q.words().filter(|_| !flat && !root.starts_with(r"\\")).map(|_| {
            let (root, query) = (root.clone(), query.clone());
            std::thread::spawn(move || crate::find::inside(&root, &query, hidden))
        });
        if flat && !root.is_empty() {
            if let Ok(l) = engine::list_dir(&root, &cancel, |_| true) {
                let mut o = Listing::default();
                for i in 0..l.len() {
                    let (e, name) = (l.entries[i], l.name(i));
                    let low: Vec<char> = name.to_lowercase().chars().collect();
                    if (hidden || e.attrs & engine::ATTR_HIDDEN == 0) && q.hit(&low, &e, &|| shell::join(&root, &name))
                    {
                        o.push(l.name16(i), e);
                    }
                }
                sink(o);
            }
            indexed = true;
        } else if fast && !opens && !root.is_empty() && (root.len() <= 3 || index_ready(&root)) {
            match index_for(&root) {
                Ok((ix, rel)) => {
                    ix.search(&query, &rel, hidden, &cancel, &sink);
                    indexed = true;
                    how = " using the fast index".into();
                }
                Err(e) => how = format!(" without the fast index: {e}"),
            }
        }
        if fast && !opens && !flat && root.is_empty() {
            // The whole computer: every drive that has an index from it, the
            // others the slower way.
            for d in engine::fixed_drives() {
                let full = |l: Listing| {
                    let mut o = Listing::default();
                    (0..l.len()).for_each(|i| {
                        o.push(
                            &d.encode_utf16().chain([92]).chain(l.name16(i).iter().copied()).collect::<Vec<_>>(),
                            l.entries[i],
                        )
                    });
                    sink(o);
                };
                match index_for(&format!("{d}\\")) {
                    Ok((ix, rel)) => ix.search(&query, &rel, hidden, &cancel, &full),
                    Err(_) => engine::search(&format!("{d}\\"), &query, hidden, &cancel, &full),
                }
            }
            indexed = true;
        }
        if !indexed {
            engine::search(&root, &query, hidden, &cancel, &sink);
        }
        if let Some(l) = within.filter(|_| !cancel.load(Relaxed)).and_then(|t| t.join().ok()) {
            sink(l);
        }
        if cancel.load(Relaxed) {
            return;
        }
        let h = held.into_inner().unwrap();
        tx.send(Msg::Hits {
            tab,
            generation,
            hits: h.0,
            done: Some(format!("{} found in {:.2} s{how}", h.2, start.elapsed().as_secs_f32())),
        });
    });
}

pub fn sizes(tx: Tx, tab: u64, dir: String) {
    std::thread::spawn(move || {
        let result = index_for(&dir).map(|(ix, rel)| ix.child_sizes(&rel));
        tx.send(Msg::Sizes { tab, dir, result });
    });
}

pub fn operate(tx: Tx, theme: crate::gfx::Theme, op: Op, kind: OpKind, rename: bool, dir: String) {
    std::thread::spawn(move || {
        shell::com_init();
        let done = crate::files::perform(Some(crate::jobs::Look { owner: tx.hwnd().0 as isize, theme }), op);
        tx.send(Msg::OpDone { done, kind, rename, dir });
    });
}

pub fn pin(tx: Tx, tab: u64, dir: String, paths: Vec<String>, keep: bool) {
    std::thread::spawn(move || {
        let error = paths.iter().filter_map(|p| crate::cloud::set_pinned(p, keep).err()).next();
        if error.is_some() {
            tx.send(Msg::OpDone {
                done: OpDone { undo: vec![], created: vec![], error },
                kind: OpKind::Do,
                rename: false,
                dir: dir.clone(),
            });
        }
        tx.send(Msg::Changed { tab, path: dir });
    });
}

pub fn preview(tx: Tx, token: u64, mut path: String, dir: bool, hidden: bool, px: (u32, u32)) {
    std::thread::spawn(move || {
        if archive::looks(&path)
            && let Some((zip, at)) = archive::inside(&path)
        {
            if let Ok(Some((l, _))) = archive::list(&zip, &at) {
                return tx.send(Msg::Preview { token, path, what: preview::listed(l, true) });
            }
            match archive::copy_of(&path, 256 << 20) {
                Ok(Some(p)) => path = p,
                Ok(None) => {
                    return tx.send(Msg::Preview {
                        token,
                        path,
                        what: Preview::Note("Open this file to give its password.".into()),
                    });
                }
                Err(e) => {
                    return tx.send(Msg::Preview { token, path, what: Preview::Note(e.message().trim().to_string()) });
                }
            }
        }
        if !dir && path.to_lowercase().ends_with(".pdf") {
            unsafe {
                use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            match crate::pdf::open(&path) {
                Ok((pages, book)) => {
                    tx.send(Msg::Preview { token, path, what: Preview::Pages(pages) });
                    return book.serve(|page, image| tx.send(Msg::Page { token, page, image }));
                }
                Err(Some(note)) => return tx.send(Msg::Preview { token, path, what: Preview::Note(note) }),
                Err(None) => {}
            }
        }
        shell::com_init();
        let what = preview::make(&path, dir, hidden, px);
        tx.send(Msg::Preview { token, path, what });
    });
}

pub fn facts(tx: Tx, path: String, fast: bool) {
    std::thread::spawn(move || {
        shell::com_init();
        let v = crate::info::facts(&path, fast).unwrap_or_default();
        tx.send(Msg::Facts(path, v));
    });
}

/// Follow SwiftDrive's state: every second while `near` is set, as a synced
/// folder is on screen, otherwise only now and then for the mark in the tree.
pub fn follow_drive(tx: Tx, near: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let (mut f, mut last) = (crate::drive::Follower::default(), None);
        loop {
            let now = f.look();
            if last.as_ref() != Some(&now) {
                last = Some(now.clone());
                tx.send(Msg::Drive(now.map(Box::new)));
            }
            for _ in 0..10 {
                std::thread::sleep(Duration::from_secs(1));
                if near.load(Relaxed) {
                    break;
                }
            }
        }
    });
}

pub fn tell_drive(tx: Tx, what: crate::drive::Ask) {
    std::thread::spawn(move || {
        if let Err(e) = crate::drive::tell(what) {
            tx.send(Msg::Note(e));
        }
    });
}

pub fn address(tx: Tx, path: String, web: bool) {
    std::thread::spawn(move || tx.send(Msg::Address { web, result: crate::drive::address(&path, web) }));
}

/// Preview an online-only file without downloading it.
pub fn online_preview(tx: Tx, token: u64, path: String, px: (u32, u32)) {
    std::thread::spawn(move || {
        shell::com_init();
        let what = match crate::drive::thumbnail(&path).ok().and_then(|p| preview::picture(&p, px).ok()) {
            Some((image, ..)) => Preview::Picture { image, w: 0, h: 0 },
            None => Preview::Note(ONLINE_ONLY.into()),
        };
        tx.send(Msg::Preview { token, path, what });
    });
}
pub const ONLINE_ONLY: &str = "This file is online-only. Open it to download it.";

/// Something that makes a new item: a shortcut, an archive, an unpacked folder.
pub fn make(tx: Tx, dir: String, rename: bool, f: impl FnOnce() -> windows_core::Result<Vec<String>> + Send + 'static) {
    std::thread::spawn(move || {
        shell::com_init();
        let (created, error) = match f() {
            Ok(v) => (v, None),
            Err(e) => (vec![], Some(e)),
        };
        let undo = created.iter().map(|at| shell::Undo::Remove { at: at.clone() }).collect();
        tx.send(Msg::OpDone { done: OpDone { undo, created, error }, kind: OpKind::Do, rename, dir });
    });
}

/// Take folders off Home, then show what is left.
pub fn unpin(tx: Tx, paths: Vec<String>) {
    std::thread::spawn(move || {
        shell::com_init();
        let error = paths.iter().filter_map(|p| shell::unpin(p).err()).next().map(|e| e.message().trim().to_string());
        tx.send(Msg::Unpinned(error));
        nav(tx, "pins".into(), (false, false));
    });
}

/// Sub-folders for the navigation tree. `under` may be "pins" for Quick access.
/// Say when folders come or go in one of these, until `stop` is set.
pub fn watch_tree(tx: Tx, paths: Vec<String>, stop: Arc<AtomicBool>) {
    use windows::Win32::System::Threading::WaitForMultipleObjects;
    std::thread::spawn(move || unsafe {
        let (mut hs, mut ps) = (vec![], vec![]);
        for p in paths.into_iter().take(60) {
            let w = engine::extended(&p);
            if let Ok(h) = FindFirstChangeNotificationW(
                PCWSTR(w.as_ptr()),
                false,
                FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_ATTRIBUTES,
            ) {
                hs.push(h);
                ps.push(p);
            }
        }
        while !stop.load(Relaxed) && !hs.is_empty() {
            let r = WaitForMultipleObjects(&hs, false, 300);
            if r == WAIT_TIMEOUT {
                continue;
            }
            let i = r.0 as usize;
            if i >= hs.len() {
                break;
            }
            std::thread::sleep(Duration::from_millis(150)); // more may follow
            if FindNextChangeNotification(hs[i]).is_err() {
                let _ = FindCloseChangeNotification(hs.remove(i));
                ps.remove(i);
                continue;
            }
            tx.send(Msg::TreeChanged(ps[i].clone()));
        }
        hs.into_iter().for_each(|h| drop(FindCloseChangeNotification(h)));
    });
}
pub fn tip(tx: Tx, path: String) {
    std::thread::spawn(move || {
        shell::com_init();
        if let Some(text) = shell::info_tip(&path) {
            tx.send(Msg::Tip { path, text });
        }
    });
}
/// `hidden`: hidden folders too, and protected ones of the system.
pub fn nav(tx: Tx, under: String, hidden: (bool, bool)) {
    std::thread::spawn(move || {
        let items = if under == "pins" || !Loc::new(&under).fs {
            shell::com_init();
            let src = if under == "pins" { crate::model::HOME } else { &under };
            let mut out: Vec<NavItem> = vec![];
            let _ = Pidl::parse(src).and_then(|p| {
                shell::each_virtual(&p, &[], &mut |n, _, v| {
                    let zip = v.parse.to_lowercase().ends_with(".zip");
                    if v.folder && !zip && (under != "pins" || v.is_fs) {
                        out.push(NavItem { label: String::from_utf16_lossy(n), path: v.parse });
                        if under == crate::model::NETWORK {
                            // Computers turn up over half a minute.
                            tx.send(Msg::Nav { under: under.clone(), items: out.clone(), more: true });
                        }
                    }
                    true
                })
            });
            out
        } else {
            let Ok(l) = engine::list_dir(&under, &AtomicBool::new(false), |_| true) else {
                return tx.send(Msg::Nav { under, items: vec![], more: false });
            };
            let mut idx: Vec<u32> = (0..l.len() as u32)
                .filter(|&i| {
                    let a = l.entries[i as usize].attrs;
                    a & engine::ATTR_DIR != 0
                        && (a & engine::ATTR_HIDDEN == 0 || hidden.0 && (a & engine::ATTR_SYSTEM == 0 || hidden.1))
                })
                .collect();
            engine::sort(&l, &mut idx, engine::SortBy::Name, false, &|_| 0, false);
            idx.iter()
                .map(|&i| NavItem { label: l.name(i as usize), path: shell::join(&under, &l.name(i as usize)) })
                .collect()
        };
        tx.send(Msg::Nav { under, items, more: false });
    });
}

pub fn device_page(tx: Tx, path: String) {
    std::thread::spawn(move || {
        shell::com_init();
        let page = crate::info::device_page(&path);
        tx.send(Msg::Device { path, page });
    });
}

pub fn net_visible(tx: Tx) {
    std::thread::spawn(move || {
        shell::com_init();
        if let Ok(v) = shell::net_visible() {
            tx.send(Msg::NetVisible(v));
        }
    });
}

/// Read extra columns for these files, a batch at a time. Each is a name, and
/// whether opening the file would download it.
pub fn props(tx: Tx, tab: u64, dir: String, names: Vec<(String, bool)>, cols: Vec<u8>, cancel: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let next = std::sync::atomic::AtomicUsize::new(0);
        const STEP: usize = 16;
        let n = std::thread::available_parallelism().map_or(2, |c| c.get()).min(4);
        std::thread::scope(|s| {
            for _ in 0..n {
                s.spawn(|| {
                    shell::com_init();
                    loop {
                        let a = next.fetch_add(STEP, Relaxed);
                        if a >= names.len() || cancel.load(Relaxed) {
                            return;
                        }
                        let at = |n: &str| if dir.starts_with("::") { n.to_string() } else { shell::join(&dir, n) };
                        let items = names[a..(a + STEP).min(names.len())]
                            .iter()
                            .map(|(n, fast)| (n.clone(), crate::columns::of_file(&at(n), &cols, *fast)))
                            .collect();
                        tx.send(Msg::Props { tab, dir: dir.clone(), items, last: false });
                    }
                });
            }
        });
        tx.send(Msg::Props { tab, dir: dir.clone(), items: vec![], last: true });
    });
}

pub enum Job {
    /// `cloud`: when nothing is at hand, SwiftDrive may have a picture.
    Image {
        key: String,
        path: String,
        size: i32,
        thumb: bool,
        cached_only: bool,
        cloud: bool,
    },
    FolderState {
        dir: String,
        name: String,
    },
    /// A picture of an online-only file, from SwiftDrive.
    Online {
        key: String,
        path: String,
        size: i32,
    },
}

/// Icon, thumbnail and folder-status workers. Newest request first, so what is
/// on screen now beats what was scrolled past.
#[derive(Clone)]
pub struct Pool(Arc<(Mutex<Queue>, Condvar)>);
#[derive(Default)]
struct Queue {
    jobs: Vec<Job>,
    /// A worker is waiting for a share, or for SwiftDrive. Only one may be for
    /// each, or a dead share would tie up every worker and local icons would
    /// stop appearing.
    busy: [bool; 2],
}
impl Queue {
    /// The next job, and which of the two it keeps waiting.
    fn next(&mut self) -> Option<(Job, Option<usize>)> {
        let lane = |j: &Job| match j {
            Job::Online { .. } => Some(1),
            Job::Image { path, .. } if path.starts_with(r"\\") => Some(0),
            _ => None,
        };
        let i = self.jobs.iter().rposition(|j| lane(j).is_none_or(|l| !self.busy[l]))?;
        let j = self.jobs.remove(i);
        let l = lane(&j);
        if let Some(l) = l {
            self.busy[l] = true;
        }
        Some((j, l))
    }
}
impl Pool {
    pub fn new(tx: Tx) -> Pool {
        let q = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
        for _ in 0..4 {
            let (q, tx) = (q.clone(), tx.clone());
            std::thread::spawn(move || {
                shell::com_init();
                loop {
                    let (job, lane) = {
                        let mut g = q.0.lock().unwrap();
                        loop {
                            if let Some(j) = g.next() {
                                break j;
                            }
                            g = q.1.wait(g).unwrap();
                        }
                    };
                    match job {
                        Job::Online { key, path, size } => {
                            let image = crate::drive::thumbnail(&path)
                                .ok()
                                .and_then(|p| preview::picture(&p, (size as u32, size as u32)).ok())
                                .map(|x| x.0);
                            tx.send(Msg::Image { key, image });
                        }
                        Job::Image { key, path, size, thumb, cached_only, cloud } => {
                            // A wallpaper of Wallpaper Engine has a picture of its own.
                            if let Some(d) = path.strip_prefix('*') {
                                let image = crate::wallengine::preview(d)
                                    .and_then(|p| preview::picture(&p, (size as u32, size as u32)).ok())
                                    .map(|x| x.0);
                                tx.send(Msg::Image { key, image });
                                if let Some(l) = lane {
                                    q.0.lock().unwrap().busy[l] = false;
                                    q.1.notify_one();
                                }
                                continue;
                            }
                            let image = match path.strip_prefix('?') {
                                Some(ext) => shell::pretend(ext),
                                None => shell::Pidl::parse(&path),
                            }
                            .and_then(|p| p.item())
                            .ok()
                            .and_then(|i| shell::image(&i, size, thumb, cached_only));
                            if image.is_none() && cloud {
                                let mut g = q.0.lock().unwrap();
                                // At the back: what is on this PC goes first.
                                let at = g.jobs.iter().take_while(|j| matches!(j, Job::Online { .. })).count();
                                g.jobs.insert(at, Job::Online { key, path, size });
                                if let Some(l) = lane {
                                    g.busy[l] = false;
                                }
                                // Those scrolled past longest ago are not worth asking for.
                                let gone = if at >= 60 { Some(g.jobs.remove(0)) } else { None };
                                drop(g);
                                if let Some(Job::Online { key, .. }) = gone {
                                    tx.send(Msg::Image { key, image: None });
                                }
                                q.1.notify_one();
                                continue;
                            }
                            tx.send(Msg::Image { key, image });
                        }
                        Job::FolderState { dir, name } => {
                            let state = crate::cloud::folder_state(&shell::join(&dir, &name));
                            tx.send(Msg::FolderState { dir, name, state });
                        }
                    }
                    if let Some(l) = lane {
                        q.0.lock().unwrap().busy[l] = false;
                        q.1.notify_one();
                    }
                }
            });
        }
        Pool(q)
    }
    pub fn push(&self, j: Job) {
        self.0.0.lock().unwrap().jobs.push(j);
        self.0.1.notify_one();
    }
}
