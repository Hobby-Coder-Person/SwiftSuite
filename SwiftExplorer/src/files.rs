//! Copying, moving and deleting, done by us rather than by the shell.
//!
//! Rules that keep data safe:
//! - Nothing that exists is written over unless the answer was "replace".
//! - A replacement is copied under a temporary name first and then swapped in,
//!   so a failed or cancelled copy leaves the old file as it was.
//! - A moved file is deleted only after its copy is complete.
//! - Links are copied, moved and deleted as links; their targets are not touched.
use crate::archive;
use crate::engine::{self, extended};
use crate::jobs::{self, Look};
use crate::shell::{self, Op, OpDone, Pidl, Undo, join, split};
use std::collections::{HashMap, HashSet};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows_core::{Error, HRESULT, PCWSTR, Result};

const DIR: u32 = 0x10;
const READONLY: u32 = 1;
/// Larger files are copied one at a time; parallel copies only help small ones.
const BIG: u64 = 16 << 20;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Act {
    Copy,
    Move,
    Delete,
    /// Only handed to the administrator copy of this program.
    Recycle,
}
/// What to do when the name is taken.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Names {
    Ask,
    /// "name - Copy", for a copy beside the original.
    Copy,
    /// A rename: never merges folders or replaces files.
    Rename,
}
#[derive(Clone, Debug)]
pub struct Task {
    pub src: String,
    pub dst: String,
    pub names: Names,
    pub pick: Option<Pick>,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Pick {
    Replace,
    Skip,
    Both,
}
#[derive(Clone, Debug, Default)]
pub struct Side {
    pub path: String,
    pub size: u64,
    pub time: i64,
    pub dir: bool,
}
#[derive(Clone, Debug)]
pub struct Clash {
    pub src: Side,
    pub dst: Side,
    /// False between a file and a folder, and for renames.
    pub can_replace: bool,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum What {
    Copy,
    Move,
    Delete,
    Create,
    Read,
    /// From the cloud, to have it here.
    Download,
    /// Something in a zip, or the whole of it.
    Zip,
    /// The destination is inside the folder being copied.
    Inside,
    /// A folder Windows needs.
    Vital,
    /// Not enough room: bytes needed, bytes free.
    Space(u64, u64),
}
#[derive(Clone, Debug)]
pub struct Trouble {
    pub what: What,
    pub path: String,
    pub error: Error,
    /// Programs that have the file open.
    pub who: Vec<String>,
    /// Administrator rights might help.
    pub admin: bool,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Answer {
    Retry,
    Skip,
    SkipAll,
    Admin,
    Cancel,
}
/// Whoever answers questions: a window, or a script in tests.
pub trait Ui: Sync {
    /// One answer per clash, or None to cancel everything.
    fn clashes(&self, c: &[Clash]) -> Option<Vec<Pick>>;
    fn trouble(&self, t: &Trouble) -> Answer;
    fn confirm(&self, c: &Confirm) -> bool;
}
pub enum Confirm<'a> {
    Recycle(&'a [String]),
    Destroy(&'a [String], Why),
    /// The type of a file changes: old and new ending.
    Ending(&'a str, &'a str),
    /// The drive it moves to has no room for the extra data stored with it.
    Extras(&'a str),
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Why {
    Asked,
    /// It cannot go to the Recycle Bin.
    NoBin,
}

/// Progress, readable from another thread at any time.
#[derive(Default)]
pub struct Live {
    pub files: AtomicU64,
    pub all_files: AtomicU64,
    pub bytes: AtomicU64,
    pub all_bytes: AtomicU64,
    /// The totals are known.
    pub counted: AtomicBool,
    /// A file is coming from the cloud. The totals are about that, and it can't pause.
    pub fetching: AtomicBool,
    pub paused: AtomicBool,
    pub cancel: Arc<AtomicBool>,
    pub head: Mutex<String>,
    pub name: Mutex<String>,
}
impl Live {
    pub fn stopped(&self) -> bool {
        self.cancel.load(Relaxed)
    }
    /// Wait while paused. False when cancelled.
    pub fn go(&self) -> bool {
        while self.paused.load(Relaxed) && !self.stopped() {
            std::thread::sleep(Duration::from_millis(30));
        }
        !self.stopped()
    }
}

#[derive(Default)]
pub struct Outcome {
    pub undo: Vec<Undo>,
    pub created: Vec<String>,
    /// Left for a copy of this program with administrator rights.
    pub admin: Vec<(Act, Task)>,
    pub skipped: u64,
    pub error: Option<Error>,
    /// Source folders that should go once the administrator part is done.
    pub leftover: Vec<String>,
    /// Our own folder that things from a zip or a phone wait in. For undoing,
    /// what is moved out of it was copied.
    pub stage: Option<String>,
}

// ---------------------------------------------------------------- small helpers

/// A path for std, in the form without a length limit.
pub fn long(p: &str) -> PathBuf {
    let w = extended(p);
    std::ffi::OsString::from_wide(&w[..w.len() - 1]).into()
}
/// An error from a Windows error number.
pub fn err(c: u32) -> Error {
    Error::from(HRESULT((0x8007_0000 | c) as i32))
}
fn code(e: &Error) -> u32 {
    let c = e.code().0 as u32;
    if c >> 16 == 0x8007 { c & 0xffff } else { c }
}
fn win(e: std::io::Error) -> Error {
    e.raw_os_error().map_or_else(|| Error::new(E_FAIL, e.to_string()), |c| err(c as u32))
}
fn taken(e: &Error) -> bool {
    matches!(code(e), 80 | 183)
}
#[derive(Clone, Copy, Debug)]
pub struct Meta {
    pub attrs: u32,
    pub size: u64,
    pub time: i64,
    pub made: i64,
    pub link: bool,
}
impl Meta {
    pub fn dir(&self) -> bool {
        self.attrs & DIR != 0
    }
}
pub fn meta(p: &str) -> Result<Meta> {
    let m = std::fs::symlink_metadata(long(p)).map_err(win)?;
    Ok(Meta {
        attrs: m.file_attributes(),
        size: if m.file_attributes() & DIR != 0 { 0 } else { m.file_size() },
        time: m.last_write_time() as i64,
        made: m.creation_time() as i64,
        link: m.is_symlink(),
    })
}
/// A new empty folder of ours for opening copies from. Those of earlier days
/// are cleared out.
pub fn temp_dir(kind: &str) -> Result<String> {
    let base = join(&join(std::env::temp_dir().to_string_lossy().trim_end_matches('\\'), "SwiftExplorer"), kind);
    let old = std::time::SystemTime::now() - Duration::from_secs(3 * 86400);
    for e in std::fs::read_dir(long(&base)).into_iter().flatten().flatten() {
        if e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t < old)
            && e.file_name().to_string_lossy().starts_with("open-")
        {
            clear(&e.path());
        }
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let d = join(&base, &format!("open-{}-{now}", std::process::id()));
    std::fs::create_dir_all(long(&d)).map_err(win)?;
    Ok(d)
}
/// Our own copies are read-only, which has to go first.
fn clear(d: &std::path::Path) {
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let Ok(t) = e.file_type() else { continue };
        if t.is_dir() {
            clear(&e.path());
        } else if !t.is_symlink() {
            let _ = set_attrs(&e.path().to_string_lossy(), 0);
            let _ = std::fs::remove_file(e.path());
        }
    }
    let _ = std::fs::remove_dir(d);
}
/// Put an earlier version of a file back, or beside the present one. The
/// present one goes to the Recycle Bin, once the copy is complete.
pub fn restore(look: Option<Look>, from: String, to: String, beside: bool) -> OpDone {
    let work = move |ui: &dyn Ui, live: &Live| {
        let out = Mutex::new(Outcome::default());
        let dir = meta(&from).is_ok_and(|m| m.dir());
        let (d, name) = split(&to).unwrap_or_default();
        let (stem, ext) = name.rfind('.').filter(|&p| p > 0 && !dir).map_or((&name[..], ""), |p| name.split_at(p));
        let copy = shell::free_name(&d, &format!("{stem} (earlier version)"), ext);
        *live.head.lock().unwrap() = format!("Restoring {}", count_of(std::slice::from_ref(&to)));
        run(Act::Copy, vec![Task { src: from, dst: copy.clone(), names: Names::Ask, pick: None }], ui, live, &out);
        if out.lock().unwrap().error.is_none() && !live.stopped() && !beside && meta(&copy).is_ok() {
            if meta(&to).is_ok() {
                let r = shell::recycle(std::slice::from_ref(&to), &live.cancel, &|_| {});
                out.lock().unwrap().undo.extend(r.undo);
            }
            // Still there if it could not be recycled; then the copy stays beside it.
            if meta(&to).is_err() {
                let r = rename(&copy, &to, MOVE_FILE_FLAGS(0));
                let mut o = out.lock().unwrap();
                match r {
                    Ok(()) => {
                        // Undone from the last step back: this one goes, then the other returns.
                        o.undo.retain(|u| !matches!(u, Undo::Remove { at } if *at == copy));
                        o.undo.push(Undo::Remove { at: to.clone() });
                        o.created = vec![to.clone()];
                    }
                    Err(e) => o.error = Some(e),
                }
            } else {
                out.lock().unwrap().error = Some(Error::new(
                    E_FAIL,
                    "The present file could not be moved to the Recycle Bin, so the earlier version was saved beside it.",
                ));
            }
        }
        let o = out.into_inner().unwrap();
        OpDone { undo: o.undo, created: o.created, error: o.error.or(live.stopped().then(|| err(1223))) }
    };
    match look {
        Some(l) => jobs::run(l, move |ui, live| work(ui, live)),
        None => work(&Quiet, &Live::default()),
    }
}
/// The one true path of something, whatever drive letter or link leads to it.
fn real(p: &str) -> Option<String> {
    std::fs::canonicalize(long(p)).ok().map(|p| p.to_string_lossy().trim_end_matches('\\').to_lowercase())
}
fn file_id(p: &str) -> Option<(u32, u64)> {
    unsafe {
        let h = CreateFileW(
            PCWSTR(extended(p).as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .ok()?;
        let mut i = BY_HANDLE_FILE_INFORMATION::default();
        let r = GetFileInformationByHandle(h, &mut i);
        let _ = CloseHandle(h);
        r.ok().map(|_| (i.dwVolumeSerialNumber, (i.nFileIndexHigh as u64) << 32 | i.nFileIndexLow as u64))
    }
}
/// Two names for one place. When in doubt, true for equal file numbers.
pub fn same_place(a: &str, b: &str) -> bool {
    match (real(a), real(b)) {
        (Some(a), Some(b)) => a == b,
        _ => file_id(a).is_some_and(|x| Some(x) == file_id(b)),
    }
}
/// A drive or a network share, which is never deleted or moved.
pub fn is_root(p: &str) -> bool {
    let p = p.trim_end_matches('\\');
    match p.strip_prefix(r"\\") {
        Some(r) => r.split('\\').filter(|s| !s.is_empty()).count() < 3,
        None => p.len() < 4,
    }
}
pub fn set_attrs(p: &str, a: u32) -> Result<()> {
    unsafe {
        SetFileAttributesW(PCWSTR(extended(p).as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(if a == 0 { 0x80 } else { a }))
    }
}
/// Test builds can only move or delete what the tests made themselves.
#[inline]
pub fn fence(p: &str) {
    #[cfg(test)]
    assert!(
        p.contains(r"\swx_") || bin_note(p).is_some_and(|_| bin_origin(p).is_some_and(|o| o.contains(r"\swx_"))),
        "test tried to change {p}"
    );
    let _ = p;
}
/// Also allows what is inside a recycled folder.
fn fence_inside(p: &str) {
    if !p.to_lowercase().contains(r"\$recycle.bin\") {
        fence(p);
    }
}
fn rename(a: &str, b: &str, how: MOVE_FILE_FLAGS) -> Result<()> {
    fence(a);
    unsafe { MoveFileExW(PCWSTR(extended(a).as_ptr()), PCWSTR(extended(b).as_ptr()), how) }
}
/// Swap `a` in for the existing file `b`.
fn rename_over(a: &str, b: &str) -> Result<()> {
    let old = meta(b).map(|m| m.attrs).unwrap_or(0);
    if old & READONLY != 0 {
        set_attrs(b, old & !READONLY & 0x27)?;
    }
    let r = rename(a, b, MOVEFILE_REPLACE_EXISTING);
    if r.is_err() && old & READONLY != 0 {
        let _ = set_attrs(b, old & 0x27);
    }
    r
}
/// Delete one file, link or empty folder. A link's target stays.
fn remove(p: &str, m: &Meta) -> Result<()> {
    fence_inside(p);
    let w = extended(p);
    let go = || unsafe { if m.dir() { RemoveDirectoryW(PCWSTR(w.as_ptr())) } else { DeleteFileW(PCWSTR(w.as_ptr())) } };
    match go() {
        Err(e) if code(&e) == 5 && m.attrs & READONLY != 0 => {
            set_attrs(p, m.attrs & 0x26)?;
            go().inspect_err(|_| {
                let _ = set_attrs(p, m.attrs & 0x27);
            })
        }
        Err(e) if matches!(code(&e), 2 | 3) => Ok(()), // already gone
        r => r,
    }
}
/// "a (2).txt" or "a - Copy.txt"; `n` counts tries from 1.
pub fn variant(p: &str, dir: bool, names: Names, n: u32) -> String {
    let (d, name) = split(p).unwrap_or_default();
    let at = if dir { name.len() } else { name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len()) };
    let (stem, ext) = name.split_at(at);
    join(
        &d,
        &match (names, n) {
            (Names::Copy, 1) => format!("{stem} - Copy{ext}"),
            (Names::Copy, n) => format!("{stem} - Copy ({n}){ext}"),
            (_, n) => format!("{stem} ({}){ext}", n + 1),
        },
    )
}

/// The information file that goes with an item in the Recycle Bin.
pub fn bin_note(p: &str) -> Option<String> {
    let (d, n) = split(p)?;
    let r = n.get(..2).filter(|r| r.eq_ignore_ascii_case("$R")).map(|_| &n[2..])?;
    d.to_lowercase().contains(r"\$recycle.bin\").then(|| join(&d, &format!("$I{r}")))
}
/// Where an item in the Recycle Bin came from.
pub fn bin_origin(p: &str) -> Option<String> {
    let b = std::fs::read(long(&bin_note(p)?)).ok()?;
    let at = match b.first()? {
        2 => 28,
        1 => 24,
        _ => return None,
    };
    let w: Vec<u16> =
        b.get(at..)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
    Some(String::from_utf16_lossy(&w)).filter(|s| split(s).is_some_and(|x| !x.1.is_empty()))
}

/// When it was deleted.
pub fn bin_time(p: &str) -> Option<i64> {
    let b = std::fs::read(long(&bin_note(p)?)).ok()?;
    Some(i64::from_le_bytes(b.get(16..24)?.try_into().ok()?))
}

/// Programs that have a file open.
fn users_of(paths: &[&str]) -> Vec<String> {
    use windows::Win32::System::RestartManager::*;
    unsafe {
        let mut s = 0;
        let mut key = [0u16; 33];
        if RmStartSession(&mut s, None, windows_core::PWSTR(key.as_mut_ptr())).is_err() {
            return vec![];
        }
        let w: Vec<Vec<u16>> = paths.iter().map(|p| engine::wide(p)).collect();
        let v: Vec<PCWSTR> = w.iter().map(|w| PCWSTR(w.as_ptr())).collect();
        let mut out = vec![];
        if RmRegisterResources(s, Some(&v), None, None).is_ok() {
            let mut info = vec![RM_PROCESS_INFO::default(); 16];
            let (mut need, mut n, mut why) = (0, 16, 0);
            if RmGetList(s, &mut need, &mut n, Some(info.as_mut_ptr()), &mut why).is_ok() {
                for i in &info[..n as usize] {
                    let l = i.strAppName.iter().position(|&c| c == 0).unwrap_or(0);
                    let name = String::from_utf16_lossy(&i.strAppName[..l]);
                    if !name.is_empty() && !out.contains(&name) {
                        out.push(name);
                    }
                }
            }
        }
        let _ = RmEndSession(s);
        out
    }
}

/// Runs with more rights than the user's other programs have.
pub fn raised() -> bool {
    use windows::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION_TYPE, TOKEN_QUERY, TokenElevationType, TokenElevationTypeFull,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut t = Default::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut t).is_err() {
            return false;
        }
        let (mut kind, mut n) = (TOKEN_ELEVATION_TYPE::default(), 0);
        let ok =
            GetTokenInformation(t, TokenElevationType, Some(&raw mut kind as _), size_of_val(&kind) as u32, &mut n)
                .is_ok();
        let _ = CloseHandle(t);
        ok && kind == TokenElevationTypeFull
    }
}
pub fn elevated() -> bool {
    unsafe { windows::Win32::UI::Shell::IsUserAnAdmin().as_bool() }
}

/// How many files to work on at once.
fn lanes(dirs: &[&str]) -> usize {
    let n = std::thread::available_parallelism().map_or(4, |c| c.get()).clamp(2, 8);
    dirs.iter()
        .map(|d| match drive_kind(d) {
            Some(true) => 1, // moving heads
            Some(false) => n,
            None => 4, // network and unknown
        })
        .min()
        .unwrap_or(1)
}
/// Some(true) for a hard disk, Some(false) for an SSD.
fn drive_kind(p: &str) -> Option<bool> {
    use windows::Win32::System::Ioctl::*;
    if p.as_bytes().get(1) != Some(&b':') {
        return None;
    }
    unsafe {
        let h = CreateFileW(
            PCWSTR(engine::wide(&format!(r"\\.\{}", &p[..2])).as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .ok()?;
        let q = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageDeviceSeekPenaltyProperty,
            QueryType: PropertyStandardQuery,
            ..Default::default()
        };
        let mut d = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
        let mut n = 0;
        let r = windows::Win32::System::IO::DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&q as *const _ as _),
            size_of_val(&q) as u32,
            Some(&mut d as *mut _ as _),
            size_of_val(&d) as u32,
            Some(&mut n),
            None,
        );
        let _ = CloseHandle(h);
        r.ok().map(|_| d.IncursSeekPenalty != 0)
    }
}
pub fn free_space(dir: &str) -> Option<u64> {
    let mut f = 0;
    unsafe { GetDiskFreeSpaceExW(PCWSTR(extended(dir).as_ptr()), Some(&mut f), None, None).ok().map(|_| f) }
}

/// Permissions set by hand on a file that is being replaced stay with its name.
fn keep_rights(old: &str, new: &str) {
    use windows::Win32::Security::Authorization::*;
    use windows::Win32::Security::*;
    unsafe {
        let (mut acl, mut sd) = (std::ptr::null_mut(), PSECURITY_DESCRIPTOR::default());
        if GetNamedSecurityInfoW(
            PCWSTR(extended(old).as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut acl),
            None,
            &mut sd,
        )
        .is_err()
        {
            return;
        }
        let mut c = SECURITY_DESCRIPTOR_CONTROL::default();
        let mut rev = 0;
        let closed = GetSecurityDescriptorControl(sd, &mut c.0, &mut rev).is_ok() && c.0 & SE_DACL_PROTECTED.0 != 0;
        let own = !acl.is_null()
            && (0..(*acl).AceCount as u32).any(|i| {
                let mut a = std::ptr::null_mut();
                GetAce(acl, i, &mut a).is_ok() && (*(a as *const ACE_HEADER)).AceFlags & 0x10 == 0
            });
        if closed || own {
            let kind = DACL_SECURITY_INFORMATION
                | if closed { PROTECTED_DACL_SECURITY_INFORMATION } else { UNPROTECTED_DACL_SECURITY_INFORMATION };
            let _ = SetNamedSecurityInfoW(
                PCWSTR(extended(new).as_ptr()),
                SE_FILE_OBJECT,
                kind,
                None,
                None,
                Some(acl),
                None,
            );
        }
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
}

// ---------------------------------------------------------------- the engine

/// A folder, or anything a move may be able to rename in one step.
struct Node {
    src: String,
    dst: String,
    names: Names,
    pick: Option<Pick>,
    /// Chosen by the user, so it is selected afterwards.
    top: bool,
    /// Undo needs to know; false inside a folder that is itself undone.
    record: bool,
    /// On another drive: copy, then delete.
    cross: bool,
}
/// One file or link for the workers.
struct Item {
    n: Node,
    m: Meta,
}
struct Folder {
    src: String,
    dst: String,
    made: bool,
    gone: bool,
    m: Meta,
}
#[derive(Default)]
struct Memory {
    skip: HashSet<u32>,
    admin: bool,
    /// Whether extra data may be lost, once asked.
    extras: Option<bool>,
}

pub struct Job<'a> {
    act: Act,
    ui: &'a dyn Ui,
    live: &'a Live,
    out: &'a Mutex<Outcome>,
    /// Answers given at the start, by where from and where to.
    picks: HashMap<(String, String), Pick>,
    /// What this job itself has put somewhere: never replaced by its own next file.
    wrote: Mutex<HashSet<String>>,
    /// Whether files in a folder can carry extra data.
    streams: Mutex<HashMap<String, bool>>,
    memory: Mutex<Memory>,
    big: Mutex<()>,
    serial: AtomicU64,
}

/// Do `act` to every task. Results are added to `out`.
pub fn run(act: Act, tasks: Vec<Task>, ui: &dyn Ui, live: &Live, out: &Mutex<Outcome>) {
    let mut job = Job {
        act,
        ui,
        live,
        out,
        picks: HashMap::new(),
        wrote: Default::default(),
        streams: Default::default(),
        memory: Default::default(),
        big: Mutex::new(()),
        serial: AtomicU64::new(0),
    };
    let mut nodes = vec![];
    let mut volumes: HashMap<String, Option<u32>> = HashMap::new();
    let mut vol = |p: &str| *volumes.entry(p.to_string()).or_insert_with(|| file_id(p).map(|x| x.0));
    for t in tasks {
        if live.stopped() {
            return;
        }
        if act != Act::Copy && (is_root(&t.src) || shell::vital(&t.src)) {
            job.trouble(What::Vital, &t.src, err(5), &[]);
            continue;
        }
        let mut cross = act == Act::Copy;
        if act != Act::Delete {
            let (from, to) = (split(&t.src).unwrap_or_default().0, split(&t.dst).unwrap_or_default().0);
            let folder = meta(&t.src).is_ok_and(|m| m.dir() && !m.link);
            if folder
                && let (Some(a), Some(b)) = (real(&t.src), real(&to))
                && format!("{b}\\").starts_with(&format!("{a}\\"))
            {
                job.trouble(What::Inside, &t.src, Error::from(E_INVALIDARG), &[]);
                continue;
            }
            // Renaming an online-only file out of OneDrive would strand it, so
            // whatever leaves the synced folder is copied (and downloaded).
            cross |= vol(&from) != vol(&to) || crate::cloud::in_sync_root(&t.src) && !crate::cloud::in_sync_root(&to); // the new name does not exist yet
        }
        nodes.push(Node { src: t.src, dst: t.dst, names: t.names, pick: t.pick, top: true, record: true, cross });
    }
    if act != Act::Delete {
        let found = job.find_clashes(&nodes);
        if !found.is_empty() {
            match ui.clashes(&found) {
                Some(p) => {
                    job.picks = found
                        .iter()
                        .zip(p)
                        .map(|(c, p)| ((c.src.path.to_lowercase(), c.dst.path.to_lowercase()), p))
                        .collect()
                }
                None => {
                    out.lock().unwrap().error = Some(err(183));
                    live.cancel.store(true, Relaxed);
                }
            }
        }
    }
    if !live.stopped() {
        job.work(nodes);
    }
}

impl Job<'_> {
    /// Ask what to do about a failure, unless that was already answered.
    fn trouble(&self, what: What, path: &str, error: Error, touching: &[&str]) -> Answer {
        let c = code(&error);
        let mut m = self.memory.lock().unwrap();
        if self.live.stopped() {
            return Answer::Cancel;
        }
        let who = if matches!(c, 5 | 32 | 33) { users_of(touching) } else { vec![] };
        let admin = matches!(c, 5 | 1314) && who.is_empty() && !elevated() && !is_root(path);
        let a = if admin && m.admin {
            Answer::Admin
        } else if m.skip.contains(&c) {
            Answer::Skip
        } else {
            self.ui.trouble(&Trouble { what, path: path.into(), error: error.clone(), who, admin })
        };
        match a {
            Answer::SkipAll => {
                m.skip.insert(c);
            }
            Answer::Admin => m.admin = true,
            Answer::Cancel => self.live.cancel.store(true, Relaxed),
            _ => {}
        }
        let a = if a == Answer::SkipAll { Answer::Skip } else { a };
        if matches!(a, Answer::Skip | Answer::Cancel) {
            let mut o = self.out.lock().unwrap();
            o.skipped += 1;
            o.error.get_or_insert(error);
        }
        a
    }
    fn for_admin(&self, n: &Node, pick: Option<Pick>) {
        let pick = pick.or_else(|| self.picked(n));
        self.out
            .lock()
            .unwrap()
            .admin
            .push((self.act, Task { src: n.src.clone(), dst: n.dst.clone(), names: n.names, pick }));
    }
    fn delete_as_admin(&self, src: &str) {
        self.out
            .lock()
            .unwrap()
            .admin
            .push((Act::Delete, Task { src: src.into(), dst: String::new(), names: Names::Ask, pick: None }));
    }
    fn skip(&self) {
        self.out.lock().unwrap().skipped += 1;
    }
    fn now(&self, p: &str) {
        *self.live.name.lock().unwrap() = split(p).map_or_else(|| p.to_string(), |x| x.1);
    }

    /// Everything that is on both sides, found before anything is changed.
    fn find_clashes(&self, nodes: &[Node]) -> Vec<Clash> {
        let mut out = vec![];
        let side = |p: &str, m: &Meta| Side { path: p.into(), size: m.size, time: m.time, dir: m.dir() };
        let mut todo: Vec<(String, String, Names)> = nodes
            .iter()
            .rev()
            .filter(|n| n.pick.is_none() && n.names != Names::Copy)
            .map(|n| (n.src.clone(), n.dst.clone(), n.names))
            .collect();
        while let Some((src, dst, names)) = todo.pop() {
            if self.live.stopped() {
                break;
            }
            if src.to_lowercase() == dst.to_lowercase() {
                continue; // only the case of the name changes
            }
            let (Ok(d), Ok(s)) = (meta(&dst), meta(&src)) else { continue };
            let merge = s.dir() && !s.link && d.dir() && names == Names::Ask;
            if same_place(&src, &dst) && !(d.link || s.link) {
                continue;
            }
            if !merge {
                out.push(Clash {
                    src: side(&src, &s),
                    dst: side(&dst, &d),
                    can_replace: !s.dir() && !d.dir() && names == Names::Ask,
                });
                continue;
            }
            let (Ok(a), Ok(b)) = (
                engine::list_dir(&src, &self.live.cancel, |_| true),
                engine::list_dir(&dst, &self.live.cancel, |_| true),
            ) else {
                continue;
            };
            let there: HashSet<String> = (0..b.len()).map(|i| b.name(i).to_lowercase()).collect();
            for i in (0..a.len()).rev() {
                let n = a.name(i);
                if there.contains(&n.to_lowercase()) {
                    todo.push((join(&src, &n), join(&dst, &n), Names::Ask));
                }
            }
        }
        out
    }

    fn work(&self, nodes: Vec<Node>) {
        let copied: Vec<String> =
            nodes.iter().filter(|n| n.cross || self.act == Act::Delete).map(|n| n.src.clone()).collect();
        let bins: Vec<(String, String)> =
            nodes.iter().filter_map(|n| Some((n.src.clone(), bin_note(&n.src)?))).collect();
        let to = nodes.first().and_then(|n| split(&n.dst)).map(|x| x.0);
        let n = if copied.is_empty() { 1 } else { lanes(&[&nodes[0].src, to.as_deref().unwrap_or(&nodes[0].src)]) };
        if copied.is_empty() {
            self.live.all_files.fetch_add(nodes.len() as u64, Relaxed);
            self.live.counted.store(true, Relaxed);
        }
        let enough = AtomicBool::new(false);
        let mut folders = vec![];
        std::thread::scope(|s| {
            if !copied.is_empty() {
                s.spawn(|| self.count(&copied, to.as_deref(), &enough));
            }
            std::thread::scope(|s| {
                let (tx, rx) = sync_channel::<Item>(256);
                let rx = Arc::new(Mutex::new(rx));
                for _ in 0..n {
                    let rx = rx.clone();
                    s.spawn(move || {
                        loop {
                            let Ok(i) = ({ rx.lock().unwrap().recv() }) else { break };
                            if self.live.go() {
                                self.item(i);
                            }
                        }
                    });
                }
                let mut stack: Vec<Node> = nodes.into_iter().rev().collect();
                while let Some(n) = stack.pop() {
                    if !self.live.go() {
                        break;
                    }
                    self.node(n, &tx, &mut stack, &mut folders);
                }
            });
            enough.store(true, Relaxed);
        });
        // Folders last, innermost first.
        for f in folders.iter().rev() {
            let whole = !f.made || self.folder_extras(f);
            if f.made {
                finish_folder(f);
            }
            if whole && f.gone && !self.live.stopped() {
                self.remove_folder(f);
            }
        }
        for (src, note) in bins {
            if meta(&src).is_err() {
                let _ = std::fs::remove_file(long(&note));
            }
        }
    }

    /// Totals for the progress bar, and whether it all fits.
    fn count(&self, src: &[String], to: Option<&str>, enough: &AtomicBool) {
        // A link is one small thing, whatever it leads to.
        let (links, src): (Vec<String>, Vec<String>) = src.iter().cloned().partition(|p| meta(p).is_ok_and(|m| m.link));
        let mut c = crate::info::count(&src, enough, &|_| {});
        c.files += links.len() as u64;
        if enough.load(Relaxed) {
            return;
        }
        self.live.all_files.fetch_add(c.files, Relaxed);
        self.live.all_bytes.fetch_add(c.bytes, Relaxed);
        self.live.counted.store(true, Relaxed);
        if self.act != Act::Delete
            && let Some(free) = to.and_then(free_space)
        {
            let need = c.bytes.saturating_sub(self.live.bytes.load(Relaxed));
            if need > free {
                self.live.paused.store(true, Relaxed);
                self.trouble(What::Space(need, free), to.unwrap_or(""), err(112), &[]);
                self.live.paused.store(false, Relaxed);
            }
        }
    }

    fn picked(&self, n: &Node) -> Option<Pick> {
        n.pick.or_else(|| {
            if self.picks.is_empty() {
                None
            } else {
                self.picks.get(&(n.src.to_lowercase(), n.dst.to_lowercase())).copied()
            }
        })
    }
    /// The name turned out to be taken. None: leave this one.
    fn decide(&self, n: &Node, m: &Meta) -> Option<Pick> {
        if n.names == Names::Copy {
            return Some(Pick::Both);
        }
        let d = meta(&n.dst).unwrap_or(*m);
        let side = |p: &str, m: &Meta| Side { path: p.into(), size: m.size, time: m.time, dir: m.dir() };
        let can = !m.dir() && !d.dir() && n.names == Names::Ask;
        let p = match self.picked(n) {
            Some(Pick::Replace) if !can => None,
            // Two files on their way to one name: the second must not destroy the first.
            Some(Pick::Replace) if !self.wrote.lock().unwrap().insert(n.dst.to_lowercase()) => Some(Pick::Both),
            p => p,
        };
        let p = p.or_else(|| {
            let _one = self.memory.lock().unwrap();
            if self.live.stopped() {
                return None;
            }
            let v = self.ui.clashes(&[Clash { src: side(&n.src, m), dst: side(&n.dst, &d), can_replace: can }]);
            if v.is_none() {
                self.live.cancel.store(true, Relaxed);
                self.out.lock().unwrap().error.get_or_insert(err(183));
            }
            v.and_then(|v| v.first().copied())
        });
        match p {
            Some(Pick::Skip) | None => {
                self.skip();
                None
            }
            Some(Pick::Replace) if !can => {
                self.skip();
                None
            }
            p => p,
        }
    }
    fn record(&self, n: &Node, dst: &str, replaced: bool) {
        self.wrote.lock().unwrap().insert(dst.to_lowercase());
        let mut o = self.out.lock().unwrap();
        if n.top {
            o.created.push(dst.into());
        }
        if !n.record {
            return;
        }
        let staged = o.stage.as_ref().is_some_and(|s| n.src.starts_with(s.as_str()));
        if self.act == Act::Move && !staged && bin_note(&n.src).is_none() {
            if let Some((dir, name)) = split(&n.src) {
                o.undo.push(Undo::MoveBack { at: dst.into(), dir, name });
            }
        } else if !replaced {
            // Undoing a copy that replaced something would leave neither.
            o.undo.push(Undo::Remove { at: dst.into() });
        }
    }

    fn node(&self, mut n: Node, tx: &SyncSender<Item>, stack: &mut Vec<Node>, folders: &mut Vec<Folder>) {
        let m = loop {
            match meta(&n.src) {
                Ok(m) => break m,
                Err(e) => match self.trouble(What::Read, &n.src, e, &[&n.src]) {
                    Answer::Retry => {}
                    Answer::Admin => return self.for_admin(&n, n.pick),
                    _ => return,
                },
            }
        };
        if self.act == Act::Move && !n.cross {
            match self.rename_node(&mut n, &m) {
                Some(true) => {
                    self.live.files.fetch_add(1, Relaxed);
                    return;
                }
                Some(false) => return self.open_folder(n, m, false, tx, stack, folders), // merge
                None if n.cross => {}
                None => return,
            }
        }
        if !m.dir() || m.link {
            let _ = tx.send(Item { n, m });
            return;
        }
        if self.act == Act::Delete {
            return self.open_folder(n, m, false, tx, stack, folders);
        }
        // A folder to copy.
        if !self.keeps_extras(&n) {
            return self.skip();
        }
        let (base, mut tries) = (n.dst.clone(), 0);
        loop {
            match std::fs::create_dir(long(&n.dst)).map_err(win) {
                Ok(()) => {
                    self.record(&n, &n.dst, false);
                    return self.open_folder(n, m, true, tx, stack, folders);
                }
                Err(e) if taken(&e) => {
                    if n.names == Names::Ask
                        && self.picked(&n) != Some(Pick::Both)
                        && std::fs::metadata(long(&n.dst)).is_ok_and(|d| d.is_dir())
                    {
                        if same_place(&n.src, &n.dst) {
                            return;
                        }
                        if n.top {
                            self.out.lock().unwrap().created.push(n.dst.clone());
                        }
                        return self.open_folder(n, m, false, tx, stack, folders);
                    }
                    if tries == 0 && self.decide(&n, &m).is_none() {
                        return;
                    }
                    tries += 1;
                    n.dst = variant(&base, true, n.names, tries);
                }
                Err(e) => match self.trouble(What::Create, &n.dst, e, &[]) {
                    Answer::Retry => {}
                    Answer::Admin => return self.for_admin(&n, n.pick),
                    _ => return,
                },
            }
        }
    }

    /// Move by renaming. Some(true): dealt with. Some(false): merge the folder.
    /// None: given up, or `n.cross` was set because it is on another drive.
    fn rename_node(&self, n: &mut Node, m: &Meta) -> Option<bool> {
        self.now(&n.src);
        // Lack of rights can hide that the name is taken, so look first.
        if self.picked(n) == Some(Pick::Skip) && meta(&n.dst).is_ok() {
            self.skip();
            return None;
        }
        let (base, mut tries) = (n.dst.clone(), 0);
        let mut pick = None;
        loop {
            let r = if pick == Some(Pick::Replace) {
                if same_place(&n.src, &n.dst) && !m.link {
                    return Some(true);
                }
                rename_over(&n.src, &n.dst)
            } else {
                rename(&n.src, &n.dst, MOVE_FILE_FLAGS(0))
            };
            let Err(e) = r else {
                self.record(n, &n.dst, pick == Some(Pick::Replace));
                return Some(true);
            };
            match code(&e) {
                17 => {
                    n.cross = true;
                    return None;
                }
                80 | 183 if pick != Some(Pick::Replace) => {
                    if pick.is_none() {
                        if m.dir()
                            && !m.link
                            && n.names == Names::Ask
                            && self.picked(n) != Some(Pick::Both)
                            && meta(&n.dst).is_ok_and(|d| d.dir())
                        {
                            return if same_place(&n.src, &n.dst) { Some(true) } else { Some(false) };
                        }
                        if same_place(&n.src, &n.dst) && !m.link {
                            return Some(true);
                        }
                        pick = Some(self.decide(n, m)?);
                    }
                    if pick == Some(Pick::Both) {
                        tries += 1;
                        n.dst = variant(&base, m.dir(), Names::Ask, tries);
                    }
                }
                _ => match self.trouble(
                    What::Move,
                    &n.src,
                    e,
                    &if m.dir() { vec![] } else { vec![n.src.as_str(), n.dst.as_str()] },
                ) {
                    Answer::Retry => {}
                    Answer::Admin => {
                        self.for_admin(n, pick);
                        return None;
                    }
                    _ => return None,
                },
            }
        }
    }

    /// Whether extra data stored with an item survives the move, or may be lost.
    fn keeps_extras(&self, n: &Node) -> bool {
        if self.act != Act::Move
            || !n.cross
            || self.takes_streams(&n.dst)
            || !streams(&n.src).iter().any(|s| !s.eq_ignore_ascii_case(":Zone.Identifier:$DATA"))
        {
            return true;
        }
        let mut m = self.memory.lock().unwrap();
        if m.extras.is_none() && !self.live.stopped() {
            m.extras = Some(self.ui.confirm(&Confirm::Extras(&n.src)));
        }
        m.extras == Some(true)
    }
    fn takes_streams(&self, dst: &str) -> bool {
        let dir = split(dst).unwrap_or_default().0;
        *self.streams.lock().unwrap().entry(dir).or_insert_with_key(|d| has_streams(d))
    }
    /// Copy the extra data of a folder. False when the old folder has to stay.
    fn folder_extras(&self, f: &Folder) -> bool {
        if !self.takes_streams(&f.dst) {
            return true; // that was asked before
        }
        loop {
            let r = streams(&f.src).iter().try_for_each(|s| {
                let mut a = std::fs::File::open(long(&format!("{}{s}", f.src)))?;
                std::io::copy(&mut a, &mut std::fs::File::create(long(&format!("{}{s}", f.dst)))?).map(|_| ())
            });
            let Err(e) = r else { return true };
            if self.trouble(What::Copy, &f.src, win(e), &[]) != Answer::Retry {
                return false;
            }
        }
    }

    /// Queue what is in a folder.
    fn open_folder(
        &self,
        n: Node,
        m: Meta,
        made: bool,
        tx: &SyncSender<Item>,
        stack: &mut Vec<Node>,
        folders: &mut Vec<Folder>,
    ) {
        let list = loop {
            match engine::list_dir(&n.src, &self.live.cancel, |_| true) {
                Ok(l) => break l,
                Err(_) if self.live.stopped() => return,
                Err(e) => match self.trouble(What::Read, &n.src, e, &[]) {
                    Answer::Retry => {}
                    Answer::Admin => return self.for_admin(&n, n.pick),
                    _ => return,
                },
            }
        };
        folders.push(Folder { src: n.src.clone(), dst: n.dst.clone(), made, gone: self.act != Act::Copy, m });
        for i in 0..list.len() {
            let (e, name) = (&list.entries[i], list.name(i));
            let k = Node {
                src: join(&n.src, &name),
                dst: if self.act == Act::Delete { String::new() } else { join(&n.dst, &name) },
                names: Names::Ask,
                pick: None,
                top: false,
                record: n.record && !made,
                cross: n.cross,
            };
            let by_name = self.act == Act::Move && !n.cross;
            if e.is_dir() || by_name || e.attrs & 0x400 != 0 {
                if by_name {
                    self.live.all_files.fetch_add(1, Relaxed);
                }
                stack.push(k);
            } else {
                if !self.live.go() {
                    return;
                }
                let _ = tx.send(Item {
                    n: k,
                    m: Meta { attrs: e.attrs, size: e.size, time: e.modified, made: 0, link: false },
                });
            }
        }
    }

    fn remove_folder(&self, f: &Folder) {
        loop {
            match remove(&f.src, &f.m) {
                Ok(()) => return,
                Err(e) if code(&e) == 145 => {
                    // Something in it was skipped, or waits for the administrator part.
                    self.out.lock().unwrap().leftover.push(f.src.clone());
                    return;
                }
                Err(e) => match self.trouble(What::Delete, &f.src, e, &[]) {
                    Answer::Retry => {}
                    Answer::Admin => return self.delete_as_admin(&f.src),
                    _ => return,
                },
            }
        }
    }

    // ------------------------------------------------------------ workers

    fn item(&self, i: Item) {
        let (n, m) = (&i.n, &i.m);
        self.now(&n.src);
        if !m.link && !self.keeps_extras(n) {
            self.skip();
            return self.pass(m, 0);
        }
        let _one = (m.size >= BIG && self.act != Act::Delete).then(|| self.big.lock().unwrap());
        let mut dst = n.dst.clone();
        let mut pick = None;
        let mut tries = 0;
        let mut copied = self.act == Act::Delete;
        let mut counted = 0u64;
        loop {
            if !self.live.go() {
                return;
            }
            if !copied {
                let r = match pick {
                    Some(Pick::Replace) => self.replace(&n.src, &dst, m, &mut counted),
                    _ => self.copy(&n.src, &dst, m, &mut counted),
                };
                match r {
                    Ok(true) => {
                        copied = true;
                        self.record(n, &dst, pick == Some(Pick::Replace));
                    }
                    Ok(false) => return, // it was the same file all along
                    Err(e) => {
                        self.live.bytes.fetch_sub(std::mem::take(&mut counted), Relaxed);
                        if self.live.stopped() {
                            return;
                        }
                        // A folder in the way is reported as "access denied".
                        let blocked = taken(&e) || code(&e) == 5 && pick != Some(Pick::Replace) && meta(&dst).is_ok();
                        if blocked && pick != Some(Pick::Replace) {
                            if pick.is_none() {
                                let Some(p) = self.decide(n, m) else {
                                    self.pass(m, 0);
                                    return;
                                };
                                pick = Some(p);
                            }
                            if pick == Some(Pick::Both) {
                                tries += 1;
                                dst = variant(&n.dst, m.dir(), n.names, tries);
                            }
                            continue;
                        }
                        match self.trouble(What::Copy, &n.src, e, &[&n.src, &dst]) {
                            Answer::Retry => {}
                            Answer::Admin => return self.for_admin(n, pick),
                            _ => {
                                self.pass(m, 0);
                                return;
                            }
                        }
                        continue;
                    }
                }
            }
            if self.act == Act::Copy {
                break;
            }
            match remove(&n.src, m) {
                Ok(()) => break,
                Err(e) => match self.trouble(What::Delete, &n.src, e, &[&n.src]) {
                    Answer::Retry => {}
                    Answer::Admin => {
                        self.delete_as_admin(&n.src);
                        break;
                    }
                    _ => break,
                },
            }
        }
        self.pass(m, counted);
    }
    /// Count a finished or skipped file.
    fn pass(&self, m: &Meta, counted: u64) {
        self.live.files.fetch_add(1, Relaxed);
        self.live.bytes.fetch_add(m.size.saturating_sub(counted), Relaxed);
    }

    /// Copy to a name that must be free.
    fn copy(&self, src: &str, dst: &str, m: &Meta, counted: &mut u64) -> Result<bool> {
        let (a, b) = (extended(src), extended(dst));
        if m.link && m.dir() {
            // The old folder as a template makes the new one the same link.
            unsafe { CreateDirectoryExW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr()), None)? };
            if !meta(dst).is_ok_and(|d| d.link) {
                let _ = std::fs::remove_dir(long(dst));
                return Err(err(50));
            }
            return Ok(true);
        }
        struct Ctx<'a> {
            live: &'a Live,
            counted: u64,
            size: u64,
            /// Windows has made the new file. Until then `dst` may be somebody
            /// else's, and an error says nothing about who made it.
            ours: bool,
        }
        unsafe extern "system" fn step(
            msg: *const COPYFILE2_MESSAGE,
            ctx: *const core::ffi::c_void,
        ) -> COPYFILE2_MESSAGE_ACTION {
            let (msg, c) = unsafe { (&*msg, &mut *(ctx as *mut Ctx)) };
            if msg.Type == COPYFILE2_CALLBACK_STREAM_STARTED {
                let h = unsafe { msg.Info.StreamStarted.hDestinationFile };
                c.ours |= !h.is_invalid() && !h.0.is_null();
            }
            if msg.Type == COPYFILE2_CALLBACK_CHUNK_FINISHED {
                let t = unsafe { msg.Info.ChunkFinished.uliTotalBytesTransferred }.min(c.size);
                c.live.bytes.fetch_add(t.saturating_sub(c.counted), Relaxed);
                c.counted = c.counted.max(t);
            }
            if c.live.go() { COPYFILE2_PROGRESS_CONTINUE } else { COPYFILE2_PROGRESS_CANCEL }
        }
        let mut c = Ctx { live: self.live, counted: 0, size: m.size, ours: false };
        let mut flags = COPY_FILE_FAIL_IF_EXISTS;
        if m.link {
            flags |= COPY_FILE_COPY_SYMLINK;
        }
        let p = COPYFILE2_EXTENDED_PARAMETERS {
            dwSize: size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
            dwCopyFlags: COPYFILE_FLAGS(flags.0),
            pfCancel: std::ptr::null_mut(),
            pProgressRoutine: Some(step),
            pvCallbackContext: &mut c as *mut _ as _,
        };
        let r = unsafe { CopyFile2(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr()), Some(&p)) };
        *counted = c.counted;
        if let Err(e) = r {
            // What is there now is our own unfinished copy.
            if c.ours
                && !taken(&e)
                && let Ok(d) = meta(dst)
                && !d.dir()
            {
                let _ = remove(dst, &d);
            }
            return Err(e);
        }
        // Before a source is deleted, make sure all of it arrived.
        if self.act == Act::Move && !m.link && meta(dst)?.size != meta(src)?.size {
            let _ = std::fs::remove_file(long(dst));
            return Err(err(23));
        }
        Ok(true)
    }

