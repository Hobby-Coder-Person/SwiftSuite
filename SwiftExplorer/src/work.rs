//! Background work. The UI thread never touches a disk or a shell extension to
//! draw: everything here reports back through `Msg`.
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
}
#[derive(Clone, Debug)]
pub struct NavItem {
    pub label: String,
    pub path: String,
}
#[derive(Clone, Copy, PartialEq)]
pub enum OpKind {
    Do,
    Undo,
    Redo,
}

pub enum Msg {
    Loaded { tab: u64, generation: u64, result: Result<Loaded, String> },
    /// The address turned out to be a file: open it.
    IsFile { tab: u64, generation: u64, path: String },
    Hits { tab: u64, generation: u64, hits: Listing, done: Option<String> },
    Changed { tab: u64, path: String },
    Image { key: String, image: Option<Image> },
    FolderState { dir: String, name: String, state: CloudState },
    Preview { token: u64, path: String, what: Preview },
    /// What SwiftDrive is doing; None when it is not running.
    Drive(Option<crate::drive::Status>),
    /// An address SwiftDrive was asked for; `web` means open it, else copy it.
    Address { web: bool, result: Result<String, String> },
    /// An error from a background job, for the status bar.
    Note(String),
    Sizes { tab: u64, dir: String, result: Result<HashMap<String, u64>, String> },
    Nav { under: String, items: Vec<NavItem> },
    OpDone { done: OpDone, kind: OpKind, rename: bool, dir: String },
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

fn reason(e: &windows_core::Error) -> String {
    match WIN32_ERROR(e.code().0 as u32 & 0xffff) {
        ERROR_ACCESS_DENIED => "You don't have permission to open this folder.".into(),
        ERROR_PATH_NOT_FOUND | ERROR_FILE_NOT_FOUND | ERROR_INVALID_NAME => "This location can't be found. It may have been moved or deleted.".into(),
        ERROR_NOT_READY => "There is no disk in this drive.".into(),
        _ => e.message().trim().to_string(),
    }
}

pub fn load(tx: Tx, tab: u64, generation: u64, loc: Loc, cancel: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let send = |result| tx.send(Msg::Loaded { tab, generation, result });
        if loc.fs {
            let start = Instant::now();
            let mut last = start;
            let r = engine::list_dir(&loc.path, &cancel, |l| {
                // Show slow folders while they are still arriving.
                if start.elapsed() > Duration::from_millis(150) && last.elapsed() > Duration::from_millis(400) {
                    last = Instant::now();
                    send(Ok(Loaded { list: l.clone(), virt: vec![], sync: false, fs: true, partial: true }));
                }
                true
            });
            match r {
                Ok(list) => {
                    let sync = crate::cloud::in_sync_root(&loc.path);
                    return send(Ok(Loaded { list, virt: vec![], sync, fs: true, partial: false }));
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
        let r = Pidl::parse(&loc.path).and_then(|p| {
            use windows::Win32::System::SystemServices::SFGAO_FOLDER;
            let folder = unsafe { p.item()?.GetAttributes(SFGAO_FOLDER) }.is_ok_and(|a| a.contains(SFGAO_FOLDER));
            if folder { shell::list_virtual(&p).map(Some) } else { Ok(None) }
        });
        if cancel.load(Relaxed) {
            return;
        }
        match r {
            Ok(Some((list, virt))) => send(Ok(Loaded { list, virt, sync: false, fs: false, partial: false })),
            Ok(None) => tx.send(Msg::IsFile { tab, generation, path: loc.path }),
            Err(e) => send(Err(reason(&e))),
        }
    });
}

/// Tell the tab when its folder changes, until `stop` is set.
pub fn watch(tx: Tx, tab: u64, path: String, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || unsafe {
        let w = engine::extended(&if path.ends_with(':') { format!("{path}\\") } else { path.clone() });
        let Ok(h) = CreateFileW(PCWSTR(w.as_ptr()), FILE_LIST_DIRECTORY.0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED, None) else { return };
        let Ok(ev) = CreateEventW(None, true, false, PCWSTR::null()) else {
            let _ = CloseHandle(h);
            return;
        };
        let mut buf = vec![0u32; 4096];
        let what = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_ATTRIBUTES | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE;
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
    INDEXES.try_lock().is_ok_and(|g| g.as_ref().and_then(|m| m.get(&d)).is_some_and(|x| x.1.elapsed() < Duration::from_secs(30)))
}

pub fn search(tx: Tx, tab: u64, generation: u64, root: String, query: String, hidden: bool, fast: bool, cancel: Arc<AtomicBool>) {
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
        if fast && (root.len() <= 3 || index_ready(&root)) {
            match index_for(&root) {
                Ok((ix, rel)) => {
                    ix.search(&query, &rel, hidden, &cancel, &sink);
                    indexed = true;
                    how = " using the fast index".into();
                }
                Err(e) => how = format!(" without the fast index: {e}"),
            }
        }
        if !indexed {
            engine::search(&root, &query, hidden, &cancel, &sink);
        }
        if cancel.load(Relaxed) {
            return;
        }
        let h = held.into_inner().unwrap();
        tx.send(Msg::Hits { tab, generation, hits: h.0, done: Some(format!("{} found in {:.2} s{how}", h.2, start.elapsed().as_secs_f32())) });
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
            tx.send(Msg::OpDone { done: OpDone { undo: vec![], created: vec![], error }, kind: OpKind::Do, rename: false, dir: dir.clone() });
        }
        tx.send(Msg::Changed { tab, path: dir });
    });
}

