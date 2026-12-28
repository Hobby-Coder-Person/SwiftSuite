//! Content on demand: a program reads a placeholder, Windows asks us for the bytes.
use crate::db::Db;
use crate::graph::{Error, Graph, Res};
use crate::hash::QuickXor;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::CloudFilters::*;
use windows_core::PCWSTR;

struct Job {
    conn: CF_CONNECTION_KEY,
    transfer: i64,
    request: i64,
    id: String,
    fid: i64,
    size: i64,
    offset: i64,
    len: i64,
    cancel: Arc<AtomicBool>,
}

pub struct Hydrator {
    root: std::path::PathBuf,
    graph: Arc<Graph>,
    db: Mutex<Db>,
    queue: Mutex<Vec<Job>>,
    wake: Condvar,
    live: Mutex<HashMap<(i64, i64, i64), Arc<AtomicBool>>>,
    /// Files with damaged content on disk: nothing is added to them until it is dropped.
    damaged: Arc<Mutex<HashSet<String>>>,
    pub busy: AtomicUsize,
    pub done: AtomicUsize,
    /// Told when the end of a file has arrived.
    pub arrived: std::sync::OnceLock<Box<dyn Fn(&str) + Send + Sync>>,
}

/// Files read at the same time.
const WORKERS: usize = 12;
/// Parts of one large file read at the same time, and their size.
const PARTS: usize = 6;
const PART: i64 = 8 << 20;
/// The most handed to Windows at once. Its cost is per call, about 12 ms, whatever the size.
const PIECE: usize = 1 << 22;

pub struct Connection(CF_CONNECTION_KEY);
impl Drop for Connection {
    fn drop(&mut self) {
        let _ = unsafe { CfDisconnectSyncRoot(self.0) };
    }
}

pub fn connect(root: &Path, graph: Arc<Graph>, db: Db) -> std::io::Result<(Connection, Arc<Hydrator>)> {
    let hy = Arc::new(Hydrator {
        root: root.into(),
        graph,
        db: Mutex::new(db),
        queue: Default::default(),
        wake: Condvar::new(),
        live: Default::default(),
        damaged: Default::default(),
        busy: AtomicUsize::new(0),
        done: AtomicUsize::new(0),
        arrived: Default::default(),
    });
    for _ in 0..WORKERS {
        let hy = hy.clone();
        std::thread::spawn(move || hy.work());
    }
    let cb = |t, f| CF_CALLBACK_REGISTRATION { Type: t, Callback: f };
    let table = [
        cb(CF_CALLBACK_TYPE_FETCH_DATA, Some(on_fetch as _)),
        cb(CF_CALLBACK_TYPE_CANCEL_FETCH_DATA, Some(on_cancel as _)),
        cb(CF_CALLBACK_TYPE_NONE, None),
    ];
    let w = crate::cf::wide(root);
    // The callbacks can come until the very end of the process, so this reference is never given back.
    let ctx = Arc::into_raw(hy.clone()) as *const core::ffi::c_void;
    let k = unsafe { CfConnectSyncRoot(PCWSTR(w.as_ptr()), table.as_ptr(), Some(ctx), CF_CONNECT_FLAG_NONE) }
        .map_err(std::io::Error::other)?;
    Ok((Connection(k), hy))
}

unsafe extern "system" fn on_fetch(info: *const CF_CALLBACK_INFO, p: *const CF_CALLBACK_PARAMETERS) {
    unsafe {
        let (i, d) = (&*info, &(*p).Anonymous.FetchData);
        let hy = &*(i.CallbackContext as *const Hydrator);
        let id = String::from_utf8_lossy(std::slice::from_raw_parts(
            i.FileIdentity as *const u8,
            i.FileIdentityLength as usize,
        ))
        .into_owned();
        let cancel = Arc::new(AtomicBool::new(false));
        hy.live.lock().unwrap().insert((i.TransferKey, d.RequiredFileOffset, d.RequiredLength), cancel.clone());
        hy.queue.lock().unwrap().push(Job {
            conn: i.ConnectionKey,
            transfer: i.TransferKey,
            request: i.RequestKey,
            id,
            fid: i.FileId,
            size: i.FileSize,
            offset: d.RequiredFileOffset,
            len: d.RequiredLength,
            cancel,
        });
        hy.wake.notify_one();
    }
}