    /// Copy under another name beside `dst`, then swap it in.
    fn replace(&self, src: &str, dst: &str, m: &Meta, counted: &mut u64) -> Result<bool> {
        if same_place(src, dst) {
            return Ok(false);
        }
        let dir = split(dst).unwrap_or_default().0;
        let tmp = join(&dir, &format!("~{:x}-{:x}.swift", std::process::id(), self.serial.fetch_add(1, Relaxed)));
        self.copy(src, &tmp, m, counted)?;
        keep_rights(dst, &tmp);
        let r = if self.live.stopped() { Err(err(1223)) } else { rename_over(&tmp, dst) };
        if r.is_err()
            && let Ok(t) = meta(&tmp)
        {
            let _ = remove(&tmp, &t);
        }
        r.map(|_| true)
    }
}

/// The named streams of a file or folder: extra data kept beside its contents.
fn streams(p: &str) -> Vec<String> {
    let mut out = vec![];
    let mut d = WIN32_FIND_STREAM_DATA::default();
    unsafe {
        let Ok(h) = FindFirstStreamW(PCWSTR(extended(p).as_ptr()), FindStreamInfoStandard, &mut d as *mut _ as _, None)
        else {
            return out;
        };
        loop {
            let n = d.cStreamName.iter().position(|c| *c == 0).unwrap_or(d.cStreamName.len());
            let s = String::from_utf16_lossy(&d.cStreamName[..n]);
            if s != "::$DATA" && s.ends_with(":$DATA") {
                out.push(s);
            }
            if FindNextStreamW(h, &mut d as *mut _ as _).is_err() {
                break;
            }
        }
        let _ = FindClose(h);
    }
    out
}
/// Whether the drive of a folder can keep such data. Unknown counts as yes.
fn has_streams(dir: &str) -> bool {
    let (mut root, mut flags) = ([0u16; 1024], 0);
    unsafe {
        GetVolumePathNameW(PCWSTR(extended(dir).as_ptr()), &mut root).is_err()
            || GetVolumeInformationW(PCWSTR(root.as_ptr()), None, None, None, Some(&mut flags), None).is_err()
            || flags & 0x40000 != 0
    }
}

