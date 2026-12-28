//! What is inside zip files, and on phones and cameras: listing, taking things
//! out, and changing a zip.
//!
//! A zip is never changed in place. The new one is written beside it and swapped
//! in once complete, so a failure or a cancel leaves the old one as it was.
use crate::engine::{ATTR_DIR, Entry, Listing, extended};
use crate::files::{self, Live, err, long, meta};
use crate::shell::{self, Pidl, VirtualItem, join, split};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{IBindCtx, IStream, STREAM_SEEK_SET};
use windows::Win32::UI::Shell::*;
use windows_core::{Error, Interface, PCWSTR, Result};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

/// How Windows names what is on a phone: under This PC, by its USB address.
const DEVICE: &str = r"::{20d04fe0-3aea-1069-a2d8-08002b30309d}\\\?\";

pub fn fail(e: impl ToString) -> Error {
    Error::new(E_FAIL, e.to_string())
}

/// Whether a path looks as if it leads into a zip file. Asks no disk.
pub fn looks(p: &str) -> bool {
    !p.starts_with("::") && zips(p).next().is_some()
}
/// Where each part that ends in ".zip" stops.
fn zips(p: &str) -> impl Iterator<Item = usize> + '_ {
    let l = p.to_ascii_lowercase();
    p.match_indices('\\').map(|x| x.0).chain([p.len()]).filter(move |&i| l[..i].ends_with(".zip"))
}
/// Of these names, whether to copy them ourselves: some are in a zip or on a
/// phone, or go into a zip, and the rest are files. Windows moves things off a
/// phone, since that deletes them there.
pub fn mine(names: &[String], to_zip: bool, cut: bool) -> bool {
    !names.is_empty()
        && names.iter().all(|p| ours(p) || !p.starts_with("::") && p.contains('\\'))
        && (to_zip || names.iter().any(|p| ours(p)))
        && !(cut && names.iter().any(|p| on_device(p)))
}

/// The zip file and the way inside it, with "/" between folders.
pub fn inside(p: &str) -> Option<(String, String)> {
    if p.starts_with("::") {
        return None;
    }
    let i = zips(p).find(|&i| std::fs::metadata(long(&p[..i])).is_ok_and(|m| m.is_file()))?;
    Some((p[..i].into(), p[i..].trim_matches('\\').replace('\\', "/")))
}
pub fn on_device(p: &str) -> bool {
    p.to_ascii_lowercase().starts_with(DEVICE)
}
/// Whether we can fetch this ourselves, going by its name.
pub fn ours(p: &str) -> bool {
    looks(p) || on_device(p)
}

// ---------------------------------------------------------------- reading

/// The parts of a name inside a zip, or None for one that tries to lead out.
fn parts(n: &str) -> Option<Vec<&str>> {
    let v: Vec<&str> = n.split(['/', '\\']).filter(|s| !s.is_empty() && *s != ".").collect();
    (!v.is_empty() && !v.contains(&"..")).then_some(v)
}
/// A name part that Windows can create.
fn safe(s: &str) -> String {
    let t: String = s.chars().map(|c| if c < ' ' || "<>:\"|?*\\/".contains(c) { '_' } else { c }).collect();
    let t = t.trim_end_matches(['.', ' ']);
    let stem = t.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit();
    if t.is_empty() || device { format!("_{t}") } else { t.into() }
}

type Archive = ZipArchive<BufReader<File>>;
fn read(zip: &str) -> Result<Archive> {
    let f = File::open(long(zip)).map_err(Error::from)?;
    ZipArchive::new(BufReader::with_capacity(64 << 10, f))
        .map_err(|e| fail(format!("This zip file can't be read: {e}")))
}

