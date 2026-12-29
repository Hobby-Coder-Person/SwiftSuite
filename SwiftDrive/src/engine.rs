//! The sync engine. One thread owns the database and takes every decision;
//! network and disk work goes to a pool. Nothing is decided from the *kind* of a
//! change, only from comparing disk, database and cloud, so events may be late,
//! doubled or missing without harm.
use crate::cf::{self, Stat};
use crate::db::{Db, Item, LOCAL, NEW, STALE};
use crate::graph::{Error, FRAGMENT, Graph, Move, Page, Remote, Res, SIMPLE_MAX, Target};
use crate::hash::{self, QuickXor};
use crate::{hydrate, log, rules, time, trace, watch};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Known from the cloud, but its place on disk is taken for the moment.
const STUCK: i64 = 3;

#[derive(Clone)]
pub struct Config {
    pub root: PathBuf,
    pub poll: Duration,
    /// How long a file must be left alone before it is looked at.
    pub settle: Duration,
    /// Never change anything in the cloud.
    pub readonly: bool,
    /// Change nothing in the cloud outside this folder (a path below the root).
    pub only: Option<String>,
    /// Ask before deleting this many items from the cloud.
    pub mass_delete: usize,
    /// Files the cloud deleted go to the Recycle Bin.
    pub recycle: bool,
    pub workers: usize,
}
impl Config {
    pub fn new(root: impl Into<PathBuf>) -> Config {
        Config {
            root: root.into(),
            poll: Duration::from_secs(15),
            settle: Duration::from_millis(700),
            readonly: false,
            only: None,
            mass_delete: 200,
            recycle: true,
            workers: 16,
        }
    }
}

/// Uploads above this take long enough to stand in the way of others.
const LARGE: i64 = 4 << 20;
/// The next job: short work first, so that it never waits for hours behind uploads. Jobs do not
/// depend on each other's order; what does is only queued when its turn has come. Then half of the
/// workers send large files, which fill the line, and the others small ones and new folders, which
/// mostly wait for answers. Without small ones, large ones still leave a quarter of the workers free.
fn next(q: &VecDeque<Job>, paused: bool, large: usize, workers: usize) -> Option<usize> {
    let mut small = None;
    let mut big = None;
    for (i, j) in q.iter().enumerate() {
        if paused && j.outbound() {
            continue;
        }
        if !matches!(j, Job::Upload { .. } | Job::Mkdir { .. }) {
            return Some(i);
        }
        if j.large() { big = big.or(Some(i)) } else { small = small.or(Some(i)) }
    }
    let most = if small.is_some() { workers / 2 } else { workers - workers / 4 }.max(1);
    match (small, big) {
        (Some(s), Some(b)) => Some(if large < most { b } else { s }),
        (None, Some(b)) => (large < most).then_some(b),
        (s, None) => s,
    }
}
#[derive(Clone, Debug)]
enum Job {
    Mkdir {
        rel: String,
        parent: String,
        name: String,
    },
    Upload {
        rel: String,
        fid: i64,
        size: i64,
        parent: String,
        name: String,
        base: Option<Item>,
        resume: Option<String>,
    },
    Move {
        rel: String,
        item: Item,
        parent: String,
        name: String,
        replace: Option<String>,
    },
    Delete {
        rel: String,
        item: Item,
    },
    Hydrate {
        rel: String,
    },
    Dehydrate {
        rel: String,
    },
    /// An online-only file we know nothing about: does the cloud still have it?
    Gone {
        rel: String,
        id: String,
    },
    /// Ask for the present state of an item whose last change could not be applied.
    Again {
        rel: String,
        id: String,
    },
    /// Is the local file the same as the cloud's?
    Adopt {
        rel: String,
        item: Item,
    },
}
impl Job {
    fn rel(&self) -> &str {
        match self {
            Job::Mkdir { rel, .. }
            | Job::Upload { rel, .. }
            | Job::Move { rel, .. }
            | Job::Delete { rel, .. }
            | Job::Hydrate { rel }
            | Job::Dehydrate { rel }
            | Job::Adopt { rel, .. }
            | Job::Gone { rel, .. }
            | Job::Again { rel, .. } => rel,
        }
    }
    fn large(&self) -> bool {
        matches!(self, Job::Upload { size, .. } if *size > LARGE)
    }
    fn outbound(&self) -> bool {
        matches!(self, Job::Mkdir { .. } | Job::Upload { .. } | Job::Move { .. } | Job::Delete { .. })
    }
}
enum Out {
    /// The item as the cloud has it now, and whether the local file could be marked in sync.
    Item(Box<Remote>, bool),
    Same,
    Differs,
    Unit,
}

pub enum Cmd {
    Sync,
    ConfirmDeletes,
    RestoreDeletes,
    /// Cloud ID and state of a local path.
    Find(PathBuf),
    /// The same for a file whose content is about to be changed in the cloud, or
    /// "no" and the reason, tab-separated.
    Change(PathBuf),
    /// Things not finished: queued, running, held.
    Busy,
    Quit,
}

enum Msg {
    Local(Option<Vec<String>>),
    Scanned(Vec<String>, bool),
    Page(Page),
    Gone,
    PollFailed(Error),
    Session { rel: String, url: String, size: i64, mtime: i64 },
    Done(Job, Res<Out>),
    Cmd(Cmd, Sender<String>),
}