/// Give a copied folder the dates and attributes of the original.
fn finish_folder(f: &Folder) {
    unsafe {
        if let Ok(h) = CreateFileW(
            PCWSTR(extended(&f.dst).as_ptr()),
            FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        ) {
            let a = f.m.attrs & 0x2007;
            let i = FILE_BASIC_INFO {
                CreationTime: f.m.made,
                LastAccessTime: 0,
                LastWriteTime: f.m.time,
                ChangeTime: 0,
                FileAttributes: a | DIR,
            };
            let _ = SetFileInformationByHandle(h, FileBasicInfo, &i as *const _ as _, size_of_val(&i) as u32);
            let _ = CloseHandle(h);
        }
    }
}

// ---------------------------------------------------------------- whole operations

/// Operations still running. The program waits for them before it ends.
pub static BUSY: AtomicU64 = AtomicU64::new(0);

/// Answers for work without a window: never destroys or replaces anything that
/// was not explicitly named, and stops at the first problem.
pub struct Quiet;
impl Ui for Quiet {
    fn clashes(&self, _: &[Clash]) -> Option<Vec<Pick>> {
        None
    }
    fn trouble(&self, _: &Trouble) -> Answer {
        Answer::Cancel
    }
    fn confirm(&self, c: &Confirm) -> bool {
        !matches!(c, Confirm::Destroy(_, Why::NoBin))
    }
}