pub fn preview(tx: Tx, token: u64, path: String, dir: bool, hidden: bool, px: (u32, u32)) {
    std::thread::spawn(move || {
        shell::com_init();
        let what = preview::make(&path, dir, hidden, px);
        tx.send(Msg::Preview { token, path, what });
    });
}

/// Follow SwiftDrive's state for as long as `want` stays set.
pub fn follow_drive(tx: Tx, want: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let mut last = None;
        while want.load(Relaxed) {
            let now = crate::drive::status();
            if last.as_ref() != Some(&now) {
                last = Some(now.clone());
                tx.send(Msg::Drive(now));
            }
            std::thread::sleep(Duration::from_secs(1));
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

/// Sub-folders for the navigation tree. `under` may be "pins" for Quick access.
pub fn nav(tx: Tx, under: String) {
    std::thread::spawn(move || {
        let items = if under == "pins" || under.starts_with("::") {
            shell::com_init();
            let src = if under == "pins" { crate::model::HOME } else { &under };
            let mut v: Vec<NavItem> = match Pidl::parse(src).and_then(|p| shell::list_virtual(&p)) {
                Ok((l, v)) => v.into_iter().enumerate().filter(|(_, v)| v.folder && (under != "pins" || v.is_fs)).map(|(i, v)| NavItem { label: l.name(i), path: v.parse }).collect(),
                Err(_) => vec![],
            };
            if under == crate::model::THIS_PC {
                v.retain(|i| i.path.len() == 3);
            }
            v
        } else {
            let Ok(l) = engine::list_dir(&under, &AtomicBool::new(false), |_| true) else { return tx.send(Msg::Nav { under, items: vec![] }) };
            let mut idx: Vec<u32> = (0..l.len() as u32).filter(|&i| {
                let a = l.entries[i as usize].attrs;
                a & engine::ATTR_DIR != 0 && a & engine::ATTR_HIDDEN == 0
            }).collect();
            engine::sort(&l, &mut idx, engine::SortBy::Name, false, &|_| 0, false);
            idx.iter().map(|&i| NavItem { label: l.name(i as usize), path: shell::join(&under, &l.name(i as usize)) }).collect()
        };
        tx.send(Msg::Nav { under, items });
    });
}

pub enum Job {
    Image { key: String, path: String, size: i32, thumb: bool, cached_only: bool },
    FolderState { dir: String, name: String },
}

/// Icon, thumbnail and folder-status workers. Newest request first, so what is
/// on screen now beats what was scrolled past.
#[derive(Clone)]
pub struct Pool(Arc<(Mutex<Queue>, Condvar)>);
#[derive(Default)]
struct Queue {
    jobs: Vec<Job>,
    /// A worker is on a network path. Only one may be, or a dead share would
    /// tie up every worker and local icons would stop appearing.
    net: bool,
}
impl Queue {
    fn next(&mut self) -> Option<(Job, bool)> {
        let remote = |j: &Job| matches!(j, Job::Image { path, .. } if path.starts_with(r"\\"));
        let i = self.jobs.iter().rposition(|j| !self.net || !remote(j))?;
        let j = self.jobs.remove(i);
        let r = remote(&j);
        self.net |= r;
        Some((j, r))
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
                    let (job, remote) = {
                        let mut g = q.0.lock().unwrap();
                        loop {
                            if let Some(j) = g.next() {
                                break j;
                            }
                            g = q.1.wait(g).unwrap();
                        }
                    };
                    match job {
                        Job::Image { key, path, size, thumb, cached_only } => {
                            let image = shell::Pidl::parse(&path).and_then(|p| p.item()).ok().and_then(|i| shell::image(&i, size, thumb, cached_only));
                            tx.send(Msg::Image { key, image });
                        }
                        Job::FolderState { dir, name } => {
                            let state = crate::cloud::folder_state(&shell::join(&dir, &name));
                            tx.send(Msg::FolderState { dir, name, state });
                        }
                    }
                    if remote {
                        q.0.lock().unwrap().net = false;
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