unsafe extern "system" fn on_cancel(info: *const CF_CALLBACK_INFO, p: *const CF_CALLBACK_PARAMETERS) {
    unsafe {
        let i = &*info;
        let c = (*p).Anonymous.Cancel.Anonymous.FetchData;
        let hy = &*(i.CallbackContext as *const Hydrator);
        // Only a cancel that covers the whole request stops it; a smaller one means another reader still waits.
        for ((t, o, l), f) in hy.live.lock().unwrap().iter() {
            if *t == i.TransferKey && c.FileOffset <= *o && (c.Length < 0 || c.FileOffset + c.Length >= o + l) {
                f.store(true, Relaxed);
            }
        }
    }
}

fn transfer(j: &Job, status: NTSTATUS, offset: i64, data: Option<&[u8]>, len: i64) -> windows_core::Result<()> {
    let info = CF_OPERATION_INFO {
        StructSize: size_of::<CF_OPERATION_INFO>() as u32,
        Type: CF_OPERATION_TYPE_TRANSFER_DATA,
        ConnectionKey: j.conn,
        TransferKey: j.transfer,
        RequestKey: j.request,
        ..Default::default()
    };
    let mut p = CF_OPERATION_PARAMETERS {
        ParamSize: (std::mem::offset_of!(CF_OPERATION_PARAMETERS, Anonymous) + size_of::<CF_OPERATION_PARAMETERS_0_0>())
            as u32,
        ..Default::default()
    };
    p.Anonymous.TransferData = CF_OPERATION_PARAMETERS_0_0 {
        Flags: CF_OPERATION_TRANSFER_DATA_FLAG_NONE,
        CompletionStatus: status,
        Buffer: data.map_or(std::ptr::null(), |d| d.as_ptr() as _),
        Offset: offset,
        Length: len,
    };
    unsafe { CfExecute(&info, &mut p) }
}

impl Hydrator {
    fn work(&self) {
        loop {
            let j = {
                let mut q = self.queue.lock().unwrap();
                loop {
                    if !q.is_empty() {
                        break q.remove(0);
                    }
                    q = self.wake.wait(q).unwrap();
                }
            };
            self.busy.fetch_add(1, Relaxed);
            let r = self.fetch(&j);
            self.live.lock().unwrap().remove(&(j.transfer, j.offset, j.len));
            if let Err((e, from)) = r
                && !j.cancel.load(Relaxed)
            {
                crate::log(format!("download of {} failed: {e}", j.id));
                let st = match e {
                    Error::Auth(_) => STATUS_CLOUD_FILE_AUTHENTICATION_FAILED,
                    Error::Net(_) => STATUS_CLOUD_FILE_NETWORK_UNAVAILABLE,
                    _ => STATUS_CLOUD_FILE_UNSUCCESSFUL,
                };
                let _ = transfer(&j, st, from, None, j.offset + j.len - from);
            }
            self.done.fetch_add(1, Relaxed);
            self.busy.fetch_sub(1, Relaxed);
        }
    }