/// Do a whole operation. With `look` it can show progress and ask questions.
pub fn perform(look: Option<Look>, op: Op) -> OpDone {
    BUSY.fetch_add(1, Relaxed);
    let owner = look.map(|l| HWND(l.owner as _));
    let r = match (paths_of(&op), look) {
        (None, _) => shell::perform(owner, op),
        (Some(job), None) => match prepare(job, &Quiet, &Live::default()) {
            Ready::Ours(job) => carry_out(job, &Quiet, &Live::default()),
            Ready::Windows(op) => shell::perform(None, op),
            Ready::No => none(),
        },
        (Some(job), Some(l)) => {
            let left = Arc::new(Mutex::new(None));
            let to = left.clone();
            let d = jobs::run(l, move |ui, live| {
                let mut d = match prepare(job, ui, live) {
                    Ready::Ours(job) => carry_out(job, ui, live),
                    Ready::Windows(op) => {
                        *to.lock().unwrap() = Some(op);
                        none()
                    }
                    Ready::No => none(),
                };
                // The window has already said what went wrong.
                if d.error.is_some() {
                    d.error = Some(err(1223));
                }
                d
            });
            // Windows has a window of its own, so ours has gone first.
            let op = left.lock().unwrap().take();
            op.map_or(d, |op| shell::perform(owner, op))
        }
    };
    BUSY.fetch_sub(1, Relaxed);
    r
}
fn none() -> OpDone {
    OpDone { undo: vec![], created: vec![], error: Some(err(1223)) }
}