/// A folder of a zip. None when `at` is a file in it.
#[allow(clippy::type_complexity)]
pub fn list(zip: &str, at: &str) -> Result<Option<(Listing, Vec<VirtualItem>)>> {
    let z = read(zip)?;
    let here: Vec<String> = at.split('/').filter(|s| !s.is_empty()).map(|s| s.to_lowercase()).collect();
    let base = if at.is_empty() { zip.to_string() } else { join(zip, &at.replace('/', "\\")) };
    let mut found = here.is_empty();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<(String, Entry)> = vec![];
    for i in 0..z.len() {
        let Ok(e) = z.by_index_data(i) else { continue };
        let Ok(n) = e.name() else { continue };
        let Some(v) = parts(&n) else { continue };
        if v.len() < here.len() || !v.iter().zip(&here).all(|(a, b)| a.to_lowercase() == *b) {
            continue;
        }
        if v.len() == here.len() {
            if !here.is_empty() && !e.is_dir() {
                return Ok(None);
            }
            found = true;
            continue;
        }
        found = true;
        let name = v[here.len()];
        let dir = v.len() > here.len() + 1 || e.is_dir();
        let exact = v.len() == here.len() + 1;
        let time = if exact { e.last_modified().map_or(0, filetime) } else { 0 };
        let new = Entry {
            attrs: if dir { ATTR_DIR } else { 0 },
            size: if dir { 0 } else { e.size() },
            modified: time,
            ..Default::default()
        };
        match seen.get(&name.to_lowercase()) {
            Some(&k) if exact || !dir => out[k].1 = Entry { attrs: new.attrs | out[k].1.attrs & ATTR_DIR, ..new },
            Some(_) => {}
            None => {
                seen.insert(name.to_lowercase(), out.len());
                out.push((name.into(), new));
            }
        }
    }
    if !found {
        return Err(err(3));
    }
    let mut types: HashMap<String, String> = HashMap::new();
    let mut l = Listing::default();
    let items = out
        .into_iter()
        .map(|(name, e)| {
            l.push(&name.encode_utf16().collect::<Vec<_>>(), e);
            let ext = if e.is_dir() {
                "\\".into()
            } else {
                name.rfind('.').map(|p| name[p..].to_lowercase()).unwrap_or_default()
            };
            let type_name = types
                .entry(ext.clone())
                .or_insert_with(|| shell::type_name(if e.is_dir() { "" } else { &ext }, e.is_dir()))
                .clone();
            VirtualItem {
                pidl: Pidl(std::ptr::null_mut()),
                parse: join(&base, &name),
                is_fs: false,
                folder: e.is_dir(),
                type_name,
                space: None,
                props: vec![],
                pinned: false,
            }
        })
        .collect();
    Ok(Some((l, items)))
}

/// Zips keep local time.
fn filetime(t: zip::DateTime) -> i64 {
    use windows::Win32::System::Time::{SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime};
    let l = SYSTEMTIME {
        wYear: t.year(),
        wMonth: t.month() as u16,
        wDay: t.day() as u16,
        wHour: t.hour() as u16,
        wMinute: t.minute() as u16,
        wSecond: t.second() as u16,
        ..Default::default()
    };
    let (mut u, mut f) = (SYSTEMTIME::default(), FILETIME::default());
    unsafe {
        if TzSpecificLocalTimeToSystemTime(None, &l, &mut u).is_err() || SystemTimeToFileTime(&u, &mut f).is_err() {
            return 0;
        }
    }
    (f.dwHighDateTime as i64) << 32 | f.dwLowDateTime as i64
}
fn local(t: i64) -> zip::DateTime {
    crate::info::local_time(t)
        .and_then(|t| {
            zip::DateTime::from_date_and_time(
                t.wYear,
                t.wMonth as u8,
                t.wDay as u8,
                t.wHour as u8,
                t.wMinute as u8,
                t.wSecond as u8,
            )
            .ok()
        })
        .unwrap_or_default()
}

/// How many leading parts of `v` name one of the wanted members.
fn wanted(v: &[&str], members: &HashSet<String>) -> Option<usize> {
    if members.contains("") {
        return Some(0);
    }
    let mut p = String::new();
    for (i, s) in v.iter().enumerate() {
        if i > 0 {
            p.push('/');
        }
        p.push_str(&s.to_lowercase());
        if members.contains(&p) {
            return Some(i + 1);
        }
    }
    None
}
fn lower(v: &[String]) -> HashSet<String> {
    v.iter().map(|m| m.to_lowercase()).collect()
}

/// Whether the members are free of passwords and rare compression.
pub fn can(zip: &str, members: &[String]) -> bool {
    let (Ok(z), m) = (read(zip), lower(members)) else { return true };
    (0..z.len()).filter_map(|i| z.by_index_data(i).ok()).all(|e| {
        let odd = e.encrypted() || !matches!(e.compression(), CompressionMethod::Stored | CompressionMethod::Deflated);
        !odd || !e.name().is_ok_and(|n| parts(&n).is_some_and(|v| wanted(&v, &m).is_some()))
    })
}