    /// Windows would keep the pieces it has and only ask for the rest. Drop them, so
    /// the next reader starts from nothing.
    fn drop_content(&self, j: &Job) {
        self.damaged.lock().unwrap().insert(j.id.clone());
        let (d, id, root, fid) = (self.damaged.clone(), j.id.clone(), self.root.clone(), j.fid);
        std::thread::spawn(move || {
            for _ in 0..600 {
                let Some(path) = crate::cf::path_of_fid(&root, fid) else { break };
                match crate::cf::dehydrate(&path) {
                    Ok(()) => break,
                    Err(e) => crate::log(format!("dropping damaged content of {}: {e}", path.display())),
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            d.lock().unwrap().remove(&id);
        });
    }

    /// On failure also says from where on data is missing.
    fn fetch(&self, j: &Job) -> Result<(), (Error, i64)> {
        if self.damaged.lock().unwrap().contains(&j.id) {
            return Err((Error::Local("waiting for damaged content to be dropped".into()), j.offset));
        }
        let rel = {
            let db = self.db.lock().unwrap();
            db.by_id(&j.id).ok().flatten().and_then(|i| db.path(i.rid).ok().flatten()).unwrap_or_default()
        };
        let shown = self.graph.moving(&rel, false, j.size);
        shown.1.done.store(j.offset, Relaxed);
        let whole = j.offset == 0 && j.len >= j.size;
        let want = whole
            .then(|| {
                self.db.lock().unwrap().by_id(&j.id).ok().flatten().filter(|i| i.size == j.size).and_then(|i| i.hash)
            })
            .flatten();
        let url = self.graph.content_url(&j.id).map_err(|e| (e, j.offset))?;
        let sent = AtomicI64::new(0);
        let gone = || Error::Local("cancelled".into());
        // The last piece is held back until the hash of the whole file is right, so
        // a damaged download never counts as complete.
        let end = j.offset + j.len;
        let give = |at: i64, d: &[u8]| -> Res<()> {
            if j.cancel.load(Relaxed) {
                return Err(gone());
            }
            transfer(j, STATUS_SUCCESS, at, Some(d), d.len() as i64).map_err(|e| Error::Local(e.to_string()))?;
            let n = sent.fetch_add(d.len() as i64, Relaxed) + d.len() as i64;
            shown.1.done.fetch_add(d.len() as i64, Relaxed);
            let _ = unsafe { CfReportProviderProgress(j.conn, j.transfer, j.len, n) };
            Ok(())
        };
        let parts = (j.len + PART - 1) / PART;
        let next = AtomicI64::new(0);
        let total = Mutex::new((QuickXor::default(), None::<(i64, Vec<u8>)>, None::<Error>));
        let run = || {
            loop {
                let n = next.fetch_add(1, Relaxed);
                if n >= parts || total.lock().unwrap().2.is_some() {
                    return;
                }
                let at = j.offset + n * PART;
                let len = PART.min(end - at);
                let mut hash = QuickXor::default();
                let mut held = None;
                let r = self.graph.read_range(&url, at, len, j.size, PIECE, &mut |o, d| {
                    if want.is_some() {
                        hash.update_at(o as u64, d);
                        if o + d.len() as i64 == end {
                            held = Some((o, d.to_vec()));
                            return Ok(());
                        }
                    }
                    give(o, d)
                });
                let mut t = total.lock().unwrap();
                t.0.merge(&hash);
                if held.is_some() {
                    t.1 = held
                }
                if let Err(e) = r {
                    t.2.get_or_insert(e);
                }
            }
        };
        std::thread::scope(|s| {
            for _ in 1..(parts as usize).min(PARTS) {
                s.spawn(run);
            }
            run();
        });
        let (hash, held, e) = total.into_inner().unwrap();
        if let Some(e) = e {
            return Err((e, j.offset));
        }
        if let Some((o, d)) = held {
            if want.is_some_and(|w| w != hash.finish()) {
                if sent.load(Relaxed) > 0 {
                    self.drop_content(j)
                }
                return Err((Error::Local("the content does not match its hash".into()), o));
            }
            give(o, &d).map_err(|e| (e, o))?;
        }
        if end >= j.size
            && !rel.is_empty()
            && let Some(f) = self.arrived.get()
        {
            f(&rel)
        }
        Ok(())
    }
}