enum Ready {
    Ours(Do),
    /// Only Windows can do this one.
    Windows(Op),
    /// Cancelled, or a zip could not be downloaded.
    No,
}
/// What an operation on zips needs first. This reads them, which for one that
/// is online-only means downloading it, so it is part of the work: there is a
/// window by then that shows it and can cancel it.
fn prepare(job: Do, ui: &dyn Ui, live: &Live) -> Ready {
    let mut zips: Vec<String> = match &job {
        Do::Unzip { zip, .. } | Do::Zip { zip, .. } => vec![zip.clone()],
        Do::Take { items, to, .. } => {
            let far = items.iter().filter(|p| meta(p).is_err()).chain([to]);
            far.filter_map(|p| archive::inside(p)).map(|x| x.0).collect()
        }
        _ => return Ready::Ours(job),
    };
    zips.sort();
    zips.dedup();
    for z in &zips {
        while let Err(error) = crate::cloud::fetch(z, live) {
            let what = Trouble { what: What::Download, path: z.clone(), error, who: vec![], admin: false };
            if live.stopped() || ui.trouble(&what) != Answer::Retry {
                return Ready::No;
            }
        }
    }
    for_windows(job)
}

/// Zips with a password, or packed in a rare way, are left to Windows, which
/// can ask for the password.
fn for_windows(job: Do) -> Ready {
    let can = |v: &[String]| {
        let mut zips: std::collections::HashMap<String, Vec<String>> = Default::default();
        v.iter().filter_map(|p| archive::inside(p)).for_each(|(z, m)| zips.entry(z).or_default().push(m));
        zips.iter().all(|(z, m)| archive::can(z, m))
    };
    let pidls = |v: &[String]| v.iter().filter_map(|p| Pidl::parse(p).ok()).collect();
    match job {
        // A zip that is itself being copied is only a file.
        Do::Take { items, to, cut } => {
            let far: Vec<String> = items.iter().filter(|p| meta(p).is_err()).cloned().collect();
            if can(&far) {
                return Ready::Ours(Do::Take { items, to, cut });
            }
            let items = pidls(&items);
            Ready::Windows(if cut { Op::Move { items, to } } else { Op::Copy { items, to } })
        }
        Do::Unzip { zip, to } => {
            let to = split(&to).map_or(to.clone(), |(d, n)| shell::free_name(&d, &n, ""));
            if can(std::slice::from_ref(&zip)) || std::fs::create_dir(long(&to)).is_err() {
                return Ready::Ours(Do::Unzip { zip, to });
            }
            let top: Vec<String> = archive::list(&zip, "")
                .ok()
                .flatten()
                .map_or(vec![], |(_, v)| v.into_iter().map(|v| v.parse).collect());
            Ready::Windows(Op::Copy { items: pidls(&top), to })
        }
        job => Ready::Ours(job),
    }
}