struct Piece {
    index: usize,
    to: String,
    time: i64,
}
/// Take members, and everything in them, out into an existing folder.
pub fn extract(zip: &str, members: &[String], to: &str, lanes: usize, live: &Live) -> Result<()> {
    let z = read(zip)?;
    let m = lower(members);
    let (mut dirs, mut made, mut used, mut pieces, mut total) = (vec![], HashSet::new(), HashSet::new(), vec![], 0u64);
    for i in 0..z.len() {
        let Ok(e) = z.by_index_data(i) else { continue };
        let Ok(n) = e.name() else { continue };
        let Some(v) = parts(&n) else { continue };
        let Some(k) = wanted(&v, &m) else { continue };
        let v: Vec<String> = v[k.saturating_sub(1)..].iter().map(|s| safe(s)).collect();
        let deep = if e.is_dir() { v.len() } else { v.len() - 1 };
        let mut p = to.to_string();
        for s in &v[..deep] {
            p = join(&p, s);
            if made.insert(p.to_lowercase()) {
                dirs.push(p.clone());
            }
        }
        if !e.is_dir() {
            // Zips can hold names that Windows cannot tell apart.
            let last = &v[deep];
            let (stem, ext) = last.rfind('.').filter(|&p| p > 0).map_or((&last[..], ""), |p| last.split_at(p));
            let t = (1..)
                .map(|n| join(&p, &if n == 1 { last.clone() } else { format!("{stem} ({n}){ext}") }))
                .find(|t| !used.contains(&t.to_lowercase()) && !made.contains(&t.to_lowercase()))
                .unwrap();
            used.insert(t.to_lowercase());
            total += e.size();
            pieces.push(Piece { index: i, to: t, time: e.last_modified().map_or(0, filetime) });
        }
    }
    if dirs.is_empty() && pieces.is_empty() && !m.contains("") {
        return Err(err(2));
    }
    if files::free_space(to).is_some_and(|f| f < total) {
        return Err(err(112));
    }
    live.all_bytes.fetch_add(total, Relaxed);
    live.all_files.fetch_add(pieces.len() as u64, Relaxed);
    live.counted.store(true, Relaxed);
    for d in &dirs {
        std::fs::create_dir_all(long(d)).map_err(Error::from)?;
    }
    // Files from a downloaded zip count as downloaded, too.
    let mark = std::fs::read(long(&format!("{zip}:Zone.Identifier"))).ok().filter(|b| b.len() < 65536);
    let next = AtomicUsize::new(0);
    let bad = Mutex::new(None);
    let work = |mut z: Archive| {
        let mut buf = vec![0u8; 256 << 10];
        while let Some(p) = pieces.get(next.fetch_add(1, Relaxed)) {
            if !live.go() || bad.lock().unwrap().is_some() {
                return;
            }
            *live.name.lock().unwrap() = split(&p.to).map_or(String::new(), |x| x.1);
            if let Err(e) = piece(&mut z, p, mark.as_deref(), &mut buf, live) {
                let _ = std::fs::remove_file(long(&p.to)); // our own unfinished file
                if !live.stopped() {
                    bad.lock().unwrap().get_or_insert(e);
                }
                return;
            }
            live.files.fetch_add(1, Relaxed);
        }
    };
    let n = lanes.min(pieces.len().div_ceil(8)).max(1);
    std::thread::scope(|s| {
        for _ in 1..n {
            if let Ok(z) = read(zip) {
                s.spawn(|| work(z));
            }
        }
        work(z);
    });
    match bad.into_inner().unwrap() {
        Some(e) => Err(e),
        None if live.stopped() => Err(err(1223)),
        None => Ok(()),
    }
}
fn piece(z: &mut Archive, p: &Piece, mark: Option<&[u8]>, buf: &mut [u8], live: &Live) -> Result<()> {
    let name = split(&p.to).map_or(String::new(), |x| x.1);
    let mut e = z.by_index(p.index).map_err(|e| fail(format!("{name}: {e}")))?;
    let f = File::create_new(long(&p.to)).map_err(Error::from)?;
    pump(&mut |b| e.read(b).map_err(|e| fail(format!("{name} is damaged in the zip file: {e}"))), &f, buf, live)?;
    finish(&f, &p.to, mark, p.time);
    Ok(())
}
fn pump(from: &mut dyn FnMut(&mut [u8]) -> Result<usize>, mut to: &File, buf: &mut [u8], live: &Live) -> Result<()> {
    loop {
        if !live.go() {
            return Err(err(1223));
        }
        let n = from(buf)?;
        if n == 0 {
            return Ok(());
        }
        to.write_all(&buf[..n]).map_err(Error::from)?;
        live.bytes.fetch_add(n as u64, Relaxed);
    }
}
fn finish(f: &File, path: &str, mark: Option<&[u8]>, time: i64) {
    if let Some(m) = mark {
        let _ = std::fs::write(long(&format!("{path}:Zone.Identifier")), m);
    }
    const EPOCH: i64 = 116_444_736_000_000_000;
    if time > EPOCH {
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_nanos((time - EPOCH) as u64 * 100);
        let _ = f.set_times(std::fs::FileTimes::new().set_modified(t));
    }
}