#[derive(Default, Clone)]
pub struct Status {
    pub ready: bool,
    pub items: i64,
    pub queued: usize,
    pub running: usize,
    pub held: usize,
    pub error: String,
    pub problems: BTreeMap<String, String>,
    pub activity: VecDeque<(i64, &'static str, String)>,
}

pub struct Shared {
    pub cfg: Config,
    pub graph: Arc<Graph>,
    pub status: Mutex<Status>,
    pub paused: AtomicBool,
    pub stop: AtomicBool,
    pub hydrator: Arc<hydrate::Hydrator>,
    jobs: Mutex<VecDeque<Job>>,
    jobs_wake: Condvar,
    /// Large uploads under way.
    large: AtomicUsize,
    poll_now: Mutex<bool>,
    poll_wake: Condvar,
    /// Pages fetched and not applied yet.
    pages: AtomicUsize,
    /// Numbers about the uploads, for showing.
    pub copy: crate::copy::Copy,
}
impl Shared {
    pub fn pause(&self, on: bool) {
        self.paused.store(on, Relaxed);
        self.jobs_wake.notify_all();
        self.poke();
    }
    /// Look for changes in the cloud now.
    pub fn poke(&self) {
        *self.poll_now.lock().unwrap() = true;
        self.poll_wake.notify_all();
    }
    fn act(&self, what: &'static str, rel: &str) {
        log(format!("{what} {rel}"));
        let mut s = self.status.lock().unwrap();
        // One file can arrive in several pieces.
        let lately = time::now() - 60 * 10_000_000;
        if what == "Downloaded" && s.activity.iter().take_while(|a| a.0 > lately).any(|a| a.1 == what && a.2 == rel) {
            return;
        }
        s.activity.push_front((time::now(), what, rel.into()));
        s.activity.truncate(100);
    }
}

pub struct Handle {
    pub shared: Arc<Shared>,
    tx: Sender<Msg>,
    thread: Option<std::thread::JoinHandle<()>>,
    conn: Option<hydrate::Connection>,
}
impl Handle {
    pub fn ask(&self, c: Cmd) -> String {
        ask(&self.tx, c)
    }
    pub fn asker(&self) -> impl Fn(Cmd) -> String + Send + Sync + Clone + use<> {
        let tx = self.tx.clone();
        move |c| ask(&tx, c)
    }
}
fn ask(tx: &Sender<Msg>, c: Cmd) -> String {
    let (a, b) = channel();
    let _ = tx.send(Msg::Cmd(c, a));
    b.recv().unwrap_or_default()
}
impl Drop for Handle {
    fn drop(&mut self) {
        self.shared.stop.store(true, Relaxed);
        self.ask(Cmd::Quit);
        self.shared.jobs_wake.notify_all();
        self.shared.poke();
        self.conn.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn start(cfg: Config, graph: Arc<Graph>, dbfile: &Path) -> Result<Handle, String> {
    let e = |e: &dyn std::fmt::Display| e.to_string();
    cf::expose_placeholders();
    std::fs::create_dir_all(&cfg.root).map_err(|x| e(&x))?;
    let mut cfg = cfg;
    let real = std::fs::canonicalize(&cfg.root).map_err(|x| e(&x))?;
    cfg.root = real.to_string_lossy().trim_start_matches(r"\\?\").into();
    let owner = cf::provider(&cfg.root);
    if let Some(p) = owner.as_deref().filter(|p| !p.is_empty() && *p != "SwiftDrive") {
        return Err(format!("{} already belongs to {p}", cfg.root.display()));
    }
    let db = Db::open(dbfile).map_err(|x| e(&x))?;
    let rootpath = cfg.root.to_string_lossy().to_lowercase();
    // Windows can refuse a registration halfway, which leaves one without a name. It is ours to
    // mend only if this folder is the one we sync.
    if owner.as_deref() == Some("") && db.meta("root_path").as_deref() != Some(&rootpath) {
        return Err(format!("{} already belongs to an unknown sync program", cfg.root.display()));
    }
    match db.meta("root_path") {
        // A database for another folder would make every file look deleted.
        Some(p) if p != rootpath => return Err(format!("the database {} is for {p}", dbfile.display())),
        _ => db.set_meta("root_path", &rootpath).map_err(|x| e(&x))?,
    }
    cf::register(&cfg.root).map_err(|x| {
        let hint =
            if x.kind() == std::io::ErrorKind::PermissionDenied { ". Restarting Windows can clear this" } else { "" };
        format!("could not register the folder with Windows: {x}{hint}")
    })?;
    let (conn, hydrator) =
        hydrate::connect(&cfg.root, graph.clone(), Db::open(dbfile).map_err(|x| e(&x))?).map_err(|x| e(&x))?;
    let shared = Arc::new(Shared {
        graph,
        hydrator,
        status: Default::default(),
        paused: AtomicBool::new(false),
        stop: AtomicBool::new(false),
        jobs: Default::default(),
        jobs_wake: Condvar::new(),
        large: AtomicUsize::new(0),
        poll_now: Mutex::new(false),
        poll_wake: Condvar::new(),
        pages: AtomicUsize::new(0),
        copy: Default::default(),
        cfg,
    });
    let weak = Arc::downgrade(&shared);
    let _ = shared.hydrator.arrived.set(Box::new(move |rel| {
        if let Some(s) = weak.upgrade() {
            s.act("Downloaded", rel)
        }
    }));
    let (tx, rx) = channel();
    for _ in 0..shared.cfg.workers {
        let (s, tx) = (shared.clone(), tx.clone());
        std::thread::spawn(move || worker(&s, &tx));
    }
    let (s, t) = (shared.clone(), tx.clone());
    std::thread::spawn(move || {
        let r = watch::run(&s.cfg.root, || (), |v| drop(t.send(Msg::Local(v))));
        log(format!("watching stopped: {r:?}"));
        s.status.lock().unwrap().error = "The synced folder is not available".into();
    });
    if !shared.cfg.readonly {
        let (s, file) = (shared.clone(), dbfile.to_owned());
        std::thread::spawn(move || {
            crate::copy::run(&s.copy, &s.graph, &s.stop, s.cfg.root.clone(), file, s.cfg.only.clone())
        });
    }
    let (s, t, link) = (shared.clone(), tx.clone(), db.meta("link"));
    std::thread::spawn(move || poller(&s, &t, link));
    let ready = db.meta("ready").is_some();
    let generation = db.meta("gen").and_then(|g| g.parse().ok()).unwrap_or(0);
    let orphans = db.meta("orphans").and_then(|o| serde_json::from_str(&o).ok()).unwrap_or_default();
    let mut eng = Engine {
        sh: shared.clone(),
        tx: tx.clone(),
        db,
        ready,
        generation,
        due: Default::default(),
        heap: Default::default(),
        busy: Default::default(),
        busy_fid: Default::default(),
        again: Default::default(),
        waiting: Default::default(),
        tries: Default::default(),
        followed: Default::default(),
        deletes: Default::default(),
        delete_at: Instant::now(),
        approved: false,
        held: vec![],
        orphans,
        scanning: false,
        to_scan: vec![],
    };
    let thread = std::thread::spawn(move || eng.run(rx));
    Ok(Handle { shared, tx, thread: Some(thread), conn: Some(conn) })
}

// ---------------------------------------------------------------- cloud changes

fn poller(sh: &Shared, tx: &Sender<Msg>, mut link: Option<String>) {
    let mut wait = Duration::ZERO;
    let mut bad = 0u32;
    loop {
        {
            let mut g = sh.poll_now.lock().unwrap();
            let end = Instant::now() + wait;
            while !*g && Instant::now() < end {
                g = sh.poll_wake.wait_timeout(g, end - Instant::now()).unwrap().0;
            }
            *g = false;
        }
        while sh.paused.load(Relaxed) || sh.pages.load(Relaxed) >= 2 {
            if sh.stop.load(Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(if sh.paused.load(Relaxed) { 200 } else { 2 }));
        }
        if sh.stop.load(Relaxed) {
            return;
        }
        match sh.graph.delta(link.as_deref()) {
            Ok(p) => {
                bad = 0;
                wait = if p.next.is_some() { Duration::ZERO } else { sh.cfg.poll };
                link = p.next.clone().or(p.delta.clone()).or(link);
                sh.pages.fetch_add(1, Relaxed);
                if tx.send(Msg::Page(p)).is_err() {
                    return;
                }
            }
            Err(e) if e.status() == 410 => {
                link = None;
                wait = Duration::ZERO;
                if tx.send(Msg::Gone).is_err() {
                    return;
                }
            }
            Err(e) => {
                bad += 1;
                wait = Duration::from_secs((2 << bad.min(7)).min(300));
                if tx.send(Msg::PollFailed(e)).is_err() {
                    return;
                }
            }
        }
    }
}

// ---------------------------------------------------------------- work

fn worker(sh: &Shared, tx: &Sender<Msg>) {
    loop {
        let job = {
            let mut q = sh.jobs.lock().unwrap();
            loop {
                if sh.stop.load(Relaxed) {
                    return;
                }
                let paused = sh.paused.load(Relaxed);
                match next(&q, paused, sh.large.load(Relaxed), sh.cfg.workers) {
                    Some(i) => {
                        let j = q.remove(i).unwrap();
                        if j.large() {
                            sh.large.fetch_add(1, Relaxed);
                        }
                        break j;
                    }
                    None => q = sh.jobs_wake.wait(q).unwrap(),
                }
            }
        };
        let t = Instant::now();
        let r = perform(sh, tx, &job);
        if job.large() {
            // Under the lock, or a worker that has just found nothing to do would miss it.
            let _q = sh.jobs.lock().unwrap();
            sh.large.fetch_sub(1, Relaxed);
            sh.jobs_wake.notify_one();
        }
        match (&job, &r) {
            (Job::Upload { .. }, Ok(Out::Item(i, _))) => sh.copy.sent(job.rel(), i.size, t.elapsed()),
            (Job::Dehydrate { .. }, Ok(_)) => sh.copy.freed(),
            _ => {}
        }
        if tx.send(Msg::Done(job, r)).is_err() {
            return;
        }
    }
}

fn perform(sh: &Shared, tx: &Sender<Msg>, job: &Job) -> Res<Out> {
    let g = &sh.graph;
    let path = sh.cfg.root.join(job.rel());
    match job {
        Job::Mkdir { parent, name, .. } => {
            let r = match g.mkdir(parent, name) {
                Err(e) if e.status() == 409 => {
                    g.child(parent, name).and_then(|r| if r.folder.is_some() { Ok(r) } else { Err(e) })
                }
                r => r,
            }?;
            let ok = cf::open_meta(&path, true).and_then(|f| cf::convert(&f, &r.id));
            Ok(Out::Item(r.into(), ok.is_ok()))
        }
        Job::Upload { rel, parent, name, base, resume, .. } => {
            match upload(sh, tx, &path, rel, parent, name, base.as_ref(), resume.as_deref()) {
                Err(e) if e.status() == 409 && base.is_none() => same_there(g, &path, rel, parent, name)?.ok_or(e),
                r => r,
            }
        }
        Job::Move { item, parent, name, replace, .. } => {
            if let Some(old) = replace {
                g.delete(old)?
            }
            let r = g.patch(&item.id, serde_json::json!({"name": name, "parentReference": {"id": parent}}))?;
            Ok(Out::Item(r.into(), true))
        }
        Job::Delete { item, .. } => g.delete(&item.id).map(|_| Out::Unit),
        Job::Hydrate { .. } => Ok(cf::hydrate(&path).map(|_| Out::Unit)?),
        Job::Dehydrate { .. } => Ok(cf::dehydrate(&path).map(|_| Out::Unit)?),
        Job::Again { id, .. } => match g.item(id) {
            Err(e) if e.status() == 404 => Ok(Out::Unit),
            r => r.map(|r| Out::Item(r.into(), true)),
        },
        Job::Gone { id, .. } => match g.item(id) {
            Err(e) if e.status() == 404 => {
                let s = cf::stat(&path)?;
                if s.attrs & cf::RECALL == 0 || cf::unsent(&path, &s) {
                    return Err(Error::Local("holds changes, but the rest of it is no longer in the cloud".into()));
                }
                std::fs::remove_file(&path)?;
                Ok(Out::Same)
            }
            Err(e) => Err(e),
            // The list of changes has yet to tell us about it.
            Ok(_) => Err(Error::Http { status: 404, code: "notListedYet".into() }),
        },
        Job::Adopt { item, .. } => {
            let mut f = open_data(&path)?;
            let (u, s) = (cf::usn(&f), cf::stat_file(&f)?);
            if s.size != item.size || item.hash.is_none() || Some(hash_file(&mut f)?.to_vec()) != item.hash {
                return Ok(Out::Differs);
            }
            cf::settle(&f, &s, u, &item.id)?;
            Ok(Out::Same)
        }
    }
}

/// For reading the content; also lets us mark it in sync afterwards through the same handle.
fn open_data(p: &Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().access_mode(0x8000_0000 | 0x100).share_mode(7).custom_flags(0x0800_0000).open(p)
}
fn hash_file(f: &mut File) -> std::io::Result<[u8; 20]> {
    use std::io::Seek;
    let mut h = QuickXor::default();
    let mut b = vec![0; 1 << 20];
    f.rewind()?;
    loop {
        match f.read(&mut b)? {
            0 => break,
            n => h.update(&b[..n]),
        }
    }
    f.rewind()?;
    Ok(h.finish())
}
fn fill(f: &mut File, b: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < b.len() {
        match f.read(&mut b[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

#[allow(clippy::too_many_arguments)]
fn upload(
    sh: &Shared,
    tx: &Sender<Msg>,
    path: &Path,
    rel: &str,
    parent: &str,
    name: &str,
    base: Option<&Item>,
    resume: Option<&str>,
) -> Res<Out> {
    let g = &sh.graph;
    let mut f = open_data(path)?;
    let (usn, st) = (cf::usn(&f), cf::stat_file(&f)?);
    let t = match base {
        Some(b) => Target::Replace { id: &b.id, etag: &b.etag },
        None => Target::New { parent, name },
    };
    let finish = |r: Remote, h: [u8; 20], f: &File| -> Res<Out> {
        if r.hash().is_some_and(|x| x != h) {
            return Err(Error::Net("the uploaded copy does not match".into()));
        }
        // A program may have written while we read. Then the file stays "changed" and is looked at again.
        let ok = cf::settle(f, &st, usn, &r.id).is_ok();
        Ok(Out::Item(r.into(), ok))
    };
    if let Some(b) = base
        && b.size == st.size
        && b.hash.is_some()
        && b.hash.as_deref() == Some(&hash_file(&mut f)?)
    {
        return cf::settle(&f, &st, usn, &b.id).map(|_| Out::Same).map_err(Into::into);
    }
    let shown = g.moving(rel, true, st.size);
    if st.size <= SIMPLE_MAX {
        let mut d = vec![0; st.size as usize];
        let n = fill(&mut f, &mut d)?;
        d.truncate(n);
        let h = hash::of(&d);
        let r = g.upload_small(&t, &d, &shown.1)?;
        if r.hash().is_some_and(|x| x != h) {
            return Err(Error::Net("the uploaded copy does not match".into()));
        }
        // The service dates a file by its arrival; put the real dates back.
        let r = g.patch(&r.id, serde_json::json!({"fileSystemInfo": {"lastModifiedDateTime": time::to_iso(st.mtime), "createdDateTime": time::to_iso(st.ctime)}})).unwrap_or(r);
        return finish(r, h, &f);
    }
    let (mut url, mut pos) = (String::new(), 0);
    if let Some(u) = resume
        && let Ok(p) = g.session_pos(u)
    {
        (url, pos) = (u.into(), p);
    }
    if url.is_empty() {
        url = match g.session(&t, st.mtime, st.ctime) {
            // The service makes an empty file as soon as an upload begins. An address is good for a limited time,
            // and when it has expired before the end, that file stays, and is in the way.
            Err(e) if e.status() == 409 && base.is_none() && resume.is_some() => {
                let left = g.child(parent, name)?;
                if left.file.is_none() || left.size != 0 {
                    return Err(e);
                }
                log(format!("{rel}: its upload expired before the end; starting anew"));
                g.session(&Target::Replace { id: &left.id, etag: &left.e_tag }, st.mtime, st.ctime)?
            }
            r => r?,
        };
        let _ = tx.send(Msg::Session { rel: rel.into(), url: url.clone(), size: st.size, mtime: st.mtime });
    }
    // Our handle keeps a deleted file alive, along with its space on the disk: look after it.
    let (eye, at, root, size) = (f.try_clone()?, path.to_owned(), sh.cfg.root.clone(), st.size);
    *shown.1.over.lock().unwrap() =
        Some(Box::new(move || cf::stat_file(&eye).is_ok_and(|s| s.size != size) || cf::left(&eye, &at, &root)));
    // Somebody may have put something into that file since. It is not to be replaced.
    let free = || base.is_some() || !matches!(g.child(parent, name), Ok(r) if r.size > 0 || r.file.is_none());
    let r = send_parts(sh, &mut f, &url, pos, st.size, &shown.1, &free);
    if matches!(&r, Err(e) if e.status() == 409) {
        let _ = g.end_session(&url);
    }
    if shown.1.ended.load(Relaxed) && r.is_err() {
        *shown.1.over.lock().unwrap() = None;
        drop((f, shown));
        let _ = g.end_session(&url);
        return r.map(|_| Out::Unit);
    }
    let (r, h) = r?;
    finish(r, h, &f)
}

/// The pieces of a large file from `pos` on. Gives the finished item and the hash of what was sent.
/// The name of a new file is taken in the cloud. Mostly the list of changes is about to say by what.
/// But it may be this very file, sent in full before the last answer was lost.
fn same_there(g: &Graph, path: &Path, rel: &str, parent: &str, name: &str) -> Res<Option<Out>> {
    let r = match g.child(parent, name) {
        Ok(r) => r,
        Err(e) => {
            log(format!("{rel}: its name is taken, but asking by what: {e}"));
            return Ok(None);
        }
    };
    let mut f = open_data(path)?;
    let (usn, st) = (cf::usn(&f), cf::stat_file(&f)?);
    let hash = r.hash();
    log(format!(
        "{rel}: its name is taken by a {} of {} bytes, {} a hash, from {}; here it has {} bytes",
        if r.file.is_some() { "file" } else { "folder or something else" },
        r.size,
        if hash.is_some() { "with" } else { "without" },
        r.file_system_info.created_date_time,
        st.size
    ));
    if r.file.is_none() || r.size != st.size || hash.is_none() || hash.as_deref() != Some(&hash_file(&mut f)?) {
        return Ok(None);
    }
    let ok = cf::settle(&f, &st, usn, &r.id).is_ok();
    Ok(Some(Out::Item(r.into(), ok)))
}

/// `free` is asked before the last part, with which the file appears in the cloud.
fn send_parts(
    sh: &Shared,
    f: &mut File,
    url: &str,
    mut pos: i64,
    size: i64,
    to: &Move,
    free: &dyn Fn() -> bool,
) -> Res<(Remote, [u8; 20])> {
    let g = &sh.graph;
    let mut h = QuickXor::default();
    let mut b = vec![0; FRAGMENT];
    // Hash the part that an earlier run already sent.
    while (h.len() as i64) < pos {
        let want = b.len().min((pos - h.len() as i64) as usize);
        let n = fill(f, &mut b[..want])?;
        if n == 0 {
            return Err(Error::Local("the file became shorter".into()));
        }
        h.update(&b[..n]);
    }
    let mut drops = 0;
    loop {
        while sh.paused.load(Relaxed) && !sh.stop.load(Relaxed) && !to.ended() {
            std::thread::sleep(Duration::from_millis(200));
        }
        if sh.stop.load(Relaxed) {
            return Err(Error::Local("stopped".into()));
        }
        let n = fill(f, &mut b)?;
        if n == 0 || pos + n as i64 > size {
            return Err(Error::Local("the file changed while it was read".into()));
        }
        h.update(&b[..n]);
        if pos + n as i64 == size && !free() {
            return Err(Error::Http { status: 409, code: "nameAlreadyExists".into() });
        }
        let mut from = 0;
        loop {
            match g.fragment(url, pos + from as i64, &b[from..n], size, to) {
                Ok(Some(r)) => return Ok((r, h.finish())),
                Ok(None) => break,
                // The fragment may have arrived although its answer was lost: ask.
                Err(e) if drops < 5 && !to.ended.load(Relaxed) && !matches!(e, Error::Auth(_)) && e.status() != 409 => {
                    drops += 1;
                    let p = g.session_pos(url)?;
                    if p < pos || p > pos + n as i64 {
                        return Err(e);
                    }
                    from = (p - pos) as usize;
                    if from == n {
                        break;
                    }
                }
                Err(e) => return Err(e),
            }
        }
        pos += n as i64;
        to.done.store(pos, Relaxed);
    }
}

// ---------------------------------------------------------------- decisions

// These run all the time. `state<>1` looks superfluous, but only with it does SQLite use the
// index of the few unfinished items; without it, it reads the whole table.
const TO_CREATE: &str = "SELECT i.rid,i.id,i.parent,i.name,i.dir,i.size,i.mtime,i.ctime FROM items i JOIN items p ON p.rid=i.parent WHERE i.state=0 AND i.state<>1 AND p.state=1 ORDER BY i.parent LIMIT 20000";
const UNFINISHED: &str = "SELECT rid,state FROM items WHERE state IN (0,2,3) AND state<>1 LIMIT 5000";
#[test]
fn idle_queries_use_the_index() {
    let db = Db::open(Path::new(":memory:")).unwrap();
    for q in [TO_CREATE, UNFINISHED] {
        let plan: Vec<String> =
            db.c.prepare(&format!("EXPLAIN QUERY PLAN {q}"))
                .unwrap()
                .query_map([], |r| r.get(3))
                .unwrap()
                .map(Result::unwrap)
                .collect();
        assert!(plan[0].contains("by_state") && !plan.iter().any(|p| p.starts_with("SCAN")), "{plan:?}");
    }
}

#[test]
fn large_uploads_leave_room() {
    let up = |size| Job::Upload {
        rel: "a".into(),
        fid: 1,
        size,
        parent: String::new(),
        name: String::new(),
        base: None,
        resume: None,
    };
    let q = |v: Vec<Job>| VecDeque::from(v);
    let big = LARGE + 1;
    assert_eq!(
        next(&q(vec![up(big), up(1), Job::Dehydrate { rel: "b".into() }]), false, 0, 16),
        Some(2),
        "short work first"
    );
    assert_eq!(next(&q(vec![up(big), up(1)]), false, 7, 16), Some(0));
    assert_eq!(next(&q(vec![up(big), up(1)]), false, 8, 16), Some(1), "half for small ones");
    let dir = || Job::Mkdir { rel: "c".into(), parent: String::new(), name: String::new() };
    assert_eq!(next(&q(vec![dir(), up(1), up(big)]), false, 0, 16), Some(2), "many folders do not leave the line idle");
    assert_eq!(next(&q(vec![dir(), up(1), up(big)]), false, 8, 16), Some(0));
    assert_eq!(next(&q(vec![up(big)]), false, 11, 16), Some(0));
    assert_eq!(next(&q(vec![up(big)]), false, 12, 16), None, "a few stay free");
    assert_eq!(next(&q(vec![up(big)]), false, 0, 1), Some(0));
    assert_eq!(next(&q(vec![up(1), Job::Hydrate { rel: "b".into() }]), true, 0, 16), Some(1), "paused");
}

struct Engine {
    sh: Arc<Shared>,
    tx: Sender<Msg>,
    db: Db,
    /// The cloud's full list has been read at least once.
    ready: bool,
    generation: i64,
    /// Paths to look at, and when.
    due: HashMap<String, Instant>,
    heap: BinaryHeap<Reverse<(Instant, String)>>,
    /// Lower-case paths and file IDs with a job running.
    busy: HashSet<String>,
    busy_fid: HashSet<i64>,
    /// Look again when the running job is done.
    again: HashMap<String, String>,
    /// Children waiting for their folder to exist in the cloud.
    waiting: HashMap<String, Vec<String>>,
    tries: HashMap<String, u32>,
    /// What was found missing at one path (the first) and seen at another (the key, in lower case), with
    /// its file number. Should it be gone from there too, the search goes on where the cloud has it.
    followed: HashMap<String, (String, i64)>,
    deletes: Vec<i64>,
    delete_at: Instant,
    approved: bool,
    held: Vec<i64>,
    /// Changes whose folder has not been listed yet.
    orphans: Vec<Remote>,
    scanning: bool,
    /// Folders to compare with the database next ("" is everything).
    to_scan: Vec<String>,
}

type R<T> = Result<T, Box<dyn std::error::Error>>;

fn parent(rel: &str) -> &str {
    rel.rfind('\\').map_or("", |i| &rel[..i])
}
fn leaf(rel: &str) -> &str {
    rel.rfind('\\').map_or(rel, |i| &rel[i + 1..])
}
fn join(a: &str, b: &str) -> String {
    if a.is_empty() { b.into() } else { format!("{a}\\{b}") }
}
fn missing(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(2 | 3))
}

/// Where the item with this number and cloud ID is, below the root (`low`: its path in lower case).
fn locate(root: &std::fs::File, low: &str, fid: i64, id: &str) -> Option<String> {
    if fid == 0 {
        return None;
    }
    let p = cf::path_on(root, fid)?;
    let s = p.to_string_lossy().into_owned();
    let r = s.to_lowercase();
    // Windows gives file numbers out again: make sure it is the same item.
    (r.starts_with(low)
        && r[low.len()..].starts_with('\\')
        && cf::identity(&cf::open_meta(&p, false).ok()?).as_deref() == Some(id))
    .then(|| s[low.len() + 1..].to_owned())
}

impl Engine {
    fn run(&mut self, rx: Receiver<Msg>) {
        if self.ready {
            self.scan("")
        }
        let mut tick = Instant::now();
        loop {
            let now = Instant::now();
            let mut until = tick + Duration::from_secs(3);
            if let Some(Reverse((t, _))) = self.heap.peek() {
                until = until.min(*t)
            }
            if !self.deletes.is_empty() {
                until = until.min(self.delete_at)
            }
            let first = match rx.recv_timeout(until.saturating_duration_since(now)) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(_) => return,
            };
            let _ = self.db.c.execute_batch("BEGIN");
            let mut quit = false;
            for m in first.into_iter().chain(rx.try_iter().take(2000)) {
                if let Msg::Cmd(Cmd::Quit, _) = m {
                    quit = true;
                    continue;
                }
                if let Err(e) = self.handle(m) {
                    log(format!("engine: {e}"))
                }
            }
            let now = Instant::now();
            for _ in 0..2000 {
                match self.heap.peek() {
                    Some(Reverse((t, _))) if *t <= now => {}
                    _ => break,
                }
                let Reverse((t, rel)) = self.heap.pop().unwrap();
                if self.due.get(&rel) != Some(&t) {
                    continue;
                }
                self.due.remove(&rel);
                if let Err(e) = self.reconcile(&rel) {
                    log(format!("{rel}: {e}"));
                    self.retry(&rel);
                }
            }
            if self.sh.paused.load(Relaxed) {
                // Nothing goes out now, and moves that must come first may still be made.
                self.delete_at = self.delete_at.max(now + Duration::from_secs(1))
            }
            if !self.deletes.is_empty()
                && now >= self.delete_at
                && let Err(e) = self.flush_deletes()
            {
                log(format!("deletes: {e}"))
            }
            if now > tick + Duration::from_secs(3) {
                tick = now;
                if let Err(e) = self.leftovers() {
                    log(format!("retry: {e}"))
                }
            }
            let _ = self.db.c.execute_batch("COMMIT");
            self.begin_scan();
            let mut s = self.sh.status.lock().unwrap();
            s.ready = self.ready;
            s.queued = self.due.len();
            s.running = self.busy.len();
            s.held = self.held.len();
            drop(s);
            self.sh.copy.quiet(self.due.is_empty() && self.busy.is_empty());
            if quit {
                return;
            }
        }
    }

    /// Look at `rel` after a delay.
    fn note(&mut self, rel: &str, after: Duration) {
        let t = Instant::now() + after;
        self.due.insert(rel.into(), t);
        self.heap.push(Reverse((t, rel.into())));
    }
    fn soon(&mut self, rel: &str) {
        self.note(rel, Duration::ZERO)
    }
    fn retry(&mut self, rel: &str) {
        let n = self.tries.entry(rel.to_lowercase()).or_default();
        *n += 1;
        let ms = (500u64 << (*n).min(10)).min(300_000);
        self.note(rel, Duration::from_millis(ms));
    }
    fn problem(&self, rel: &str, why: &str) {
        self.sh.status.lock().unwrap().problems.insert(rel.into(), why.into());
    }
    fn full(&self, rel: &str) -> PathBuf {
        self.sh.cfg.root.join(rel)
    }
    fn is_busy(&self, rel: &str) -> bool {
        self.busy.contains(&rel.to_lowercase())
    }
    /// Every change to the cloud passes here. Both where an item is and where the cloud has it must be allowed.
    fn may_send(&self, j: &Job) -> bool {
        if self.sh.cfg.readonly {
            return false;
        }
        let Some(only) = &self.sh.cfg.only else { return true };
        let item = match j {
            Job::Move { item, .. } | Job::Delete { item, .. } => Some(item),
            Job::Upload { base, .. } => base.as_ref(),
            _ => None,
        };
        rules::within(j.rel(), only)
            && item.is_none_or(|i| matches!(self.db.path(i.rid), Ok(Some(p)) if rules::within(&p, only)))
    }
    fn start(&mut self, j: Job) {
        self.enqueue(j, false);
    }
    /// What someone has just made or changed goes before a long queue of old files.
    fn start_new(&mut self, j: Job, st: &Stat) {
        self.enqueue(j, time::now() - st.mtime.max(st.ctime) < 600 * 10_000_000);
    }
    fn enqueue(&mut self, j: Job, first: bool) {
        trace(|| format!("start {j:?}"));
        if j.outbound() && !self.may_send(&j) {
            return;
        }
        if matches!(j, Job::Upload { .. }) {
            self.sh.copy.start(&self.sh.graph)
        }
        self.busy.insert(j.rel().to_lowercase());
        if let Job::Upload { fid, .. } = &j {
            self.busy_fid.insert(*fid);
        }
        // Another try was already put off once. At the end of a long queue it would wait for hours,
        // and all that is in a folder with it.
        // And an upload that was interrupted has to end before its address expires.
        let first = first
            || matches!(&j, Job::Upload { resume: Some(_), .. })
            || !j.large() && self.tries.contains_key(&j.rel().to_lowercase());
        let mut q = self.sh.jobs.lock().unwrap();
        if first {
            q.push_front(j)
        } else {
            q.push_back(j)
        }
        drop(q);
        self.sh.jobs_wake.notify_one();
    }

    fn handle(&mut self, m: Msg) -> R<()> {
        match m {
            Msg::Local(Some(v)) if self.ready => {
                let settle = self.sh.cfg.settle;
                for rel in v {
                    self.note(&rel, settle);
                }
            }
            Msg::Local(None) if self.ready => self.scan(""),
            Msg::Local(_) => {}
            Msg::Scanned(v, ok) => {
                self.scanning = false;
                if !ok {
                    self.sh.status.lock().unwrap().error = "The synced folder could not be read".into()
                }
                for rel in v {
                    self.soon(&rel);
                }
            }
            Msg::Page(p) => {
                self.sh.pages.fetch_sub(1, Relaxed);
                self.sh.status.lock().unwrap().error.clear();
                if let Err(e) = self.page(p) {
                    self.sh.status.lock().unwrap().error = e.to_string();
                    return Err(e);
                }
            }
            Msg::Gone => {
                log("the change list expired; reading everything again");
                self.generation += 1;
                self.db.set_meta("gen", &self.generation.to_string())?;
                self.db.set_meta("resync", "1")?;
                self.db.del_meta("link")?;
                self.db.del_meta("orphans")?;
                self.orphans.clear();
            }
            Msg::PollFailed(e) => {
                log(format!("poll: {e}"));
                self.sh.status.lock().unwrap().error = e.to_string();
            }
            Msg::Session { rel, url, size, mtime } => {
                self.db.c.execute(
                    "INSERT OR REPLACE INTO uploads VALUES(?,?,?,?)",
                    rusqlite::params![rel, url, size, mtime],
                )?;
            }
            Msg::Done(j, r) => self.done(j, r)?,
            Msg::Cmd(c, back) => {
                let s = self.command(c)?;
                let _ = back.send(s);
            }
        }
        Ok(())
    }

    fn command(&mut self, c: Cmd) -> R<String> {
        Ok(match c {
            Cmd::Sync => {
                self.tries.clear();
                if self.ready {
                    self.scan("")
                }
                self.sh.poke();
                "ok".into()
            }
            Cmd::ConfirmDeletes => {
                self.approved = true;
                self.deletes.append(&mut self.held);
                self.flush_deletes()?;
                "ok".into()
            }
            Cmd::RestoreDeletes => {
                for rid in std::mem::take(&mut self.held) {
                    for (r, _) in self.db.subtree(rid)? {
                        self.db.set_local(r, NEW, 0)?;
                    }
                }
                self.materialize()?;
                "ok".into()
            }
            Cmd::Find(p) => {
                let root = self.sh.cfg.root.to_string_lossy().to_lowercase();
                let s = p.to_string_lossy();
                match s.to_lowercase().strip_prefix(&root) {
                    Some(r) if r.is_empty() || r.starts_with('\\') => {
                        self.db.at(s[root.len()..].trim_matches('\\'))?.map(|i| i.id).unwrap_or_default()
                    }
                    _ => String::new(),
                }
            }
            Cmd::Change(p) => {
                let no = |why: &str| format!("no\t{why}");
                let root = self.sh.cfg.root.to_string_lossy().to_lowercase();
                let s = p.to_string_lossy();
                let rel = match s.to_lowercase().strip_prefix(&root) {
                    Some(r) if r.starts_with('\\') => s[root.len()..].trim_matches('\\').to_owned(),
                    _ => return Ok(no("This item is not in OneDrive")),
                };
                let Some(item) = self.db.at(&rel)? else { return Ok(no("This item is not in OneDrive yet")) };
                if item.dir {
                    return Ok(no("A folder has no versions"));
                }
                let id = item.id.clone();
                let j = Job::Upload {
                    rel: rel.clone(),
                    fid: item.fid,
                    size: item.size,
                    parent: String::new(),
                    name: item.name.clone(),
                    base: Some(item),
                    resume: None,
                };
                if !self.may_send(&j) {
                    return Ok(no(if self.sh.cfg.readonly {
                        "Read-only mode is on"
                    } else {
                        "Changes are limited to another folder"
                    }));
                }
                match cf::stat(&p) {
                    Err(e) => no(&e.to_string()),
                    Ok(_) if self.is_busy(&rel) => no("This file is being synced. Try again in a moment"),
                    Ok(s) if cf::unsent(&p, &s) => no("This file has changes that were not sent yet"),
                    Ok(_) => id,
                }
            }
            Cmd::Busy => (self.unfinished()?
                + self.due.len()
                + self.busy.len()
                + self.deletes.len()
                + self.sh.pages.load(Relaxed)
                + self.scanning as usize
                + self.to_scan.len()
                + !self.ready as usize)
                .to_string(),
            Cmd::Quit => String::new(),
        })
    }

    /// Items whose cloud state could not be put on disk yet.
    fn unfinished(&self) -> R<usize> {
        let n: i64 = self.db.c.prepare_cached("SELECT (SELECT count(*) FROM items WHERE state<>1) + (SELECT count(*) FROM meta WHERE k LIKE 'again:%')")?.query_row([], |r| r.get(0))?;
        Ok(n as usize)
    }

    // ------------------------------------------------------------ this PC -> cloud

    /// Compare a folder and everything below it with the database soon.
    fn scan(&mut self, rel: &str) {
        if !self.to_scan.iter().any(|s| s == rel) {
            self.to_scan.push(rel.into())
        }
    }
    /// Runs on another thread, and only after a commit: it reads the database by itself.
    fn begin_scan(&mut self) {
        if self.scanning || self.to_scan.is_empty() {
            return;
        }
        self.scanning = true;
        let mut from = std::mem::take(&mut self.to_scan);
        if from.iter().any(|f| f.is_empty()) {
            from = vec![String::new()]
        }
        let (root, tx) = (self.sh.cfg.root.clone(), self.tx.clone());
        let file = self.db.c.path().unwrap_or_default().to_owned();
        std::thread::spawn(move || {
            let t = Instant::now();
            let r = scan(&root, Path::new(&file), &from);
            if let Ok(v) = &r
                && (!v.is_empty() || from[0].is_empty())
            {
                log(format!("scan: {} differences in {:?}", v.len(), t.elapsed()))
            }
            let ok = r.is_ok();
            let _ = tx.send(Msg::Scanned(r.unwrap_or_default(), ok));
        });
    }

    fn reconcile(&mut self, rel: &str) -> R<()> {
        if !self.ready || rel.is_empty() {
            return Ok(());
        }
        let low = rel.to_lowercase();
        if self.busy.contains(&low) {
            self.again.insert(low, rel.into());
            return Ok(());
        }
        let name = leaf(rel);
        if rules::ignored(name) {
            return Ok(());
        }
        let known = self.db.at(rel)?;
        let path = self.full(rel);
        trace(|| {
            format!(
                "look {rel}: known {:?}, disk {:?}",
                known.as_ref().map(|k| (&k.id, k.state)),
                cf::stat(&path).map(|s| (s.cloud(), s.in_sync(), s.size)).ok()
            )
        });
        let st = cf::stat(&path);
        if self.followed.get(&low).is_some_and(|f| !st.as_ref().is_ok_and(|s| s.fid == f.1))
            && let Some((from, _)) = self.followed.remove(&low)
        {
            self.soon(&from)
        }
        let st = match st {
            Ok(s) => s,
            Err(e) if missing(&e) => {
                self.sh.status.lock().unwrap().problems.remove(rel);
                self.tries.remove(&low);
                self.db.c.prepare_cached("DELETE FROM uploads WHERE path=?")?.execute([rel])?;
                let Some(i) = known.filter(|i| i.state == LOCAL || i.state == STALE) else { return Ok(()) };
                match self.locate(&i) {
                    // Moved, and the new place has a name we sync: that path tells the rest.
                    Some(to) if !rules::ignored(leaf(&to)) => {
                        if to != rel {
                            self.followed.insert(to.to_lowercase(), (rel.into(), i.fid));
                            self.soon(&to)
                        }
                    }
                    _ => {
                        self.deletes.push(i.rid);
                        self.delete_at = Instant::now() + self.sh.cfg.settle.max(Duration::from_millis(300));
                    }
                }
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        };
        if st.link() {
            self.problem(rel, "is a link, and links can't be synced");
            return Ok(());
        }
        if let Some(why) = rules::invalid(name) {
            self.problem(rel, why);
            return Ok(());
        }
        if rel.chars().count() > rules::MAX_PATH {
            self.problem(rel, "has a path that is too long");
            return Ok(());
        }
        if !st.dir() && st.size > rules::MAX_FILE {
            self.problem(rel, "is too large");
            return Ok(());
        }
        let up = parent(rel);
        let Some(dir) = self.db.at(up)?.filter(|d| d.dir && d.state == LOCAL) else {
            // The folder comes first; this path is looked at again when it is there.
            self.waiting.entry(up.to_lowercase()).or_default().push(rel.into());
            self.soon(up);
            return Ok(());
        };
        let (dir, known) = match self.in_place_of(up, &dir)? {
            // Another folder has just taken this one's name, and the cloud does not know yet. What is
            // in it belongs to it, not to the one that had the name before.
            Some(d) if self.sh.cfg.only.is_none() && d.state == LOCAL => {
                let known = self.db.child(d.rid, name)?;
                (d, known)
            }
            Some(_) => {
                self.waiting.entry(up.to_lowercase()).or_default().push(rel.into());
                self.soon(up);
                return Ok(());
            }
            None => (dir, known),
        };
        // What the cloud has here was only moved away. It must keep its content, and go first.
        if let Some(k) = known.as_ref().filter(|k| k.fid != st.fid && matches!(k.state, LOCAL | STALE))
            && let Some(at) = self.elsewhere(k, rel)
        {
            return self.make_way(rel, k, &at);
        }
        if st.cloud() {
            let f = cf::open_meta(&path, false)?;
            let id = cf::identity(&f).unwrap_or_default();
            drop(f);
            if let Some(i) = self.db.by_id(&id)? {
                return self.placeholder(rel, &st, i, dir, known);
            }
            if id.is_empty() {
                self.problem(rel, "belongs to another sync program");
                return Ok(());
            }
            if st.attrs & cf::RECALL != 0 {
                self.start(Job::Gone { rel: rel.into(), id });
                return Ok(());
            }
            // Left over from an item the cloud no longer has: an ordinary file again.
            cf::revert(&path)?;
            self.soon(rel);
            return Ok(());
        }
        if !st.dir() && self.busy_fid.contains(&st.fid) {
            // Renamed while it is being uploaded under its old name.
            self.note(rel, Duration::from_millis(500));
            return Ok(());
        }
        match known {
            Some(i) if i.state == NEW || i.state == STUCK => self.collide(i)?,
            Some(i) if i.dir && !st.dir() && self.moved_out(i.rid)?.is_some() => self.note(rel, Duration::from_secs(1)),
            Some(i) if i.dir != st.dir() => {
                self.start(Job::Delete { rel: rel.into(), item: i });
                self.again.insert(low, rel.into());
            }
            Some(i) if i.dir => {
                cf::convert(&cf::open_meta(&path, true)?, &i.id)?;
                self.db.set_local(i.rid, LOCAL, st.fid)?;
                self.children(rel)?;
            }
            None if st.dir() => self.start_new(Job::Mkdir { rel: rel.into(), parent: dir.id, name: name.into() }, &st),
            base => self.upload(rel, &st, dir.id, base)?,
        }
        Ok(())
    }

    /// The folder that is at `rel` on disk, if it is another one than `dir`, which the cloud has there.
    fn in_place_of(&self, rel: &str, dir: &Item) -> R<Option<Item>> {
        let p = self.full(rel);
        if rel.is_empty() || dir.fid == 0 || cf::stat(&p)?.fid == dir.fid {
            return Ok(None);
        }
        let id = cf::identity(&cf::open_meta(&p, false)?).unwrap_or_default();
        Ok(if id == dir.id { None } else { self.db.by_id(&id)?.filter(|d| d.dir) })
    }

    /// Where `i` is now, if it was moved away from `rel` to another place that is synced.
    fn elsewhere(&self, i: &Item, rel: &str) -> Option<String> {
        self.locate(i).filter(|at| at.to_lowercase() != rel.to_lowercase() && !rules::ignored(leaf(at)))
    }

    /// `rel` is taken by something else, but the cloud still has `k` there, which now is at `at`.
    fn make_way(&mut self, rel: &str, k: &Item, at: &str) -> R<()> {
        self.note(rel, Duration::from_millis(500));
        // Do they wait for each other, as when two files swap their names?
        let (mut to, mut round) = (at.to_owned(), false);
        for _ in 0..100 {
            let Some(o) = self.db.at(&to)? else { break };
            if o.rid == k.rid {
                round = true;
                break;
            }
            let Some(p) = self.elsewhere(&o, &to) else { break };
            to = p;
        }
        if !round || self.is_busy(at) {
            self.first(at);
            return Ok(());
        }
        // Then one takes another name in the cloud for a moment.
        let Some(up) = self.db.get(k.parent)? else { return Ok(()) };
        for n in 1.. {
            let name = rules::conflict_name(&k.name, &rules::device(), n);
            if self.db.child(up.rid, &name)?.is_none() {
                self.start(Job::Move { rel: at.into(), item: k.clone(), parent: up.id, name, replace: None });
                break;
            }
        }
        Ok(())
    }

    /// Something that has to be moved in the cloud before another change can be made there.
    /// It may be the folder it is in that was moved.
    fn first(&mut self, rel: &str) {
        let mut at = rel;
        while !at.is_empty() {
            if !self.is_busy(at) {
                self.soon(at)
            }
            at = parent(at)
        }
    }

    fn upload(&mut self, rel: &str, st: &Stat, parent: String, base: Option<Item>) -> R<()> {
        let resume = self
            .db
            .c
            .prepare_cached("SELECT url FROM uploads WHERE path=? AND size=? AND mtime=?")?
            .query_row(rusqlite::params![rel, st.size, st.mtime], |r| r.get(0))
            .ok();
        self.start_new(
            Job::Upload { rel: rel.into(), fid: st.fid, size: st.size, parent, name: leaf(rel).into(), base, resume },
            st,
        );
        Ok(())
    }

    /// Something on disk that the cloud knows as `i`.
    fn placeholder(&mut self, rel: &str, st: &Stat, i: Item, dir: Item, known: Option<Item>) -> R<()> {
        if i.state == NEW || i.state == STUCK {
            let same = i.dir || st.size == i.size && time::same(st.mtime, i.mtime) || cf::unsent(&self.full(rel), st);
            self.db.set_local(i.rid, if same { LOCAL } else { STALE }, st.fid)?;
            if i.dir {
                self.children(rel)?
            }
        }
        if i.parent != dir.rid || i.name != leaf(rel) {
            if i.fid != st.fid
                && let Some(at) = self.locate(&i)
                && at.to_lowercase() != rel.to_lowercase()
            {
                // A copy that kept the original's identity. Make it a file of its own.
                cf::revert(&self.full(rel))?;
                self.soon(rel);
                return Ok(());
            }
            if let Some(from) = self.db.path(i.rid)?
                && self.is_busy(&from)
            {
                self.note(rel, Duration::from_millis(500));
                return Ok(());
            }
            let replace = known.filter(|k| k.rid != i.rid);
            if let Some(k) = replace.as_ref().filter(|k| k.dir)
                && let Some(to) = self.moved_out(k.rid)?
            {
                self.first(&to);
                self.note(rel, Duration::from_secs(1));
                return Ok(());
            }
            let replace = replace.map(|k| k.id);
            self.start(Job::Move { rel: rel.into(), item: i, parent: dir.id, name: leaf(rel).into(), replace });
            return Ok(());
        }
        if i.state == STALE {
            return Ok(());
        } // `leftovers` deals with it
        if i.fid != st.fid {
            self.db.set_local(i.rid, LOCAL, st.fid)?
        }
        if i.dir {
            // The folder is there, whoever made it: nothing in it has to wait any longer.
            for w in self.waiting.remove(&rel.to_lowercase()).unwrap_or_default() {
                self.soon(&w);
            }
        }
        if !st.in_sync() {
            let f = cf::open_meta(&self.full(rel), true)?;
            // Windows also clears the mark on a rename. Nothing written and the same size
            // and date mean nothing to send, and above all nothing to download first.
            let clean = st.dir()
                || st.size == i.size
                    && cf::amounts(&f).is_some_and(|a| a.1 == 0)
                    && (st.attrs & cf::RECALL != 0 || time::same(st.mtime, i.mtime));
            if !clean {
                return self.upload(rel, st, dir.id, Some(i));
            }
            cf::mark_unchanged(&f, st)?;
        }
        if !st.dir() && st.attrs & (cf::PINNED | cf::UNPINNED) == cf::PINNED && st.attrs & cf::RECALL != 0 {
            self.start(Job::Hydrate { rel: rel.into() });
        } else if !st.dir()
            && st.attrs & (cf::PINNED | cf::UNPINNED) == cf::UNPINNED
            && st.attrs & cf::RECALL == 0
            && st.size > 0
            && st.in_sync()
        {
            self.start(Job::Dehydrate { rel: rel.into() });
        } else {
            self.tries.remove(&rel.to_lowercase());
        }
        Ok(())
    }

    fn children(&mut self, rel: &str) -> R<()> {
        let mut v = Vec::new();
        cf::list(&self.full(rel), &mut Vec::new(), |s| v.push(join(rel, &s.name)))?;
        for c in v {
            self.soon(&c);
        }
        Ok(())
    }

    /// Where an item is on disk now, if it is still inside the sync root.
    fn locate(&self, i: &Item) -> Option<String> {
        locate(&cf::open_meta(&self.sh.cfg.root, false).ok()?, &self.low_root(), i.fid, &i.id)
    }
    fn low_root(&self) -> String {
        self.sh.cfg.root.to_string_lossy().to_lowercase()
    }

    /// Something of a folder that is gone here, but lives on elsewhere in the sync root.
    fn moved_out(&self, rid: i64) -> R<Option<String>> {
        let (root, low) = (cf::open_meta(&self.sh.cfg.root, false)?, self.low_root());
        // What is still in the folder, in the Recycle Bin or wherever it went, was not moved out of it.
        let (mut inside, mut buf) = (HashSet::new(), Vec::new());
        let mut dirs: Vec<_> = self.db.get(rid)?.and_then(|i| cf::path_on(&root, i.fid)).into_iter().collect();
        while let Some(d) = dirs.pop() {
            let _ = cf::list(&d, &mut buf, |s| {
                if s.dir() && !s.link() {
                    dirs.push(d.join(&s.name))
                }
                inside.insert(s.fid);
            });
        }
        let mut v = Vec::new();
        for (r, _) in self.db.subtree(rid)? {
            if r != rid
                && let Some(i) = self.db.get(r)?
                && !inside.contains(&i.fid)
            {
                v.push((i.fid, i.id))
            }
        }
        // A look at the disk for each of the others, so large folders are shared out.
        let found = Mutex::new(None);
        std::thread::scope(|s| {
            for part in v.chunks(v.len().div_ceil(8).max(500)) {
                let (root, low, found) = (&root, &low, &found);
                s.spawn(move || {
                    for (fid, id) in part {
                        if found.lock().unwrap().is_some() {
                            return;
                        }
                        if let Some(p) = locate(root, low, *fid, id).filter(|p| !rules::ignored(leaf(p))) {
                            *found.lock().unwrap() = Some(p)
                        }
                    }
                });
            }
        });
        Ok(found.into_inner().unwrap())
    }

    fn flush_deletes(&mut self) -> R<()> {
        let mut gone = Vec::new();
        for rid in std::mem::take(&mut self.deletes) {
            let Some(i) = self.db.get(rid)? else { continue };
            let Some(rel) = self.db.path(rid)? else { continue };
            if self.locate(&i).is_some_and(|p| !rules::ignored(leaf(&p)))
                || cf::stat(&self.full(&rel)).is_ok()
                || self.is_busy(&rel)
            {
                self.soon(&rel);
                continue;
            }
            if !gone.iter().any(|(_, r, _): &(Item, String, usize)| *r == rel) {
                gone.push((i, rel, 0))
            }
        }
        // Only the topmost of a deleted tree.
        let all: HashSet<String> = gone.iter().map(|g| g.1.to_lowercase()).collect();
        gone.retain(|(_, rel, _)| {
            let l = rel.to_lowercase();
            !l.match_indices('\\').any(|(k, _)| all.contains(&l[..k]))
        });
        // Deleting a folder in the cloud takes along all the cloud still has in it. What was
        // moved out of it here must have left it there first.
        let (mut n, mut left) = (0, Vec::with_capacity(gone.len()));
        for (i, rel, _) in gone {
            if let Some(to) = self.moved_out(i.rid)? {
                self.first(&to);
                self.deletes.push(i.rid);
                self.delete_at = Instant::now() + Duration::from_secs(1);
                continue;
            }
            let k = self.db.subtree(i.rid)?.len();
            n += k;
            left.push((i, rel, k));
        }
        let gone = left;
        let held: usize = self.held.iter().filter_map(|r| self.db.subtree(*r).ok()).map(|v| v.len()).sum();
        if n > 0 && n + held >= self.sh.cfg.mass_delete && !self.approved {
            log(format!(
                "{} items were deleted here; waiting for a go-ahead before deleting them in the cloud",
                n + held
            ));
            for g in gone {
                if !self.held.contains(&g.0.rid) {
                    self.held.push(g.0.rid)
                }
            }
            return Ok(());
        }
        self.approved = false;
        for (item, rel, _) in gone {
            self.start(Job::Delete { rel, item });
        }
        Ok(())
    }

    fn done(&mut self, j: Job, r: Res<Out>) -> R<()> {
        let rel = j.rel().to_owned();
        let low = rel.to_lowercase();
        trace(|| {
            format!(
                "done {rel}: {}",
                match &r {
                    Ok(Out::Item(r, m)) => format!("{} {} marked {m}", r.id, r.e_tag),
                    Ok(_) => "ok".into(),
                    Err(e) => e.to_string(),
                }
            )
        });
        self.busy.remove(&low);
        if let Job::Upload { fid, .. } = &j {
            self.busy_fid.remove(fid);
        }
        let mut look = self.again.remove(&low);
        if let Job::Again { id, .. } = &j {
            let r = match r {
                Err(_) => return Ok(()), // still noted in the database
                Ok(Out::Item(r, _)) => match self.db.by_id(&r.parent_reference.id)? {
                    Some(up) => {
                        self.db.del_meta(&format!("again:{id}"))?;
                        self.upsert(*r, up.rid)
                    }
                    None => Ok(()),
                },
                Ok(_) => {
                    self.db.del_meta(&format!("again:{id}"))?;
                    self.db.by_id(id)?.map_or(Ok(()), |i| self.remove_local(i))
                }
            };
            if let Err(e) = r {
                self.later(id, &*e)?
            }
            return self.materialize();
        }
        match r {
            Err(e) => {
                log(format!("{j:?} failed: {e}"));
                self.failed(&j, &e);
                self.retry(&rel);
                return Ok(());
            }
            Ok(out) => {
                self.tries.remove(&low);
                self.sh.status.lock().unwrap().problems.remove(&rel);
                match (&j, out) {
                    (Job::Mkdir { .. } | Job::Upload { .. } | Job::Move { .. }, Out::Item(r, marked)) => {
                        let up = self.db.by_id(&r.parent_reference.id)?.map(|p| p.rid);
                        let Some(up) = up.or(self.db.at(parent(&rel))?.map(|p| p.rid)) else { return Ok(()) };
                        let old = self.db.by_id(&r.id)?;
                        if let Job::Move { replace: Some(x), .. } = &j {
                            self.deleted(x, &rel)?
                        }
                        let mut i = r.item(up);
                        i.state = LOCAL;
                        i.fid = match &j {
                            Job::Upload { fid, .. } => *fid,
                            Job::Move { item, .. } => cf::stat(&self.full(&rel)).map_or(item.fid, |s| s.fid),
                            _ => cf::stat(&self.full(&rel)).map_or(0, |s| s.fid),
                        };
                        // The cloud renamed or moved it just before it answered. Here it still is where it
                        // was: the change list brings that change, and then it is made here too.
                        if let Job::Upload { parent, name, base, .. } = &j {
                            let at = match base {
                                Some(b) => Some(b.parent),
                                None => self.db.by_id(parent)?.map(|p| p.rid),
                            };
                            if !i.name.eq_ignore_ascii_case(name) || at.is_some_and(|a| a != i.parent) {
                                if old.as_ref().is_some_and(|o| o.etag == i.etag) {
                                    look = Some(join(&self.db.path(i.parent)?.unwrap_or_default(), &i.name))
                                } else {
                                    i.name = name.clone();
                                    i.parent = at.unwrap_or(i.parent);
                                    i.etag.clear();
                                    self.sh.poke()
                                }
                            }
                        }
                        // The change list may have brought something even newer meanwhile.
                        if let Some(o) = &old
                            && o.state == STALE
                            && o.ctag != i.ctag
                        {
                            i = Item { fid: i.fid, ..o.clone() };
                        }
                        // A move answers with the item as it is now, maybe with content we do not have.
                        if let Job::Move { item, .. } = &j
                            && !i.dir
                            && (i.size != item.size
                                || i.hash != item.hash
                                || old.as_ref().is_some_and(|o| o.state == STALE))
                        {
                            i.state = STALE
                        }
                        let rid = self.db.put(&i)?;
                        self.db.set_gen(rid, self.generation)?;
                        self.db.c.prepare_cached("DELETE FROM uploads WHERE path=?")?.execute([&rel])?;
                        let what = match &j {
                            Job::Mkdir { .. } => "Created folder",
                            Job::Move { .. } => "Moved",
                            _ => "Uploaded",
                        };
                        self.sh.act(what, &rel);
                        if matches!(j, Job::Mkdir { .. }) && self.children(&rel).is_err() {
                            self.scan(&rel)
                        }
                        // Changes made inside while it moved were reported under its old path.
                        if i.dir && matches!(j, Job::Move { .. }) {
                            self.scan(&rel)
                        }
                        if matches!(j, Job::Move { .. }) {
                            self.followed.remove(&low);
                        }
                        // Renamed while it was travelling, or changed again.
                        if !marked || matches!(j, Job::Move { .. }) {
                            look = Some(rel.clone())
                        }
                        if let Some(at) = self.locate(&i)
                            && at != rel
                        {
                            self.soon(&at)
                        }
                    }
                    (Job::Upload { base: Some(b), fid, .. }, _) => self.db.set_local(b.rid, LOCAL, *fid)?,
                    (Job::Delete { item, .. }, _) => {
                        self.deleted(&item.id, &rel)?;
                        self.sh.act("Deleted from the cloud", &rel);
                    }
                    (Job::Adopt { item, .. }, Out::Same) => {
                        self.db.set_local(item.rid, LOCAL, cf::stat(&self.full(&rel))?.fid)?
                    }
                    (Job::Adopt { item, .. }, _) => {
                        self.set_aside(&rel, true)?;
                        self.db.set_local(item.rid, NEW, 0)?;
                        self.materialize()?;
                    }
                    (Job::Gone { .. }, _) => self.sh.act("Deleted here", &rel),
                    (Job::Hydrate { .. }, _) => self.sh.act("Downloaded", &rel),
                    (Job::Dehydrate { .. }, _) => self.sh.act("Freed up", &rel),
                    _ => {}
                }
            }
        }
        for w in self.waiting.remove(&low).unwrap_or_default() {
            self.soon(&w);
        }
        if let Some(l) = look {
            self.soon(&l)
        }
        Ok(())
    }

    /// We have deleted in the cloud what was at `rel`.
    fn deleted(&mut self, id: &str, rel: &str) -> R<()> {
        let Some(i) = self.db.by_id(id)? else { return Ok(()) };
        if self.db.path(i.rid)?.is_some_and(|p| p.to_lowercase() != rel.to_lowercase()) {
            // The cloud had just moved it, and it came back here at its new place.
            if let Err(e) = self.remove_local(i) {
                self.later(id, &*e)?
            }
            return Ok(());
        }
        Ok(self.db.remove(i.rid)?)
    }

    fn failed(&mut self, j: &Job, e: &Error) {
        let tries = self.tries.get(&j.rel().to_lowercase()).copied().unwrap_or(0);
        let lasting = tries > 3;
        if e.status() == 409 && tries > 4 {
            self.problem(j.rel(), "has a name that OneDrive says is taken, but by nothing it lists");
        }
        match e {
            // Somebody else changed the same thing first: get the news, then decide again.
            Error::Http { status: 404 | 409 | 412, .. } => self.sh.poke(),
            Error::Http { status: 507, .. } => self.problem(j.rel(), "does not fit: your OneDrive is full"),
            // OneDrive now and then refuses what it accepts a moment later.
            Error::Http { code, status } => {
                if lasting {
                    self.problem(j.rel(), &format!("was refused by OneDrive ({status} {code})"))
                }
            }
            Error::Net(s) | Error::Auth(s) => self.sh.status.lock().unwrap().error = s.clone(),
            Error::Local(s) => {
                if lasting {
                    self.problem(j.rel(), s)
                }
            }
        }
    }

    // ------------------------------------------------------------ cloud -> this PC

    fn page(&mut self, p: Page) -> R<()> {
        // Another account's list would make every file here look deleted.
        if let Some(r) = p.value.iter().find(|r| r.root.is_some())
            && self.db.get(crate::db::ROOT)?.is_some_and(|x| x.id != r.id)
        {
            self.sh.pause(true);
            return Err("this folder belongs to another OneDrive account".into());
        }
        let mut ups = std::mem::take(&mut self.orphans);
        let mut dels = Vec::new();
        for r in p.value {
            if r.root.is_some() {
                self.db.set_root(&r.id)?;
            } else if r.deleted.is_some() {
                // The newest word counts when an item is listed twice.
                ups.retain(|u| u.id != r.id);
                dels.push(r.id);
            } else if r.package.is_none() && r.remote_item.is_none() && (r.file.is_some() || r.folder.is_some()) {
                dels.retain(|d| *d != r.id);
                ups.push(r);
            }
        }
        for id in dels {
            let Some(i) = self.db.by_id(&id)? else { continue };
            if let Err(e) = self.remove_local(i) {
                self.later(&id, &*e)?
            }
        }
        loop {
            let n = ups.len();
            for r in std::mem::take(&mut ups) {
                match self.db.by_id(&r.parent_reference.id)? {
                    Some(up) => {
                        let id = r.id.clone();
                        if let Err(e) = self.upsert(r, up.rid) {
                            self.later(&id, &*e)?
                        }
                    }
                    None => ups.push(r),
                }
            }
            if ups.is_empty() || ups.len() == n {
                break;
            }
        }
        self.orphans = ups;
        if let Err(e) = self.materialize() {
            log(format!("creating items: {e}"))
        }
        let end = p.delta.is_some();
        if end && !self.orphans.is_empty() {
            log(format!("{} items without a folder were left out", self.orphans.len()));
            self.orphans.clear();
        }
        if let Some(l) = p.next.as_ref().or(p.delta.as_ref()) {
            // Items still waiting for their folder are kept with the place in the list: some wait
            // to the end (inside a notebook, say), and a restart must not go back to the first of them.
            // They go first: read twice is harmless, forgotten is not.
            if self.orphans.is_empty() {
                self.db.del_meta("orphans")?
            } else {
                self.db.set_meta("orphans", &serde_json::to_string(&self.orphans)?)?
            }
            self.db.set_meta("link", l)?;
        }
        if end {
            if self.db.meta("resync").is_some() {
                let v: Vec<i64> = self
                    .db
                    .c
                    .prepare("SELECT rid FROM items WHERE gen<>?1 AND rid<>1")?
                    .query_map([self.generation], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                for rid in v {
                    let Some(i) = self.db.get(rid)? else { continue };
                    let id = i.id.clone();
                    if let Err(e) = self.remove_local(i) {
                        self.later(&id, &*e)?
                    }
                }
                self.db.del_meta("resync")?;
            }
            if !self.ready {
                self.ready = true;
                self.db.set_meta("ready", "1")?;
                self.scan("");
            }
        }
        self.sh.status.lock().unwrap().items =
            self.db.c.query_row("SELECT max(rid) FROM items", [], |r| r.get(0)).unwrap_or(0);
        Ok(())
    }

    /// One item could not be brought up to date, mostly because a program has it open.
    /// It is remembered, across restarts too, and must not hold up the others.
    fn later(&mut self, id: &str, e: &(dyn std::error::Error + 'static)) -> R<()> {
        log(format!("{id} has to wait: {e}"));
        Ok(self.db.set_meta(&format!("again:{id}"), "")?)
    }

    fn upsert(&mut self, r: Remote, up: i64) -> R<()> {
        let mut new = r.item(up);
        trace(|| format!("cloud says {} is {:?} in {up}, {} {}", new.id, new.name, new.etag, new.ctag));
        if rules::invalid(&new.name).is_some() {
            self.problem(&new.name, "has a name Windows does not allow");
            return Ok(());
        }
        let Some(old) = self.db.by_id(&new.id)? else {
            let rid = self.db.put(&new)?;
            return Ok(self.db.set_gen(rid, self.generation)?);
        };
        self.db.set_gen(old.rid, self.generation)?;
        if old.etag == new.etag && !old.etag.is_empty() {
            return Ok(());
        }
        new.fid = old.fid;
        new.state = old.state;
        let from = self.db.path(old.rid)?.unwrap_or_default();
        if old.state == NEW || old.state == STUCK {
            self.db.put(&new)?;
            return Ok(());
        }
        let mut lost = false;
        if old.parent != new.parent || old.name != new.name {
            let to = join(&self.db.path(new.parent)?.unwrap_or_default(), &new.name);
            // Only move it if it is where we last saw it. If the user moved it too, their move is sent up.
            let here = cf::stat(&self.full(&from)).is_ok_and(|s| s.fid == old.fid);
            let at = if here {
                Some(from.clone())
            } else {
                self.locate(&old).filter(|a| leaf(a).contains(&rules::device()))
            };
            if at.is_none() {
                match self.locate(&old) {
                    Some(p) => self.soon(&p),
                    // Deleted here while it was moved there: it comes back at its new place.
                    None => lost = true,
                }
            }
            if let Some(at) = at
                && at != to
            {
                let clean = cf::stat(&self.full(&at)).ok().filter(|s| s.in_sync());
                if at.to_lowercase() != to.to_lowercase() && cf::stat(&self.full(&to)).is_ok() {
                    self.set_aside(&to, false)?
                }
                if let Err(e) = std::fs::rename(self.full(&at), self.full(&to)) {
                    // Open in another program. Try the whole page's change again later.
                    log(format!("could not move {at}: {e}"));
                    new.etag.clear();
                    new.parent = old.parent;
                    new.name = old.name.clone();
                    self.sh.status.lock().unwrap().problems.insert(at, "is open, so it could not be moved yet".into());
                    self.db.set_meta(&format!("again:{}", new.id), "")?;
                } else {
                    if let Some(was) = clean
                        && let Ok(f) = cf::open_meta(&self.full(&to), true)
                    {
                        let _ = cf::mark_unchanged(&f, &was);
                    }
                    self.soon(&to);
                    if new.dir {
                        self.scan(&to)
                    }
                    self.sh.act("Moved here", &to);
                }
            }
        }
        let content =
            !new.dir && (old.size != new.size || old.hash != new.hash || new.hash.is_none() && old.ctag != new.ctag);
        if content {
            new.state = STALE
        }
        self.db.put(&new)?;
        if (old.parent != new.parent || old.name != new.name)
            && !lost
            && let Some(p) = self.db.path(old.rid)?
        {
            // It may have been moved or deleted here at the same moment.
            self.soon(&p)
        }
        if lost {
            for (r, _) in self.db.subtree(old.rid)? {
                self.db.set_local(r, NEW, 0)?;
            }
        } else if content {
            self.refresh(old.rid)?;
        } else if !new.dir
            && !time::same(old.mtime, new.mtime)
            && let Some(rel) = self.db.path(old.rid)?
            && !self.is_busy(&rel)
        {
            let p = self.full(&rel);
            if cf::stat(&p).is_ok_and(|s| s.fid == old.fid && s.in_sync() && !time::same(s.mtime, new.mtime))
                && let Ok(f) = cf::open_meta(&p, true)
            {
                let _ = cf::mark(&f, Some(&new), None);
            }
        }
        Ok(())
    }

    /// Bring a file up to date with newer cloud content.
    fn refresh(&mut self, rid: i64) -> R<()> {
        let Some(i) = self.db.get(rid)? else { return Ok(()) };
        let Some(rel) = self.db.path(rid)? else { return Ok(()) };
        if self.is_busy(&rel) {
            return Ok(());
        }
        let p = self.full(&rel);
        let st = match cf::stat(&p) {
            Ok(s) => s,
            Err(e) if missing(&e) => {
                if self.locate(&i).is_none() {
                    // Deleted here, changed there: the newer content wins.
                    self.db.set_local(rid, NEW, 0)?;
                }
                return Ok(());
            }
            Err(_) => return Ok(()),
        };
        if st.fid != i.fid
            && let Some(at) = self.elsewhere(&i, &rel)
        {
            // Something else took its place. The new content follows when the move is known.
            self.soon(&at);
            return Ok(());
        }
        if st.cloud() && cf::identity(&cf::open_meta(&p, false)?).as_deref() != Some(&*i.id) {
            // Deleted here, changed there, and another item has its name now.
            return Ok(self.db.set_local(rid, NEW, 0)?);
        }
        if st.cloud() && !st.in_sync() && !cf::unsent(&p, &st) {
            cf::mark_unchanged(&cf::open_meta(&p, true)?, &st)?
        }
        if !st.cloud() || cf::unsent(&p, &st) {
            // Changed on both sides. Same content? Otherwise keep both.
            self.start(Job::Adopt { rel, item: i });
            return Ok(());
        }
        let had = st.attrs & cf::RECALL == 0 && st.size > 0;
        match cf::replace_content(&p, &i) {
            Ok(()) => {
                self.db.set_local(rid, LOCAL, st.fid)?;
                self.sh.status.lock().unwrap().problems.remove(&rel);
                self.sh.act("Updated", &rel);
                if had && st.attrs & cf::UNPINNED == 0 {
                    self.start(Job::Hydrate { rel })
                }
            }
            Err(e) => {
                log(format!("could not update {rel} yet: {e}"));
                self.problem(&rel, "is open, so the newer version is waiting");
            }
        }
        Ok(())
    }

    /// Rename a local file out of the way, the way OneDrive names conflicting copies.
    /// `split`: it is the other version of the item that belongs here, so it becomes a
    /// file of its own. Otherwise it stays the item it is, which may just be moving on.
    fn set_aside(&mut self, rel: &str, split: bool) -> R<()> {
        let p = self.full(rel);
        if cf::stat(&p)?.cloud() {
            let id = cf::open_meta(&p, false).ok().and_then(|f| cf::identity(&f)).unwrap_or_default();
            let owner = self.db.by_id(&id)?;
            let here = match &owner {
                Some(o) => self.db.path(o.rid)?.is_some_and(|x| x.eq_ignore_ascii_case(rel)),
                None => true,
            };
            if owner.is_none() || split && here {
                cf::revert(&p)?
            }
        }
        for n in 1.. {
            let to = join(parent(rel), &rules::conflict_name(leaf(rel), &rules::device(), n));
            if cf::stat(&self.full(&to)).is_ok() || self.db.at(&to)?.is_some() {
                continue;
            }
            let was = cf::stat(&p)?;
            std::fs::rename(&p, self.full(&to))?;
            if was.in_sync()
                && let Ok(f) = cf::open_meta(&self.full(&to), true)
            {
                let _ = cf::mark_unchanged(&f, &was);
            }
            self.sh.act("Kept both copies", &to);
            self.note(&to, self.sh.cfg.settle);
            return Ok(());
        }
        Ok(())
    }

    fn remove_local(&mut self, i: Item) -> R<()> {
        let Some(rel) = self.db.path(i.rid)? else { return Ok(()) };
        trace(|| format!("cloud deleted {} {rel}, state {}", i.id, i.state));
        if i.state == NEW || i.state == STUCK {
            return Ok(self.db.remove(i.rid)?);
        }
        if i.dir {
            // Files the user moved out of this folder are gone from the cloud all the same.
            for (rid, dir) in self.db.subtree(i.rid)? {
                if dir {
                    continue;
                }
                let Some(c) = self.db.get(rid)? else { continue };
                let Some(cr) = self.db.path(rid)? else { continue };
                if c.state != NEW
                    && cf::stat(&self.full(&cr)).is_err()
                    && let Some(at) = self.locate(&c)
                {
                    self.drop_moved(&at)?
                }
            }
        }
        // Where it is now, should the user have moved it.
        let rel = if cf::stat(&self.full(&rel)).is_ok_and(|s| s.fid == i.fid || i.fid == 0) {
            rel
        } else {
            self.locate(&i).unwrap_or(rel)
        };
        let p = self.full(&rel);
        let st = match cf::stat(&p) {
            Ok(s) => s,
            _ => return Ok(self.db.remove(i.rid)?),
        };
        // Something else may have taken its place here since: that was not deleted.
        if !st.cloud() || cf::identity(&cf::open_meta(&p, false)?).as_deref() != Some(&*i.id) {
            self.db.remove(i.rid)?;
            self.soon(&rel);
            return Ok(());
        }
        let mut keep = Vec::new();
        let mut content = false;
        // Moved into the folder here, from places where the cloud still has them.
        let mut moved = Vec::new();
        if i.dir {
            let mut own = HashSet::new();
            for (r, _) in self.db.subtree(i.rid)? {
                own.extend(self.db.get(r)?.map(|c| c.id))
            }
            let mut other = |p: &Path, r: &str| {
                let id = cf::open_meta(p, false).ok().and_then(|f| cf::identity(&f)).unwrap_or_default();
                let is = !own.contains(&id) && !matches!(self.db.by_id(&id), Ok(None));
                if is {
                    moved.push(r.to_owned())
                }
                is
            };
            clear(&p, &rel, &mut keep, &mut content, &mut other)?;
        } else if cf::unsent(&p, &st) {
            keep.push(rel.clone());
        } else if st.attrs & cf::RECALL != 0 || st.size == 0 {
            std::fs::remove_file(&p)?;
        } else {
            content = true;
        }
        self.db.remove(i.rid)?;
        if keep.is_empty() && moved.is_empty() {
            if content && self.sh.cfg.recycle {
                crate::shell::recycle(&p)?;
            } else if i.dir {
                std::fs::remove_dir_all(&p)?;
            } else if content {
                std::fs::remove_file(&p)?;
            }
            self.sh.act("Deleted here", &rel);
            return Ok(());
        }
        // Changes that were never uploaded survive, as new files.
        for (k, is_moved) in keep.into_iter().map(|k| (k, false)).chain(moved.into_iter().map(|k| (k, true))) {
            if !is_moved {
                let _ = cf::revert(&self.full(&k));
            }
            let mut up = parent(&k).to_owned();
            while up.len() >= rel.len() && !up.is_empty() {
                let _ = cf::revert(&self.full(&up));
                up = parent(&up).to_owned();
            }
            self.soon(&k);
        }
        Ok(())
    }

    /// A moved file whose item was deleted in the cloud: keep it as a new file if its
    /// content is here, otherwise there is nothing left to keep.
    fn drop_moved(&mut self, at: &str) -> R<()> {
        let p = self.full(at);
        let st = cf::stat(&p)?;
        if st.attrs & cf::RECALL != 0 && !cf::unsent(&p, &st) {
            std::fs::remove_file(&p)?;
            self.sh.act("Deleted here", at);
        } else {
            cf::revert(&p)?;
            self.soon(at);
        }
        Ok(())
    }

    /// Create placeholders for everything that is not on disk yet, folder by folder.
    fn materialize(&mut self) -> R<()> {
        loop {
            let mut st = self.db.c.prepare_cached(TO_CREATE)?;
            let v: Vec<Item> = st
                .query_map([], |r| {
                    Ok(Item {
                        rid: r.get(0)?,
                        id: r.get(1)?,
                        parent: r.get(2)?,
                        name: r.get(3)?,
                        dir: r.get(4)?,
                        size: r.get(5)?,
                        mtime: r.get(6)?,
                        ctime: r.get(7)?,
                        ..Default::default()
                    })
                })?
                .collect::<Result<_, _>>()?;
            drop(st);
            if v.is_empty() {
                return Ok(());
            }
            let mut groups: Vec<(PathBuf, String, Vec<Item>)> = Vec::new();
            let mut last = 0;
            for i in v {
                if i.parent != last {
                    last = i.parent;
                    let rel = self.db.path(i.parent)?.unwrap_or_default();
                    groups.push((self.full(&rel), rel, vec![]));
                }
                let g = groups.last_mut().unwrap();
                if self.busy.contains(&join(&g.1, &i.name).to_lowercase()) {
                    self.db.set_local(i.rid, STUCK, 0)?; // our own upload of it is on its way
                } else {
                    g.2.push(i);
                }
            }
            let next = AtomicUsize::new(0);
            let out = Mutex::new(Vec::new());
            std::thread::scope(|s| {
                for _ in 0..groups.len().min(8) {
                    s.spawn(|| {
                        while let Some((dir, _, items)) = groups.get(next.fetch_add(1, Relaxed)) {
                            if items.is_empty() {
                                continue;
                            }
                            let r = cf::create(dir, items);
                            let mut fids = HashMap::new();
                            if items.len() > 4 {
                                let _ = cf::list(dir, &mut Vec::new(), |s| {
                                    fids.insert(s.name, s.fid);
                                });
                            } else {
                                for i in items {
                                    if let Ok(s) = cf::stat(&dir.join(&i.name)) {
                                        fids.insert(i.name.clone(), s.fid);
                                    }
                                }
                            }
                            let v: Vec<_> = items
                                .iter()
                                .zip(r)
                                .map(|(i, r)| (i.rid, r, fids.get(&i.name).copied().unwrap_or(0)))
                                .collect();
                            out.lock().unwrap().extend(v);
                        }
                    });
                }
            });
            for (rid, r, fid) in out.into_inner().unwrap() {
                if r.is_ok() {
                    self.db.set_local(rid, LOCAL, fid)?;
                    if !self.sh.status.lock().unwrap().problems.is_empty()
                        && let Some(rel) = self.db.path(rid)?
                    {
                        self.sh.status.lock().unwrap().problems.remove(&rel);
                    }
                    continue;
                }
                self.db.set_local(rid, STUCK, 0)?;
                let i = self.db.get(rid)?.unwrap();
                match r.0 as u32 & 0xFFFF {
                    80 | 183 => {
                        if let Err(e) = self.collide(i) {
                            log(format!("collision: {e}"))
                        }
                    }
                    _ => {
                        let rel = self.db.path(rid)?.unwrap_or_default();
                        log(format!("could not create {rel}: {r:?}"));
                        self.problem(&rel, "could not be created on this PC");
                    }
                }
            }
        }
    }

    /// The cloud has an item where this PC already has something.
    fn collide(&mut self, i: Item) -> R<()> {
        let Some(rel) = self.db.path(i.rid)? else { return Ok(()) };
        if self.is_busy(&rel) {
            return Ok(());
        }
        let p = self.full(&rel);
        let st = match cf::stat(&p) {
            Ok(s) => s,
            Err(_) => return Ok(self.db.set_local(i.rid, NEW, 0)?),
        };
        if st.cloud() {
            let id = cf::identity(&cf::open_meta(&p, false)?).unwrap_or_default();
            if id == i.id {
                self.db.set_local(
                    i.rid,
                    if i.dir || st.size == i.size && time::same(st.mtime, i.mtime) || cf::unsent(&p, &st) {
                        LOCAL
                    } else {
                        STALE
                    },
                    st.fid,
                )?;
                // Linked just before a stop: nobody has looked inside yet.
                return if i.dir { self.children(&rel) } else { Ok(()) };
            }
            if self.db.by_id(&id)?.is_some() {
                return Ok(());
            } // about to be moved away
        }
        if i.dir && st.dir() {
            let f = cf::open_meta(&p, true)?;
            if st.cloud() {
                cf::mark(&f, None, Some(&i.id))?
            } else {
                cf::convert(&f, &i.id)?
            }
            self.db.set_local(i.rid, LOCAL, st.fid)?;
            return self.children(&rel);
        }
        if !i.dir && !st.dir() && st.size == i.size && i.hash.is_some() {
            self.start(Job::Adopt { rel, item: i });
            return Ok(());
        }
        self.set_aside(&rel, true)?;
        Ok(self.db.set_local(i.rid, NEW, 0)?)
    }

    /// Changes from the cloud that could not be applied at once.
    fn leftovers(&mut self) -> R<()> {
        let ids: Vec<String> = self
            .db
            .c
            .prepare_cached("SELECT substr(k,7) FROM meta WHERE k LIKE 'again:%' LIMIT 200")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for id in ids {
            let rel = format!("?{id}");
            if !self.is_busy(&rel) {
                self.start(Job::Again { rel, id })
            }
        }
        let v: Vec<(i64, i64)> = self
            .db
            .c
            .prepare_cached(UNFINISHED)?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        for (rid, state) in v {
            match state {
                STALE => self.refresh(rid)?,
                STUCK => {
                    if let Some(i) = self.db.get(rid)? {
                        self.collide(i)?
                    }
                }
                _ => {}
            }
        }
        self.materialize()
    }
}

/// Delete what is safe to delete below `dir`: files whose content is only in the
/// cloud. Reports unsent changes, and whether real content is left. What `other` says yes to stays as it is.
fn clear(
    dir: &Path,
    rel: &str,
    keep: &mut Vec<String>,
    content: &mut bool,
    other: &mut dyn FnMut(&Path, &str) -> bool,
) -> std::io::Result<()> {
    let mut v = Vec::new();
    cf::list(dir, &mut Vec::new(), |s| v.push(s))?;
    for s in v {
        let (p, r) = (dir.join(&s.name), join(rel, &s.name));
        if s.link() {
            keep.push(r);
        } else if s.cloud() && other(&p, &r) {
        } else if s.dir() {
            if !s.cloud() {
                keep.push(r.clone())
            }
            clear(&p, &r, keep, content, other)?;
        } else if cf::unsent(&p, &s) {
            if !rules::ignored(&s.name) {
                keep.push(r)
            }
        } else if s.attrs & cf::RECALL != 0 {
            std::fs::remove_file(&p)?;
        } else {
            *content = true;
        }
    }
    Ok(())
}

/// Every path where disk and database disagree.
pub fn scan(root: &Path, dbfile: &Path, from: &[String]) -> Result<Vec<String>, String> {
    cf::list(root, &mut Vec::new(), |_| ()).map_err(|e| e.to_string())?;
    let db = Db::open(dbfile).map_err(|e| e.to_string())?;
    let start = from.iter().filter_map(|f| Some((db.at(f).ok()??.rid, f.clone()))).collect();
    drop(db);
    let work = Mutex::new((start, 0usize)) as Mutex<(Vec<(i64, String)>, usize)>;
    let wake = Condvar::new();
    let out = Mutex::new(Vec::new());
    let bad = Mutex::new(None::<String>);
    let n = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
    std::thread::scope(|s| {
        for _ in 0..n {
            s.spawn(|| {
                let db = match Db::open(dbfile) {
                    Ok(d) => d,
                    Err(e) => return *bad.lock().unwrap() = Some(e.to_string()),
                };
                let mut buf = Vec::new();
                loop {
                    let (rid, rel) = {
                        let mut g = work.lock().unwrap();
                        loop {
                            if let Some(x) = g.0.pop() {
                                g.1 += 1;
                                break x;
                            }
                            if g.1 == 0 {
                                return;
                            }
                            g = wake.wait(g).unwrap();
                        }
                    };
                    let mut dirs = Vec::new();
                    let mut diff = Vec::new();
                    let kids = db.children(rid).unwrap_or_default();
                    let mut by: HashMap<String, &Item> = kids.iter().map(|i| (i.name.to_lowercase(), i)).collect();
                    let r = cf::list(&root.join(&rel), &mut buf, |s| {
                        if rules::ignored(&s.name) {
                            return;
                        }
                        match by.remove(&s.name.to_lowercase()) {
                            Some(i) => {
                                let pin = s.attrs & (cf::PINNED | cf::UNPINNED);
                                let away = s.attrs & cf::RECALL != 0;
                                let fine = s.in_sync()
                                    && s.fid == i.fid
                                    && s.name == i.name
                                    && s.dir() == i.dir
                                    && i.state == LOCAL
                                    && (s.dir()
                                        || !(pin == cf::PINNED && away)
                                            && !(pin == cf::UNPINNED && !away && s.size > 0));
                                if !fine {
                                    diff.push(join(&rel, &s.name))
                                }
                                if s.dir() && i.dir {
                                    dirs.push((i.rid, join(&rel, &s.name)))
                                }
                            }
                            None => diff.push(join(&rel, &s.name)),
                        }
                    });
                    // A folder that cannot be read is not an empty folder.
                    if r.is_ok() {
                        diff.extend(by.values().filter(|i| i.state == LOCAL).map(|i| join(&rel, &i.name)))
                    }
                    if !diff.is_empty() {
                        out.lock().unwrap().extend(diff)
                    }
                    let mut g = work.lock().unwrap();
                    g.0.extend(dirs);
                    g.1 -= 1;
                    drop(g);
                    wake.notify_all();
                }
            });
        }
    });
    match bad.into_inner().unwrap() {
        Some(e) => Err(e),
        None => Ok(out.into_inner().unwrap()),
    }
}