enum Do {
    Take { items: Vec<String>, to: String, cut: bool },
    Unzip { zip: String, to: String },
    Zip { zip: String, edit: archive::Edit, ask: Vec<String>, made: Vec<String> },
    Put { act: Act, items: Vec<String>, to: String },
    Delete { items: Vec<String>, permanent: bool },
    Rename(Vec<(String, String)>),
    New { dir: String, name: String, file: bool },
    Undo(Vec<Undo>),
}
/// The same operation in terms of paths. None if some of it is not on a disk.
fn paths_of(op: &Op) -> Option<Do> {
    let path = |p: &Pidl| p.name(windows::Win32::UI::Shell::SIGDN_FILESYSPATH).filter(|s| !s.is_empty());
    let all = |v: &[Pidl]| v.iter().map(path).collect::<Option<Vec<_>>>();
    Some(match op {
        Op::Copy { items, to } if !to.starts_with("::") => {
            Do::Put { act: Act::Copy, items: all(items)?, to: to.clone() }
        }
        Op::Move { items, to } if !to.starts_with("::") => {
            let items = all(items)?;
            if let [one] = &items[..]
                && special(one)
                && to_free(one, to)
            {
                return None;
            }
            Do::Put { act: Act::Move, items, to: to.clone() }
        }
        Op::Delete { items, permanent } => Do::Delete { items: all(items)?, permanent: *permanent },
        Op::Rename(v) => {
            let v: Vec<(String, String)> = v.iter().map(|(p, n)| Some((path(p)?, n.clone()))).collect::<Option<_>>()?;
            if v.iter()
                .any(|(p, n)| is_root(p) || special(p) && split(p).is_some_and(|(d, _)| meta(&join(&d, n)).is_err()))
            {
                return None;
            }
            Do::Rename(v)
        }
        Op::New { dir, name, file } => Do::New { dir: dir.clone(), name: name.clone(), file: *file },
        Op::Undo(u) => Do::Undo(u.clone()),
        Op::Take { items, to, cut } => Do::Take { items: items.clone(), to: to.clone(), cut: *cut },
        Op::Unzip { zip, to } => Do::Unzip { zip: zip.clone(), to: to.clone() },
        Op::Zip { zip, edit, ask, made } => {
            Do::Zip { zip: zip.clone(), edit: edit.clone(), ask: ask.clone(), made: made.clone() }
        }
        _ => return None,
    })
}
/// Windows remembers where Documents and the like are, so it moves them itself.
fn special(p: &str) -> bool {
    meta(p).is_ok_and(|m| m.dir()) && shell::is_known(p) && !shell::vital(p)
}
fn to_free(p: &str, to: &str) -> bool {
    split(p).is_some_and(|(_, n)| meta(&join(to, &n)).is_err())
}

fn count_of(v: &[String]) -> String {
    match v {
        [one] => format!(
            "\u{201C}{}\u{201D}",
            split(one).map_or(one.clone(), |x| if x.1.is_empty() { one.clone() } else { x.1 })
        ),
        v => format!("{} items", v.len()),
    }
}
fn short(p: &str) -> String {
    split(p.trim_end_matches('\\')).map_or_else(|| p.to_string(), |x| x.1)
}

fn carry_out(job: Do, ui: &dyn Ui, live: &Live) -> OpDone {
    let out = Mutex::new(Outcome::default());
    let ask = |src: String, dst: String, names| Task { src, dst, names, pick: None };
    let say = |zip: &str, error: &Error| {
        if !live.stopped() {
            ui.trouble(&Trouble { what: What::Zip, path: zip.into(), error: error.clone(), who: vec![], admin: false });
        }
    };
    match job {
        Do::Put { mut act, items, to } => {
            let here = real(&to);
            let mut tasks = vec![];
            let from = items.first().and_then(|p| split(p)).map(|x| short(&x.0)).unwrap_or_default();
            *live.head.lock().unwrap() = format!(
                "{} {} from {from} to {}",
                if act == Act::Copy { "Copying" } else { "Moving" },
                count_of(&items),
                short(&to)
            );
            if items.iter().any(|p| is_root(p)) {
                act = Act::Copy; // a drive stays where it is
            }
            for src in items {
                let named = bin_origin(&src).unwrap_or_else(|| src.clone());
                let (dir, mut name) = split(&named).unwrap_or_default();
                if name.is_empty() {
                    name = named.chars().take(1).collect(); // the letter of a drive
                }
                let beside = bin_note(&src).is_none() && here.is_some() && real(&dir) == here;
                if beside && act == Act::Move {
                    continue;
                }
                tasks.push(ask(src, join(&to, &name), if beside { Names::Copy } else { Names::Ask }));
            }
            run(act, tasks, ui, live, &out);
        }
        Do::Take { items, to, cut } => take(items, &to, cut, ui, live, &out),
        Do::Unzip { zip, to } => {
            *live.head.lock().unwrap() = format!("Extracting {}", count_of(std::slice::from_ref(&zip)));
            let r = std::fs::create_dir(long(&to)).map_err(win).and_then(|_| {
                let r = archive::extract(&zip, &[String::new()], &to, lanes(&[&zip, &to]), live);
                if r.is_err() {
                    clear(&long(&to)); // made just now, by us
                }
                r
            });
            let mut o = out.lock().unwrap();
            match r {
                Ok(()) => {
                    o.undo.push(Undo::Remove { at: to.clone() });
                    o.created.push(to);
                }
                Err(e) => {
                    say(&zip, &e);
                    o.error = Some(e);
                }
            }
        }
        Do::Zip { zip, edit, ask, made } => {
            *live.head.lock().unwrap() = format!("Changing {}", count_of(std::slice::from_ref(&zip)));
            if !ask.is_empty() && !ui.confirm(&Confirm::Destroy(&ask, Why::Asked)) {
                live.cancel.store(true, Relaxed);
            } else {
                let r = archive::edit(&zip, &edit, live);
                let mut o = out.lock().unwrap();
                match r {
                    Ok(()) => o.created = made,
                    Err(e) => {
                        say(&zip, &e);
                        o.error = Some(e);
                    }
                }
            }
        }
        Do::Delete { items, permanent } => delete(items, permanent, ui, live, &out),
        Do::Rename(v) => {
            let mut tasks = vec![];
            for (p, n) in &v {
                let Some((d, old)) = split(p) else { continue };
                // A deleted file whose name changes can never be restored.
                if shell::vital(p) || p.to_lowercase().contains(r":\$recycle.bin\") {
                    ui.trouble(&Trouble {
                        what: What::Vital,
                        path: p.clone(),
                        error: err(5),
                        who: vec![],
                        admin: false,
                    });
                    continue;
                }
                let end = |s: &str| s.rfind('.').filter(|&i| i > 0).map(|i| s[i..].to_lowercase()).unwrap_or_default();
                let (a, b) = (end(&old), end(n));
                if v.len() == 1
                    && !a.is_empty()
                    && a != b
                    && meta(p).is_ok_and(|m| !m.dir())
                    && !ui.confirm(&Confirm::Ending(&a, &b))
                {
                    return OpDone { undo: vec![], created: vec![], error: Some(err(1223)) };
                }
                tasks.push(ask(p.clone(), join(&d, n), Names::Rename));
            }
            run(Act::Move, tasks, ui, live, &out);
        }
        Do::New { dir, name, file } => new_item(&join(&dir, &name), file, ui, &out),
        Do::Undo(steps) => {
            *live.head.lock().unwrap() = "Undoing".into();
            // Neighbouring steps of one kind go together; the order is kept.
            let mut steps = steps.into_iter().rev().peekable();
            while let Some(s) = steps.next() {
                if live.stopped() {
                    break;
                }
                match s {
                    Undo::MoveBack { at, dir, name } => {
                        let mut v = vec![(at, dir, name)];
                        while let Some(Undo::MoveBack { .. }) = steps.peek() {
                            let Some(Undo::MoveBack { at, dir, name }) = steps.next() else { break };
                            v.push((at, dir, name));
                        }
                        let tasks = v
                            .into_iter()
                            .map(|(at, dir, name)| {
                                let _ = std::fs::create_dir_all(long(&dir));
                                ask(at, join(&dir, &name), Names::Ask)
                            })
                            .collect();
                        run(Act::Move, tasks, ui, live, &out);
                    }
                    Undo::Remove { at } => {
                        let mut v = vec![at];
                        while let Some(Undo::Remove { .. }) = steps.peek() {
                            let Some(Undo::Remove { at }) = steps.next() else { break };
                            v.push(at);
                        }
                        delete(v, false, ui, live, &out);
                    }
                }
            }
        }
    }
    let mut o = out.into_inner().unwrap();
    if !o.admin.is_empty() && !live.stopped() {
        *live.name.lock().unwrap() = "Waiting for the administrator part".into();
        let made: Vec<String> = o
            .admin
            .iter()
            .filter(|(a, t)| matches!(a, Act::Copy | Act::Move) && meta(&t.dst).is_err())
            .map(|(_, t)| t.dst.clone())
            .collect();
        let (all, undo) = ask_admin(&o.admin);
        if !all {
            o.error.get_or_insert(err(5));
        }
        // That program cannot know that what it moved out of our own folder was a copy.
        let stage = o.stage.as_ref().map(|s| s.to_lowercase());
        o.undo.extend(undo.into_iter().map(|u| match u {
            Undo::MoveBack { at, dir, .. }
                if stage.as_ref().is_some_and(|s| dir.to_lowercase().starts_with(s.as_str())) =>
            {
                Undo::Remove { at }
            }
            u => u,
        }));
        o.created.extend(made.into_iter().filter(|p| meta(p).is_ok()));
        for f in o.leftover.iter().rev() {
            let _ = std::fs::remove_dir(long(f)); // only when empty
        }
    }
    if let Some(s) = &o.stage {
        clear(&long(s));
    }
    if live.stopped() {
        o.error.get_or_insert(err(1223));
    }
    OpDone { undo: o.undo, created: o.created, error: o.error }
}