/// One file of a zip as a read-only copy, for opening or previewing. None when
/// only Windows can get at it.
pub fn copy_of(path: &str, most: u64) -> Result<Option<String>> {
    let (zip, at) = inside(path).ok_or_else(|| err(2))?;
    let m = [at];
    if !can(&zip, &m) {
        return Ok(None);
    }
    let z = read(&zip)?;
    let want = lower(&m);
    let size: u64 = (0..z.len())
        .filter_map(|i| z.by_index_data(i).ok())
        .filter(|e| e.name().is_ok_and(|n| parts(&n).is_some_and(|v| wanted(&v, &want).is_some())))
        .map(|e| e.size())
        .sum();
    if size > most {
        return Err(fail("This file is too large to preview from inside a zip file."));
    }
    let d = files::temp_dir("Zip")?;
    extract(&zip, &m, &d, 1, &Live::default())?;
    let e = std::fs::read_dir(long(&d)).ok().and_then(|mut r| r.next()).and_then(|e| e.ok()).ok_or_else(|| err(2))?;
    let to = join(&d, &e.file_name().to_string_lossy());
    let _ = files::set_attrs(&to, 1);
    Ok(Some(to))
}

// ---------------------------------------------------------------- changing

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edit {
    /// Members to leave out, with all that is in them.
    pub drop: Vec<String>,
    /// Members and their new last part.
    pub rename: Vec<(String, String)>,
    /// Files and folders on disk, and what they are called inside.
    pub add: Vec<(String, String)>,
    /// A new empty folder or file.
    pub folder: Option<String>,
    pub file: Option<String>,
}

/// The names in a zip, in lower case; true for folders.
pub fn names(zip: &str) -> Result<HashMap<String, (bool, u64, i64)>> {
    let z = read(zip)?;
    let mut m = HashMap::new();
    for i in 0..z.len() {
        let Ok(e) = z.by_index_data(i) else { continue };
        let Ok(n) = e.name() else { continue };
        let Some(v) = parts(&n) else { continue };
        for k in 1..v.len() {
            m.entry(v[..k].join("/").to_lowercase()).or_insert((true, 0, 0));
        }
        m.insert(v.join("/").to_lowercase(), (e.is_dir(), e.size(), e.last_modified().map_or(0, filetime)));
    }
    Ok(m)
}

/// Everything under a file or folder: path on disk, name inside, folder?
pub fn walk(path: &str, name: &str, out: &mut Vec<(String, String, bool)>) -> Result<()> {
    let m = meta(path)?;
    out.push((path.into(), name.into(), m.dir()));
    if m.dir() && !m.link {
        for e in std::fs::read_dir(long(path)).map_err(Error::from)? {
            let n = e.map_err(Error::from)?.file_name().to_string_lossy().into_owned();
            walk(&join(path, &n), &format!("{name}/{n}"), out)?;
        }
    }
    Ok(())
}