/// Copy between zips, phones and folders.
fn take(items: Vec<String>, to: &str, cut: bool, ui: &dyn Ui, live: &Live, out: &Mutex<Outcome>) {
    *live.head.lock().unwrap() =
        format!("{} {} to {}", if cut { "Moving" } else { "Copying" }, count_of(&items), short(to));
    let give_up = |path: &str, error: Error| {
        if !live.stopped() {
            // There is nothing to choose, only to know.
            ui.trouble(&Trouble {
                what: What::Read,
                path: path.into(),
                error: error.clone(),
                who: vec![],
                admin: false,
            });
        }
        out.lock().unwrap().error.get_or_insert(error);
    };
    let dest = archive::inside(to);
    let (near, far): (Vec<String>, Vec<String>) = items.into_iter().partition(|p| meta(p).is_ok());
    let mut zips: Vec<(String, Vec<String>)> = vec![];
    let mut tops = vec![];
    if !far.is_empty() {
        // Beside where things go, so that they only need a new name at the end.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let beside = join(to, &format!("~swiftexplorer-{}-{now}", std::process::id()));
        let stage = if dest.is_none() && std::fs::create_dir(long(&beside)).is_ok() {
            let _ = set_attrs(&beside, 2);
            beside
        } else {
            match temp_dir("Extract") {
                Ok(d) => d,
                Err(e) => return give_up(to, e),
            }
        };
        out.lock().unwrap().stage = Some(stage.clone());
        for p in &far {
            let r = match archive::inside(p) {
                Some((z, m)) => {
                    match zips.iter_mut().find(|x| x.0 == z) {
                        Some(x) => x.1.push(m),
                        None => zips.push((z, vec![m])),
                    }
                    Ok(())
                }
                None => archive::fetch(p, &stage, live),
            };
            if let Err(e) = r {
                return give_up(p, e);
            }
        }
        for (z, m) in &zips {
            if let Err(e) = archive::extract(z, m, &stage, lanes(&[z, &stage]), live) {
                return give_up(z, e);
            }
        }
        tops = std::fs::read_dir(long(&stage))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| join(&stage, &e.file_name().to_string_lossy()))
            .collect();
    }
    let mut near_gone = near.clone();
    let done = match &dest {
        None => {
            let tasks = |v: &[String]| {
                v.iter()
                    .filter_map(|p| {
                        Some(Task { src: p.clone(), dst: join(to, &split(p)?.1), names: Names::Ask, pick: None })
                    })
                    .collect::<Vec<_>>()
            };
            run(Act::Move, tasks(&tops), ui, live, out);
            run(if cut { Act::Move } else { Act::Copy }, tasks(&near), ui, live, out);
            true
        }
        Some((zip, at)) => match put_in(zip, at, near.iter().chain(&tops), ui, live) {
            Ok(Some((made, kept))) => {
                // What was skipped stays where it was.
                near_gone.retain(|p| !kept.contains(p));
                if tops.iter().any(|p| kept.contains(p)) {
                    zips.clear();
                }
                out.lock().unwrap().created.extend(made.iter().map(|n| join(to, n)));
                true
            }
            Ok(None) => {
                live.cancel.store(true, Relaxed);
                false
            }
            Err(e) => {
                give_up(to, e);
                false
            }
        },
    };
    let clean = {
        let o = out.lock().unwrap();
        done && cut && o.error.is_none() && o.skipped == 0 && o.admin.is_empty() && !live.stopped()
    };
    if !clean {
        return;
    }
    // Moved: everything has arrived, so the old ones can go.
    for (z, m) in zips {
        if let Err(e) = archive::edit(&z, &archive::Edit { drop: m, ..Default::default() }, live) {
            give_up(&z, e);
        }
    }
    if dest.is_some() && !near_gone.is_empty() {
        let r = shell::recycle(&near_gone, &live.cancel, &|_| {});
        // It is in the zip, but the old one is still there too.
        if let Some((p, e)) = r.failed.into_iter().next().or_else(|| r.refused.into_iter().next().map(|p| (p, err(50))))
        {
            ui.trouble(&Trouble { what: What::Delete, path: p, error: e.clone(), who: vec![], admin: false });
            out.lock().unwrap().error.get_or_insert(e);
        }
    }
}
/// Names used at the top, and which sources were not, or not wholly, added.
type Added = (Vec<String>, Vec<String>);
/// Add files and folders to a zip. None when cancelled.
fn put_in<'a>(
    zip: &str,
    at: &str,
    from: impl Iterator<Item = &'a String>,
    ui: &dyn Ui,
    live: &Live,
) -> Result<Option<Added>> {
    let have = archive::names(zip)?;
    let base = if at.is_empty() { String::new() } else { format!("{at}/") };
    let mut edit = archive::Edit::default();
    let (mut made, mut clash, mut ask, mut kept) = (vec![], vec![], vec![], vec![]);
    let mut used = HashSet::new();
    let number = |n: &str, dir: bool, used: &HashSet<String>| {
        let (d, leaf) = n.rsplit_once('/').unwrap_or(("", n));
        let (stem, ext) = leaf.rfind('.').filter(|&p| p > 0 && !dir).map_or((leaf, ""), |p| leaf.split_at(p));
        (2..)
            .map(|i| format!("{d}{}{stem} ({i}){ext}", if d.is_empty() { "" } else { "/" }))
            .find(|t| !have.contains_key(&t.to_lowercase()) && !used.contains(&t.to_lowercase()))
            .unwrap()
    };
    for p in from {
        if real(p).is_some_and(|a| real(zip).is_some_and(|z| z == a || z.starts_with(&format!("{a}\\")))) {
            return Err(Error::new(E_FAIL, "A zip file can't be put into itself."));
        }
        let Some((_, name)) = split(p) else { continue };
        let mut all = vec![];
        let mut top = format!("{base}{name}");
        if !used.insert(top.to_lowercase()) {
            // Another one of that name, from elsewhere, is going in as well.
            top = number(&top, meta(p)?.dir(), &used);
            used.insert(top.to_lowercase());
        }
        archive::walk(p, &top, &mut all)?;
        made.push(top[base.len()..].to_string());
        let hit = all.iter().any(|(_, n, dir)| have.get(&n.to_lowercase()).is_some_and(|h| !(*dir && h.0)));
        if !hit {
            edit.add.push((p.clone(), all[0].1.clone()));
            continue;
        }
        // Some names are taken, so each file is decided on its own.
        for (src, n, dir) in all {
            match have.get(&n.to_lowercase()) {
                Some(h) if dir && h.0 => {}
                Some(h) => {
                    let m = meta(&src)?;
                    clash.push(Clash {
                        src: Side { path: src.clone(), size: m.size, time: m.time, dir },
                        dst: Side { path: join(zip, &n.replace('/', "\\")), size: h.1, time: h.2, dir: h.0 },
                        can_replace: !dir && !h.0,
                    });
                    ask.push((src, n, dir, p));
                }
                None if dir => {}
                None => edit.add.push((src, n)),
            }
        }
    }
    if !clash.is_empty() {
        let Some(picks) = ui.clashes(&clash) else { return Ok(None) };
        for ((src, n, dir, p), pick) in ask.into_iter().zip(picks) {
            match pick {
                Pick::Skip => kept.push(p.clone()),
                Pick::Replace if !dir && !have[&n.to_lowercase()].0 => {
                    edit.drop.push(n.clone());
                    edit.add.push((src, n));
                }
                _ => {
                    let to = number(&n, dir, &used);
                    used.insert(to.to_lowercase());
                    edit.add.push((src, to));
                }
            }
        }
    }
    if edit.add.is_empty() {
        return Ok(Some((made, kept)));
    }
    archive::edit(zip, &edit, live)?;
    Ok(Some((made, kept)))
}

fn new_item(want: &str, file: bool, ui: &dyn Ui, out: &Mutex<Outcome>) {
    let mut n = 0;
    loop {
        let p = if n == 0 { want.to_string() } else { variant(want, !file, Names::Ask, n) };
        let r = if file { std::fs::File::create_new(long(&p)).map(|_| ()) } else { std::fs::create_dir(long(&p)) };
        let mut o = out.lock().unwrap();
        match r.map_err(win) {
            Ok(()) => {
                o.undo.push(Undo::Remove { at: p.clone() });
                o.created.push(p);
                return;
            }
            Err(e) if taken(&e) => n += 1,
            Err(error) => {
                let admin = code(&error) == 5 && !elevated();
                match ui.trouble(&Trouble {
                    what: What::Create,
                    path: p.clone(),
                    error: error.clone(),
                    who: vec![],
                    admin,
                }) {
                    Answer::Retry => {}
                    Answer::Admin => {
                        // An empty source stands for "make a new one".
                        o.admin.push((
                            Act::Copy,
                            Task {
                                src: if file { "file" } else { "folder" }.into(),
                                dst: p,
                                names: Names::Ask,
                                pick: None,
                            },
                        ));
                        return;
                    }
                    _ => {
                        o.error = Some(error);
                        return;
                    }
                }
            }
        }
    }
}

fn delete(items: Vec<String>, permanent: bool, ui: &dyn Ui, live: &Live, out: &Mutex<Outcome>) {
    let (no, mut items): (Vec<String>, Vec<String>) = items.into_iter().partition(|p| is_root(p) || shell::vital(p));
    if let Some(p) = no.first() {
        out.lock().unwrap().error = Some(err(5));
        if ui.trouble(&Trouble { what: What::Vital, path: p.clone(), error: err(5), who: vec![], admin: false })
            == Answer::Cancel
        {
            live.cancel.store(true, Relaxed);
            return;
        }
    }
    if items.is_empty() {
        return;
    }
    *live.head.lock().unwrap() = format!("Deleting {}", count_of(&items));
    let stop = || {
        live.cancel.store(true, Relaxed);
    };
    let tasks = |v: Vec<String>| {
        v.into_iter().map(|src| Task { src, dst: String::new(), names: Names::Ask, pick: None }).collect::<Vec<_>>()
    };
    if permanent || items.iter().all(|p| bin_note(p).is_some()) {
        if !ui.confirm(&Confirm::Destroy(&items, Why::Asked)) {
            return stop();
        }
        return run(Act::Delete, tasks(items), ui, live, out);
    }
    if shell::confirm_recycle() && !ui.confirm(&Confirm::Recycle(&items)) {
        return stop();
    }
    let mut refused = vec![];
    let mut skip_all = false;
    let mut admin_all = false;
    let total = items.len() as u64;
    live.all_files.store(total, Relaxed);
    live.counted.store(true, Relaxed);
    while !items.is_empty() && live.go() {
        let done = total - items.len() as u64;
        let r = shell::recycle(&items, &live.cancel, &|n| live.files.store(done + n as u64, Relaxed));
        items.clear();
        out.lock().unwrap().undo.extend(r.undo);
        refused.extend(r.refused);
        for (p, e) in r.failed {
            if live.stopped() {
                break;
            }
            if meta(&p).is_err_and(|e| matches!(code(&e), 2 | 3)) {
                continue;
            }
            let e = plain(e);
            let denied = code(&e) == 5;
            let who = if matches!(code(&e), 5 | 32) { users_of(&[&p]) } else { vec![] };
            let admin = denied && who.is_empty() && !elevated();
            let a = if skip_all {
                Answer::Skip
            } else if admin && admin_all {
                Answer::Admin
            } else {
                ui.trouble(&Trouble { what: What::Delete, path: p.clone(), error: e.clone(), who, admin })
            };
            match a {
                Answer::Retry => items.push(p),
                Answer::Admin => {
                    admin_all = true;
                    out.lock()
                        .unwrap()
                        .admin
                        .push((Act::Recycle, Task { src: p, dst: String::new(), names: Names::Ask, pick: None }));
                }
                a => {
                    skip_all |= a == Answer::SkipAll;
                    out.lock().unwrap().error.get_or_insert(e);
                    if a == Answer::Cancel {
                        stop();
                    }
                }
            }
        }
    }
    if !refused.is_empty() && !live.stopped() {
        if ui.confirm(&Confirm::Destroy(&refused, Why::NoBin)) {
            run(Act::Delete, tasks(refused), ui, live, out);
        } else {
            out.lock().unwrap().error.get_or_insert(err(1223));
        }
    }
}
/// The shell's own error numbers, as the usual Windows ones.
fn plain(e: Error) -> Error {
    match e.code().0 as u32 {
        0x80270002 | 0x80270021 | 0x80270022 | 0x8027003F => err(5),
        0x80270027 | 0x80270028 => err(32),
        _ => e,
    }
}