pub fn edit(zip: &str, c: &Edit, live: &Live) -> Result<()> {
    files::fence(zip);
    let before = meta(zip)?;
    if before.attrs & 1 != 0 {
        return Err(fail("This zip file is read-only."));
    }
    let (dir, name) = split(zip).ok_or_else(|| err(3))?;
    let new = shell::free_name(&dir, &format!("~{name}"), ".tmp");
    let r = rewrite(zip, &new, c, live).and_then(|_| {
        let now = meta(zip)?;
        if (now.size, now.time) != (before.size, before.time) {
            return Err(fail("Another program changed this zip file meanwhile, so nothing was done."));
        }
        use windows::Win32::Storage::FileSystem::{REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW};
        // Keeps the permissions and the marks of the old file.
        unsafe {
            ReplaceFileW(
                PCWSTR(extended(zip).as_ptr()),
                PCWSTR(extended(&new).as_ptr()),
                PCWSTR::null(),
                REPLACEFILE_IGNORE_MERGE_ERRORS,
                None,
                None,
            )
        }
    });
    if r.is_err() {
        if meta(zip).is_ok() {
            let _ = std::fs::remove_file(long(&new)); // our own unfinished file
        } else if meta(&new).is_ok() {
            // Windows took the old file away and then failed: this is the only
            // one left, and it is complete.
            return std::fs::rename(long(&new), long(zip)).map_err(|_| {
                fail(format!("The zip file could not get its name back. It is complete, and is now called {new}"))
            });
        }
    }
    r
}
fn rewrite(zip: &str, new: &str, c: &Edit, live: &Live) -> Result<()> {
    let mut z = read(zip)?;
    let drop = lower(&c.drop);
    let rename: HashMap<String, &str> = c.rename.iter().map(|(a, b)| (a.to_lowercase(), b.as_str())).collect();
    let mut add = vec![];
    for (p, n) in &c.add {
        walk(p, n, &mut add)?;
    }
    let old: u64 = (0..z.len()).filter_map(|i| z.by_index_data(i).ok()).map(|e| e.compressed_size()).sum();
    let more: u64 = add.iter().filter(|a| !a.2).filter_map(|a| meta(&a.0).ok()).map(|m| m.size).sum();
    live.all_bytes.fetch_add(old + more, Relaxed);
    live.all_files.fetch_add((z.len() + add.len()) as u64, Relaxed);
    live.counted.store(true, Relaxed);
    let mut w = ZipWriter::new(BufWriter::with_capacity(1 << 20, File::create_new(long(new)).map_err(Error::from)?));
    w.set_raw_comment(z.comment().into()).map_err(fail)?;
    let mut have = HashSet::new();
    let mut buf = vec![0u8; 256 << 10];
    for i in 0..z.len() {
        if !live.go() {
            return Err(err(1223));
        }
        let e = z.by_index_raw(i).map_err(fail)?;
        let (size, is_dir) = (e.compressed_size(), e.is_dir());
        let full = e.name().map(|n| n.into_owned()).unwrap_or_default();
        let v = parts(&full).unwrap_or_default();
        if wanted(&v, &drop).is_none() || v.is_empty() {
            let mut to = None;
            for k in 1..=v.len() {
                if let Some(n) = rename.get(&v[..k].join("/").to_lowercase()) {
                    let mut t: Vec<&str> = v.clone();
                    t[k - 1] = n;
                    to = Some(t.join("/") + if is_dir { "/" } else { "" });
                }
            }
            have.insert(to.as_deref().unwrap_or(&full).trim_end_matches('/').to_lowercase());
            match to {
                Some(t) => w.raw_copy_file_rename(e, t),
                None => w.raw_copy_file(e),
            }
            .map_err(fail)?;
        }
        live.bytes.fetch_add(size, Relaxed);
        live.files.fetch_add(1, Relaxed);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as i64 / 100 + 116_444_736_000_000_000);
    let how = |time: i64, size: u64| {
        SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(local(time))
            .large_file(size >= u32::MAX as u64)
    };
    if let Some(n) = &c.folder {
        w.add_directory(format!("{n}/"), how(now, 0)).map_err(fail)?;
    }
    if let Some(n) = &c.file {
        w.start_file(n.as_str(), how(now, 0)).map_err(fail)?;
    }
    for (path, name, dir) in add {
        *live.name.lock().unwrap() = name.clone();
        let m = meta(&path)?;
        if dir {
            if !have.contains(&name.to_lowercase()) {
                w.add_directory(format!("{name}/"), how(m.time, 0)).map_err(fail)?;
            }
        } else {
            let mut f = File::open(long(&path)).map_err(Error::from)?;
            w.start_file(name.as_str(), how(m.time, m.size)).map_err(fail)?;
            loop {
                if !live.go() {
                    return Err(err(1223));
                }
                let n = f.read(&mut buf).map_err(Error::from)?;
                if n == 0 {
                    break;
                }
                w.write_all(&buf[..n]).map_err(Error::from)?;
                live.bytes.fetch_add(n as u64, Relaxed);
            }
        }
        live.files.fetch_add(1, Relaxed);
    }
    let f = w.finish().map_err(fail)?.into_inner().map_err(|e| Error::from(e.into_error()))?;
    f.sync_all().map_err(Error::from)
}

// ---------------------------------------------------------------- phones and cameras

/// Copy something from a device, or any other place that offers its files as
/// streams, into an existing folder.
pub fn fetch(name: &str, to: &str, live: &Live) -> Result<()> {
    let mut all = vec![];
    find(&Pidl::parse(name)?.item()?, to, &mut all, live)?;
    live.all_files.fetch_add(all.len() as u64, Relaxed);
    live.all_bytes.fetch_add(all.iter().map(|f| f.2).sum(), Relaxed);
    live.counted.store(true, Relaxed);
    let mut buf = vec![0u8; 1 << 20];
    for (item, path, size, time) in all {
        *live.name.lock().unwrap() = split(&path).map_or(String::new(), |x| x.1);
        let f = File::create_new(long(&path)).map_err(Error::from)?;
        let done = || -> Result<()> {
            let s: IStream = unsafe { item.BindToHandler(None::<&IBindCtx>, &BHID_Stream) }?;
            let _ = unsafe { s.Seek(0, STREAM_SEEK_SET, None) };
            let mut got = 0;
            pump(
                &mut |b| {
                    let mut n = 0;
                    unsafe { s.Read(b.as_mut_ptr() as _, b.len() as u32, Some(&mut n)) }.ok()?;
                    got += n as u64;
                    Ok(n as usize)
                },
                &f,
                &mut buf,
                live,
            )?;
            // A device that was unplugged can look like the end of the file.
            if got < size { Err(err(1117)) } else { Ok(()) }
        }();
        if let Err(e) = done {
            drop(f);
            let _ = std::fs::remove_file(long(&path)); // our own unfinished file
            return Err(e);
        }
        finish(&f, &path, None, time);
        live.files.fetch_add(1, Relaxed);
    }
    Ok(())
}
fn find(i: &IShellItem, to: &str, out: &mut Vec<(IShellItem, String, u64, i64)>, live: &Live) -> Result<()> {
    use windows::Win32::Storage::EnhancedStorage::{PKEY_DateModified, PKEY_FileName, PKEY_Size};
    use windows::Win32::System::SystemServices::{SFGAO_FOLDER, SFGAO_STREAM};
    if !live.go() {
        return Err(err(1223));
    }
    unsafe {
        let a = i.GetAttributes(SFGAO_FOLDER | SFGAO_STREAM).unwrap_or_default();
        let p: IShellItem2 = i.cast()?;
        // The shown name may lack its ending.
        let name = p
            .GetString(&PKEY_FileName)
            .map(shell::take)
            .ok()
            .filter(|n| !n.is_empty())
            .map_or_else(|| i.GetDisplayName(SIGDN_NORMALDISPLAY).map(shell::take), Ok)?;
        let mut path = join(to, &safe(&name));
        if std::fs::symlink_metadata(long(&path)).is_ok() || out.iter().any(|o| o.1.eq_ignore_ascii_case(&path)) {
            let s = safe(&name);
            let (stem, ext) = s.rfind('.').filter(|&p| p > 0).map_or((&s[..], ""), |p| s.split_at(p));
            path = (2..)
                .map(|n| join(to, &format!("{stem} ({n}){ext}")))
                .find(|t| {
                    std::fs::symlink_metadata(long(t)).is_err() && !out.iter().any(|o| o.1.eq_ignore_ascii_case(t))
                })
                .unwrap();
        }
        if a.contains(SFGAO_FOLDER) && !a.contains(SFGAO_STREAM) {
            std::fs::create_dir(long(&path)).map_err(Error::from)?;
            let en: IEnumShellItems = i.BindToHandler(None::<&IBindCtx>, &BHID_EnumItems)?;
            loop {
                let (mut got, mut n) = ([None], 0);
                if en.Next(&mut got, Some(&mut n)).is_err() || n == 0 {
                    return Ok(());
                }
                if let Some(k) = got[0].take() {
                    find(&k, &path, out, live)?;
                }
            }
        }
        let time =
            p.GetFileTime(&PKEY_DateModified).map_or(0, |t| (t.dwHighDateTime as i64) << 32 | t.dwLowDateTime as i64);
        out.push((i.clone(), path, p.GetUInt64(&PKEY_Size).unwrap_or(0), time));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dir(n: &str) -> String {
        let d = std::env::temp_dir().join(format!("swx_arch_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.to_str().unwrap().into()
    }
    fn sample(d: &str) -> String {
        let z = format!("{d}\\s.zip");
        let mut w = ZipWriter::new(File::create(&z).unwrap());
        let o = SimpleFileOptions::default()
            .last_modified_time(zip::DateTime::from_date_and_time(2020, 5, 6, 7, 8, 10).unwrap());
        for (n, t) in [
            ("a.txt", "alpha"),
            ("sub/b.txt", "beta"),
            ("sub/deep/c.txt", "gamma"),
            ("con.txt", "odd"),
            ("what?.txt", "odd too"),
            ("A.TXT", "other case"),
            ("../out.txt", "bad"),
            ("back\\slash.txt", "bs"),
        ] {
            w.start_file(n, o).unwrap();
            w.write_all(t.as_bytes()).unwrap();
        }
        w.add_directory("empty/", o).unwrap();
        w.set_comment("hello").unwrap();
        w.finish().unwrap();
        z
    }
    fn tree(d: &str) -> Vec<String> {
        let mut v = vec![];
        walk(d, "", &mut v).unwrap();
        let mut v: Vec<String> = v.into_iter().skip(1).map(|x| x.1[1..].to_string()).collect();
        v.sort();
        v
    }
    #[test]
    fn where_a_path_leads() {
        let d = dir("p");
        let z = sample(&d);
        assert_eq!(inside(&format!("{z}\\sub\\b.txt")), Some((z.clone(), "sub/b.txt".into())));
        assert_eq!(inside(&z), Some((z.clone(), String::new())));
        std::fs::create_dir(format!("{d}\\folder.zip")).unwrap();
        assert_eq!(inside(&format!("{d}\\folder.zip\\x")), None);
        assert!(looks(r"C:\a.ZIP\b") && !looks(r"C:\a.zipper\b") && !looks("::{x}.zip"));
        assert!(on_device(r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\\?\usb#vid_1&pid_2#x\SID-{1}\y"));
        assert!(!on_device("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"));
        std::fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn listing_and_taking_out() {
        let d = dir("x");
        let z = sample(&d);
        let names = |at: &str| {
            let (l, v) = list(&z, at).unwrap().unwrap();
            let mut n: Vec<String> =
                (0..l.len()).map(|i| format!("{}{}", l.name(i), if v[i].folder { "/" } else { "" })).collect();
            n.sort();
            n
        };
        assert_eq!(names(""), ["a.txt", "back/", "con.txt", "empty/", "sub/", "what?.txt"]);
        assert_eq!(names("SUB"), ["b.txt", "deep/"]);
        assert!(names("empty").is_empty());
        assert!(list(&z, "sub/b.txt").unwrap().is_none() && list(&z, "nowhere").is_err());
        std::fs::write(format!("{z}:Zone.Identifier"), "[ZoneTransfer]\r\nZoneId=3").unwrap();
        let t = format!("{d}\\t");
        std::fs::create_dir(&t).unwrap();
        extract(&z, &["sub".into(), "a.txt".into()], &t, 4, &Live::default()).unwrap();
        assert_eq!(
            tree(&t),
            ["a (2).txt", "a.txt", "sub", "sub/b.txt", "sub/deep", "sub/deep/c.txt"]
                .map(|s| if s == "a (2).txt" { "A (2).TXT".to_string() } else { s.to_string() })
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
        );
        assert!(crate::info::basic(&format!("{t}\\sub\\b.txt")).unwrap().blocked);
        let time = std::fs::metadata(format!("{t}\\a.txt")).unwrap().modified().unwrap();
        assert_eq!(
            local(meta(&format!("{t}\\a.txt")).unwrap().time),
            zip::DateTime::from_date_and_time(2020, 5, 6, 7, 8, 10).unwrap(),
            "{time:?}"
        );
        // Everything: nothing lands outside, and odd names become possible ones.
        let u = format!("{d}\\u");
        std::fs::create_dir(&u).unwrap();
        extract(&z, &[String::new()], &u, 2, &Live::default()).unwrap();
        assert!(!std::path::Path::new(&format!("{d}\\out.txt")).exists());
        assert!(
            tree(&u).contains(&"_con.txt".into())
                && tree(&u).contains(&"what_.txt".into())
                && tree(&u).contains(&"back/slash.txt".into())
        );
        let one = copy_of(&format!("{z}\\sub\\deep\\c.txt"), 1000).unwrap().unwrap();
        assert_eq!(std::fs::read(&one).unwrap(), b"gamma");
        assert!(meta(&one).unwrap().attrs & 1 == 1 && copy_of(&format!("{z}\\a.txt"), 2).is_err());
        std::fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn changing_keeps_the_rest() {
        let d = dir("e");
        let z = sample(&d);
        std::fs::create_dir(format!("{d}\\new")).unwrap();
        std::fs::write(format!("{d}\\new\\n.txt"), "n").unwrap();
        let live = Live::default();
        edit(
            &z,
            &Edit {
                drop: vec!["sub/deep".into(), "../out.txt".into()],
                rename: vec![("sub".into(), "Sub 2".into())],
                add: vec![(format!("{d}\\new"), "sub 2/new".into())],
                folder: Some("made".into()),
                ..Default::default()
            },
            &live,
        )
        .unwrap();
        let n = names(&z).unwrap();
        assert!(
            n.contains_key("sub 2/b.txt")
                && n.contains_key("sub 2/new/n.txt")
                && n["made"].0
                && n.contains_key("a.txt")
                && !n.contains_key("sub/b.txt")
                && !n.keys().any(|k| k.contains("deep"))
        );
        let mut a = read(&z).unwrap();
        assert_eq!(a.comment(), b"hello");
        let mut s = String::new();
        a.by_name("Sub 2/b.txt").unwrap().read_to_string(&mut s).unwrap();
        assert_eq!(s, "beta");
        drop(a);
        // A cancelled change leaves the file alone, and nothing behind.
        let was = std::fs::read(&z).unwrap();
        let stop = Live::default();
        stop.cancel.store(true, Relaxed);
        assert!(edit(&z, &Edit { drop: vec!["a.txt".into()], ..Default::default() }, &stop).is_err());
        assert_eq!(std::fs::read(&z).unwrap(), was);
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2);
        std::fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn streams_of_the_shell() {
        // No phone in tests; Windows' own view of a zip offers files the same way.
        shell::com_init();
        let d = dir("s");
        let z = sample(&d);
        let t = format!("{d}\\t");
        std::fs::create_dir(&t).unwrap();
        fetch(&format!("{z}\\sub"), &t, &Live::default()).unwrap();
        assert_eq!(tree(&t), ["sub", "sub/b.txt", "sub/deep", "sub/deep/c.txt"]);
        assert_eq!(std::fs::read(format!("{t}\\sub\\deep\\c.txt")).unwrap(), b"gamma");
        std::fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn what_windows_hands_over() {
        shell::com_init();
        let d = dir("n");
        let z = sample(&d);
        let v: Vec<String> = ["a.txt", "sub"].iter().map(|n| join(&z, n)).collect();
        let p: Vec<Pidl> = v.iter().map(|p| Pidl::parse(p).unwrap()).collect();
        let o: windows::Win32::System::Com::IDataObject =
            unsafe { shell::array_of(&p).unwrap().BindToHandler(None::<&IBindCtx>, &BHID_DataObject) }.unwrap();
        let got = shell::names_of(&o);
        assert!(got.len() == 2 && v.iter().all(|x| got.iter().any(|g| g.eq_ignore_ascii_case(x))), "{got:?}");
        assert!(shell::files_of(&o).is_empty() && mine(&got, false, true) && mine(&got, true, false));
        let phone = vec![r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\\?\usb#x\a.jpg".to_string()];
        assert!(mine(&phone, false, false) && !mine(&phone, false, true));
        let file = vec![r"C:\a.txt".to_string()];
        assert!(
            !mine(&file, false, false)
                && mine(&file, true, false)
                && !mine(&["::{x}".into()], true, false)
                && !mine(&[], true, false)
        );
        drop((o, p));
        std::fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn odd_packing_is_left_to_windows() {
        let d = dir("o");
        let z = sample(&d);
        assert!(can(&z, &["sub".into()]));
        // Say in the list of contents that sub/b.txt is packed with LZMA.
        let mut b = std::fs::read(&z).unwrap();
        let at = (0..b.len())
            .filter(|&i| b[i..].starts_with(b"PK\x01\x02"))
            .find(|&i| b[i + 46..].starts_with(b"sub/b.txt"))
            .unwrap();
        b[at + 10] = 14;
        std::fs::write(&z, b).unwrap();
        assert!(
            !can(&z, &["sub".into()]) && !can(&z, &[String::new()]) && can(&z, &["a.txt".into(), "sub/deep".into()])
        );
        assert!(copy_of(&format!("{z}\\sub\\b.txt"), 99).unwrap().is_none());
        std::fs::remove_dir_all(d).unwrap();
    }
}