// ---------------------------------------------------------------- administrator part

const LETTERS: [(Act, &str); 4] = [(Act::Copy, "-c"), (Act::Move, "-m"), (Act::Delete, "-d"), (Act::Recycle, "-b")];

fn helper_args(v: &[(Act, Task)]) -> Vec<String> {
    let mut a = vec![];
    let mut last = None;
    for (act, t) in v {
        if last != Some(*act) {
            a.push(LETTERS.iter().find(|l| l.0 == *act).unwrap().1.to_string());
            last = Some(*act);
        }
        let p = match t.pick {
            Some(Pick::Replace) => 'r',
            Some(Pick::Both) => 'b',
            Some(Pick::Skip) => 's',
            None => 'a',
        };
        let n = match t.names {
            Names::Ask => "",
            Names::Copy => "c",
            Names::Rename => "n",
        };
        a.push(format!("{p}{n}|{}", t.src));
        a.push(t.dst.clone());
    }
    a
}
/// Run a program with administrator rights and wait. None if the user refused.
pub fn run_admin(exe: &str, args: &str) -> Option<u32> {
    use windows::Win32::System::Threading::*;
    use windows::Win32::UI::Shell::*;
    let (exe, args) = (engine::wide(exe), engine::wide(args));
    let mut i = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: windows_core::w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: 1,
        ..Default::default()
    };
    unsafe {
        if ShellExecuteExW(&mut i).is_err() || i.hProcess.is_invalid() {
            return None;
        }
        let mut c = 1;
        WaitForSingleObject(i.hProcess, INFINITE);
        let _ = GetExitCodeProcess(i.hProcess, &mut c);
        let _ = CloseHandle(i.hProcess);
        Some(c)
    }
}
/// Run those steps in a copy of this program with administrator rights.
/// Windows asks the user first. Whether all of it worked, and how to undo it.
fn ask_admin(v: &[(Act, Task)]) -> (bool, Vec<Undo>) {
    use windows::Win32::System::Threading::*;
    use windows::Win32::UI::Shell::*;
    let Ok(exe) = std::env::current_exe() else { return (false, vec![]) };
    let (mut ok, mut undo) = (true, vec![]);
    let mut left = v;
    while !left.is_empty() {
        // A command line holds 32,767 characters.
        let mut size = 0;
        let n = left
            .iter()
            .take_while(|(_, t)| {
                size += t.src.encode_utf16().count() + t.dst.encode_utf16().count() + 20;
                size < 30_000
            })
            .count()
            .max(1);
        let args = helper_args(&left[..n]).iter().map(|a| format!(" \"{a}\"")).collect::<String>();
        left = &left[n..];
        let ear = Ear::new();
        let (exe, args) = (
            engine::wide(&exe.to_string_lossy()),
            engine::wide(&format!(
                "--files{}{args}",
                ear.as_ref().map_or(String::new(), |e| format!(" --say {}", e.name))
            )),
        );
        let mut i = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: windows_core::w!("runas"),
            lpFile: PCWSTR(exe.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            nShow: 1,
            ..Default::default()
        };
        unsafe {
            if ShellExecuteExW(&mut i).is_err() || i.hProcess.is_invalid() {
                return (false, undo); // refused
            }
            let mut c = 1;
            WaitForSingleObject(i.hProcess, INFINITE);
            let _ = GetExitCodeProcess(i.hProcess, &mut c);
            undo.extend(ear.map_or(vec![], |e| e.hear(GetProcessId(i.hProcess))));
            let _ = CloseHandle(i.hProcess);
            ok &= c == 0;
        }
    }
    (ok, undo)
}

/// Where the administrator copy reports how to undo what it did. A pipe rather
/// than a file: a program with those rights must not write to a place that
/// others can choose.
struct Ear {
    name: String,
    heard: std::thread::JoinHandle<(u32, Vec<u8>)>,
}
const EAR: &str = r"\\.\pipe\swiftexplorer-undo-";
impl Ear {
    fn new() -> Option<Ear> {
        use std::io::Read;
        use std::os::windows::io::{AsRawHandle, FromRawHandle};
        use windows::Win32::System::Pipes::*;
        static N: AtomicU64 = AtomicU64::new(0);
        let seed =
            std::hash::BuildHasher::hash_one(&std::collections::hash_map::RandomState::new(), N.fetch_add(1, Relaxed));
        let name = format!("{EAR}{}-{seed:016x}", std::process::id());
        let h = unsafe {
            CreateNamedPipeW(
                PCWSTR(engine::wide(&name).as_ptr()),
                PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                0,
                1 << 16,
                0,
                None,
            )
        };
        if h.is_invalid() {
            return None;
        }
        let f = unsafe { std::fs::File::from_raw_handle(h.0) };
        let heard = std::thread::spawn(move || {
            let h = HANDLE(f.as_raw_handle());
            let (mut who, mut b) = (0, vec![]);
            unsafe {
                let _ = ConnectNamedPipe(h, None); // "already connected" is fine
                let _ = GetNamedPipeClientProcessId(h, &mut who);
            }
            let _ = f.take(64 << 20).read_to_end(&mut b);
            (who, b)
        });
        Some(Ear { name, heard })
    }
    /// What was said, if it was that process which said it. Call this once the
    /// process has ended.
    fn hear(self, who: u32) -> Vec<Undo> {
        // Frees the listener if nobody came.
        let _ = std::fs::File::options().write(true).open(&self.name);
        self.heard.join().ok().filter(|h| h.0 == who).map_or(vec![], |h| unpack(&h.1))
    }
}
fn say(name: &str, undo: &[Undo]) {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;
    if !name.starts_with(EAR) {
        return;
    }
    // Whoever listens may learn who we are, but not act with our rights.
    const IDENTIFY: u32 = 1 << 16;
    if let Ok(mut f) = std::fs::File::options().write(true).security_qos_flags(IDENTIFY).open(name) {
        let _ = f.write_all(&pack(undo));
    }
}
/// One step a line, its parts divided by zeros. Paths hold neither.
fn pack(v: &[Undo]) -> Vec<u8> {
    v.iter()
        .map(|u| match u {
            Undo::MoveBack { at, dir, name } => format!("m\0{at}\0{dir}\0{name}\n"),
            Undo::Remove { at } => format!("r\0{at}\n"),
        })
        .collect::<String>()
        .into_bytes()
}
fn unpack(b: &[u8]) -> Vec<Undo> {
    let whole = |p: &str| p.starts_with(r"\\") || p.as_bytes().get(1..3) == Some(b":\\");
    let line = |l: &str| match l.split('\0').collect::<Vec<_>>()[..] {
        ["m", at, dir, name] if whole(at) && whole(dir) && !name.is_empty() && !name.contains(['\\', '/']) => {
            Some(Undo::MoveBack { at: at.into(), dir: dir.into(), name: name.into() })
        }
        ["r", at] if whole(at) => Some(Undo::Remove { at: at.into() }),
        _ => None,
    };
    // Half a report could undo half a step, so it is all or nothing.
    String::from_utf8(b.to_vec())
        .ok()
        .filter(|s| s.is_empty() || s.ends_with('\n'))
        .and_then(|s| s.lines().map(line).collect())
        .unwrap_or_default()
}
/// `--files`: what `ask_admin` started. True when all of it worked.
pub fn run_alone(args: &[String]) -> bool {
    let (to, args) = match args {
        [a, to, rest @ ..] if a == "--say" => (Some(to), rest),
        a => (None, a),
    };
    let mut groups: Vec<(Act, Vec<Task>)> = vec![];
    let mut i = args.iter();
    while let Some(a) = i.next() {
        if let Some(l) = LETTERS.iter().find(|l| l.1 == a) {
            groups.push((l.0, vec![]));
            continue;
        }
        let (Some((p, src)), Some(dst), Some(g)) = (a.split_once('|'), i.next(), groups.last_mut()) else {
            return false;
        };
        let pick = match p.get(..1) {
            Some("r") => Some(Pick::Replace),
            Some("b") => Some(Pick::Both),
            Some("s") => Some(Pick::Skip),
            _ => None,
        };
        let names = match p.get(1..) {
            Some("c") => Names::Copy,
            Some("n") => Names::Rename,
            _ => Names::Ask,
        };
        g.1.push(Task { src: src.into(), dst: dst.clone(), names, pick });
    }
    let theme = crate::gfx::Theme::new(shell::dark_mode(), shell::accent());
    let d = jobs::run(Look { owner: 0, theme }, move |ui, live| {
        let out = Mutex::new(Outcome::default());
        *live.head.lock().unwrap() = "Working as administrator".into();
        for (act, tasks) in groups {
            if act == Act::Recycle {
                delete(tasks.into_iter().map(|t| t.src).collect(), false, ui, live, &out);
                continue;
            }
            let (new, tasks): (Vec<Task>, Vec<Task>) =
                tasks.into_iter().partition(|t| matches!(t.src.as_str(), "file" | "folder"));
            for t in new {
                new_item(&t.dst, t.src == "file", ui, &out);
            }
            run(act, tasks, ui, live, &out);
        }
        let o = out.into_inner().unwrap();
        let bad = o.error.or(live.stopped().then(|| err(1223)));
        OpDone { undo: o.undo, created: vec![], error: bad }
    });
    if let Some(to) = to {
        say(to, &d.undo);
    }
    d.error.is_none()
}

#[cfg(test)]
mod tests;
