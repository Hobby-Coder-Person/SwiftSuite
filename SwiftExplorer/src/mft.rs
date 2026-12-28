//! Whole-volume index read straight from the NTFS Master File Table.
//!
//! Walking folders costs a kernel round trip per directory; the MFT is one
//! mostly contiguous table holding every name, parent, size and date, so it can
//! be read at disk speed. Written from the public NTFS on-disk layout. Reading a
//! raw volume needs administrator rights, so the app runs this in a small
//! elevated helper process (see `helper`) and stays unelevated itself.
use crate::engine::{ATTR_DIR, ATTR_HIDDEN, Entry, Listing};
use std::fs::File;
use std::io::{Read, Result, Write};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::FILE_FLAG_NO_BUFFERING;
use windows::Win32::System::IO::DeviceIoControl;

const FSCTL_GET_NTFS_VOLUME_DATA: u32 = 0x0009_0064;
const ROOT: u32 = 5;
const NONE: u32 = u32::MAX;

#[derive(Clone, Copy, Default, Debug, PartialEq)]
#[repr(C)]
pub struct Node {
    pub rec: u32,
    pub parent: u32,
    name_off: u32,
    name_len: u32,
    pub attrs: u32,
    pub tag: u32,
    pub size: u64,
    pub modified: i64,
    pub created: i64,
}

#[derive(Default)]
pub struct Index {
    pub nodes: Vec<Node>,
    /// How it was read: 1 raw, 2 raw unbuffered, 3 record by record.
    pub method: u64,
    names: Vec<u16>,
    /// Record number -> node index.
    by_rec: Vec<u32>,
    /// Record number -> total size beneath a folder.
    totals: Vec<u64>,
}

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

/// Undo the per-sector update sequence; None for torn or foreign records.
fn fixup(r: &mut [u8]) -> Option<()> {
    if r.get(..4)? != b"FILE" {
        return None;
    }
    let (at, n) = (u16_at(r, 4)? as usize, u16_at(r, 6)? as usize);
    let usn = u16_at(r, at)?;
    for i in 1..n {
        let end = i * 512 - 2;
        if u16_at(r, end)? != usn {
            return None;
        }
        let v = u16_at(r, at + i * 2)?;
        r[end..end + 2].copy_from_slice(&v.to_le_bytes());
    }
    Some(())
}

/// Decode a mapping-pairs list to (start cluster, cluster count); sparse runs are skipped.
fn runs(mut b: &[u8]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let mut lcn = 0i64;
    while let Some(&h) = b.first() {
        let (l, o) = ((h & 15) as usize, (h >> 4) as usize);
        if h == 0 || l == 0 || l > 8 || o > 8 || b.len() < 1 + l + o {
            break;
        }
        let mut n = [0u8; 8];
        n[..l].copy_from_slice(&b[1..1 + l]);
        if o > 0 {
            let mut d = [if b[l + o] & 0x80 != 0 { 0xff } else { 0u8 }; 8];
            d[..o].copy_from_slice(&b[1 + l..1 + l + o]);
            lcn += i64::from_le_bytes(d);
            out.push((lcn as u64, u64::from_le_bytes(n)));
        }
        b = &b[1 + l + o..];
    }
    out
}

/// What one record contributes. Extension records report under their base.
#[derive(Default)]
struct Part {
    nodes: Vec<Node>,
    names: Vec<u16>,
    /// (base record, size, attrs, tag, modified, created); zero fields unknown.
    facts: Vec<(u32, u64, u32, u32, i64, i64)>,
    /// Extra extents of the MFT itself: (first cluster index, runs).
    mft: Vec<(u64, Vec<(u64, u64)>)>,
}

fn parse(rec: u32, r: &mut [u8], p: &mut Part) -> Option<()> {
    fixup(r)?;
    decode(rec, r, p)
}

/// A record whose update sequence has already been undone.
fn decode(rec: u32, r: &[u8], p: &mut Part) -> Option<()> {
    let flags = u16_at(r, 22)?;
    if flags & 1 == 0 {
        return None;
    }
    let base = u64_at(r, 32)? & 0xffff_ffff_ffff;
    let owner = if base == 0 { rec } else { base as u32 };
    let dir = if flags & 2 != 0 { ATTR_DIR } else { 0 };
    let (mut size, mut attrs, mut tag, mut modified, mut created) = (0u64, dir, 0u32, 0i64, 0i64);
    let mut o = u16_at(r, 20)? as usize;
    while let (Some(ty), Some(len)) = (u32_at(r, o), u32_at(r, o + 4)) {
        if ty == 0xffff_ffff || len < 24 {
            break;
        }
        let Some(a) = r.get(o..o + len as usize) else { break };
        let nonres = a[8] != 0;
        let value = || -> Option<&[u8]> {
            let (n, at) = (u32_at(a, 16)? as usize, u16_at(a, 20)? as usize);
            a.get(at..at + n)
        };
        match ty {
            0x10 if !nonres => {
                if let Some(v) = value() {
                    created = u64_at(v, 0).unwrap_or(0) as i64;
                    modified = u64_at(v, 8).unwrap_or(0) as i64;
                    attrs |= u32_at(v, 32).unwrap_or(0);
                }
            }
            0x30 if !nonres => {
                if let Some(v) = value()
                && v.len() >= 66 && v[65] != 2 // skip 8.3 aliases
                && let Some(n) = v.get(66..66 + v[64] as usize * 2)
                {
                    let off = p.names.len() as u32;
                    p.names.extend(n.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])));
                    p.nodes.push(Node {
                        rec: owner,
                        parent: u64_at(v, 0)? as u32,
                        name_off: off,
                        name_len: v[64] as u32,
                        ..Default::default()
                    });
                }
            }
            0x80 if a[9] == 0 => {
                if !nonres {
                    size = u32_at(a, 16)? as u64;
                } else if u64_at(a, 16)? == 0 {
                    size = u64_at(a, 48)?;
                }
                if nonres && owner == 0 {
                    let at = u16_at(a, 32)? as usize;
                    p.mft.push((u64_at(a, 16)?, runs(a.get(at..)?)));
                }
            }
            0xc0 if !nonres => tag = value().and_then(|v| u32_at(v, 0)).unwrap_or(0),
            _ => {}
        }
        o += len as usize;
    }
    p.facts.push((owner, size, attrs, tag, modified, created));
    Some(())
}

/// Read and index a volume such as "C:". Needs administrator rights.
pub fn scan(volume: &str) -> Result<Index> {
    let dev = format!(r"\\.\{}", volume.trim_end_matches('\\'));
    let f = File::open(&dev).map_err(|e| std::io::Error::other(format!("opening {dev}: {e}")))?;
    let mut vd = [0u8; 128];
    let mut n = 0u32;
    unsafe {
        DeviceIoControl(
            HANDLE(f.as_raw_handle()),
            FSCTL_GET_NTFS_VOLUME_DATA,
            None,
            0,
            Some(vd.as_mut_ptr() as _),
            128,
            Some(&mut n),
            None,
        )
        .map_err(|e| std::io::Error::other(format!("{volume} is not an NTFS volume: {e}")))?;
    }
    let cluster = u32_at(&vd, 44).unwrap() as u64;
    let rsize = u32_at(&vd, 48).unwrap() as usize;
    let valid = u64_at(&vd, 56).unwrap();
    let start = u64_at(&vd, 64).unwrap() * cluster;
    let direct = !volume.starts_with(|c: char| c.is_ascii_lowercase());
    let mut why = String::new();
    if direct {
        for (method, flags) in [(1, 0), (2, FILE_FLAG_NO_BUFFERING.0)] {
            let open = || File::options().read(true).custom_flags(flags).open(&dev);
            match open().and_then(|f| scan_with(&|b, at| f.seek_read(b, at), &open, cluster, rsize, valid, start)) {
                Ok(mut ix) => {
                    ix.method = method;
                    return Ok(ix);
                }
                Err(e) => why += &format!("{e}; "),
            }
        }
    }
    let mut ix = scan_records(&|| File::open(&dev), rsize, valid / rsize as u64)
        .map_err(|e| std::io::Error::other(format!("{why}{e}")))?;
    ix.method = 3;
    Ok(ix)
}

/// Fetch every record through FSCTL_GET_NTFS_FILE_RECORD. Slower than reading
/// the table itself, but works where Windows refuses raw volume reads.
fn scan_records(open: &(dyn Fn() -> Result<File> + Sync), rsize: usize, count: u64) -> Result<Index> {
    const FSCTL_GET_NTFS_FILE_RECORD: u32 = 0x0009_0068;
    const CHUNK: u64 = 16384;
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(4, |c| c.get()).min(8);
    let got: Vec<Result<Part>> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(|| {
                    let f = open()?;
                    let mut p = Part::default();
                    let mut buf = vec![0u64; (rsize + 16).div_ceil(8)];
                    loop {
                        let lo = next.fetch_add(1, Relaxed) as u64 * CHUNK;
                        if lo >= count {
                            return Ok(p);
                        }
                        // The call returns the nearest record in use at or below the one
                        // asked for, so walking down skips free records.
                        let mut at = (lo + CHUNK).min(count);
                        while at > lo {
                            let want = at as i64 - 1;
                            let mut n = 0u32;
                            let r = unsafe {
                                DeviceIoControl(
                                    HANDLE(f.as_raw_handle()),
                                    FSCTL_GET_NTFS_FILE_RECORD,
                                    Some(&want as *const _ as _),
                                    8,
                                    Some(buf.as_mut_ptr() as _),
                                    (buf.len() * 8) as u32,
                                    Some(&mut n),
                                    None,
                                )
                            };
                            if let Err(e) = r {
                                if lo == 0 && at == 1 {
                                    return Err(std::io::Error::other(format!("asking Windows for file records: {e}")));
                                }
                                at -= 1;
                                continue;
                            }
                            let rec = buf[0] & 0xffff_ffff_ffff;
                            if rec < lo || rec >= at {
                                break;
                            }
                            let b = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, buf.len() * 8) };
                            let len = u32_at(b, 8).unwrap_or(0) as usize;
                            if let Some(r) = b.get(12..12 + len) {
                                decode(rec as u32, r, &mut p);
                            }
                            at = rec;
                        }
                    }
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    Ok(Index::build(got.into_iter().collect::<Result<_>>()?))
}

/// Unbuffered volume reads need the memory itself aligned to a sector.
struct Aligned(Vec<u8>, usize);
impl Aligned {
    fn new(n: usize) -> Aligned {
        let v = vec![0u8; n + 4096];
        let o = v.as_ptr().align_offset(4096);
        Aligned(v, o)
    }
    fn get(&mut self, n: usize) -> &mut [u8] {
        &mut self.0[self.1..][..n]
    }
}

type ReadAt<'a> = &'a dyn Fn(&mut [u8], u64) -> Result<usize>;

fn scan_with(
    first: ReadAt,
    open: &(dyn Fn() -> Result<File> + Sync),
    cluster: u64,
    rsize: usize,
    valid: u64,
    start: u64,
) -> Result<Index> {
    let what = |e: String| std::io::Error::other(e);
    if cluster == 0 || !(512..=65536).contains(&rsize) {
        return Err(what(format!("unexpected volume layout: cluster {cluster}, record {rsize}")));
    }
    let mut mem = Aligned::new(65536);
    let r0 = mem.get(rsize.max(4096));
    let n = first(r0, start).map_err(|e| what(format!("reading the file table at {start}: {e}")))?;
    let head = format!("{:02x?}", &r0[..64]);
    let mut p = Part::default();
    parse(0, &mut r0[..rsize], &mut p).ok_or_else(|| {
        what(format!("first file record not understood ({n} bytes at {start}, record {rsize}): {head}"))
    })?;
    let mut extents = std::mem::take(&mut p.mft); // (first vcn, runs)
    let mut parts: Vec<Part> = Vec::new();
    let mut done = 0;
    // A badly fragmented MFT describes its own tail in later records, so repeat
    // until no new extents turn up.
    while done < extents.len() {
        const CHUNK: u64 = 4 << 20;
        let mut jobs = Vec::new(); // (disk offset, bytes, first record)
        for (vcn, rs) in &extents[done..] {
            let mut at = vcn * cluster;
            for &(lcn, n) in rs {
                let bytes = (n * cluster).min(valid.saturating_sub(at));
                let mut k = 0;
                while k < bytes {
                    jobs.push((lcn * cluster + k, CHUNK.min(bytes - k), ((at + k) / rsize as u64) as u32));
                    k += CHUNK;
                }
                at += n * cluster;
            }
        }
        done = extents.len();
        let next = AtomicUsize::new(0);
        let threads = std::thread::available_parallelism().map_or(4, |c| c.get()).min(8);
        let got: Vec<Result<Part>> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..threads)
                .map(|_| {
                    s.spawn(|| {
                        let f = open()?;
                        let mut p = Part::default();
                        let mut buf = Aligned::new(CHUNK as usize);
                        while let Some(&(at, len, rec)) = jobs.get(next.fetch_add(1, Relaxed)) {
                            let b = buf.get(len.next_multiple_of(4096) as usize);
                            let n = f.seek_read(b, at).map_err(|e| {
                                std::io::Error::other(format!("reading {} bytes at {at}: {e}", b.len()))
                            })?;
                            for (i, r) in b[..n.min(len as usize)].chunks_exact_mut(rsize).enumerate() {
                                parse(rec + i as u32, r, &mut p);
                            }
                        }
                        Ok(p)
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for g in got {
            let mut g = g?;
            for (v, r) in g.mft.drain(..) {
                if v != 0 && !extents.iter().any(|e| e.0 == v) {
                    extents.push((v, r));
                }
            }
            parts.push(g);
        }
    }
    Ok(Index::build(parts))
}

impl Index {
    fn build(parts: Vec<Part>) -> Index {
        let mut ix = Index::default();
        let top = parts.iter().flat_map(|p| &p.facts).map(|f| f.0 as usize + 1).max().unwrap_or(0);
        ix.by_rec = vec![NONE; top];
        let mut facts = vec![(0u64, 0u32, 0u32, 0i64, 0i64); top];
        for p in &parts {
            for &(r, size, attrs, tag, m, c) in &p.facts {
                let f = &mut facts[r as usize];
                f.0 = f.0.max(size);
                f.1 |= attrs;
                f.2 |= tag;
                f.3 = f.3.max(m);
                f.4 = f.4.max(c);
            }
        }
        for p in parts {
            let off = ix.names.len() as u32;
            ix.names.extend_from_slice(&p.names);
            for mut n in p.nodes {
                // Records under 16 other than the root are NTFS internals.
                if n.rec < 16 || n.rec as usize >= top {
                    continue;
                }
                let f = facts[n.rec as usize];
                n.name_off += off;
                (n.size, n.attrs, n.tag, n.modified, n.created) = f;
                let slot = &mut ix.by_rec[n.rec as usize];
                if *slot == NONE {
                    *slot = ix.nodes.len() as u32;
                }
                ix.nodes.push(n);
            }
        }
        ix.total();
        ix
    }

    fn total(&mut self) {
        self.totals = vec![0; self.by_rec.len()];
        for i in 0..self.nodes.len() {
            let n = self.nodes[i];
            // A hard-linked file counts under each of its names, as in Explorer.
            if n.attrs & ATTR_DIR != 0 || n.size == 0 {
                continue;
            }
            let mut p = n.parent;
            for _ in 0..256 {
                let Some(t) = self.totals.get_mut(p as usize) else { break };
                *t += n.size;
                if p == ROOT {
                    break;
                }
                let k = self.by_rec[p as usize];
                if k == NONE {
                    break;
                }
                p = self.nodes[k as usize].parent;
            }
        }
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
    pub fn name(&self, i: usize) -> &[u16] {
        let n = &self.nodes[i];
        &self.names[n.name_off as usize..][..n.name_len as usize]
    }

    /// Path relative to the volume root; None for orphans.
    pub fn path(&self, i: usize) -> Option<Vec<u16>> {
        let mut chain = vec![i];
        let mut p = self.nodes[i].parent;
        while p != ROOT {
            let k = *self.by_rec.get(p as usize)?;
            if k == NONE || chain.len() > 255 {
                return None;
            }
            chain.push(k as usize);
            p = self.nodes[k as usize].parent;
        }
        let mut s = Vec::new();
        for &k in chain.iter().rev() {
            if !s.is_empty() {
                s.push(b'\\' as u16);
            }
            s.extend_from_slice(self.name(k));
        }
        Some(s)
    }

    /// Total size of a folder given its path relative to the root.
    pub fn folder_size(&self, rel: &str) -> Option<u64> {
        let want = rel.trim_matches('\\').to_lowercase();
        if want.is_empty() {
            return self.totals.get(ROOT as usize).copied();
        }
        self.child_sizes(want.rsplit_once('\\').map_or("", |x| x.0)).remove(want.rsplit('\\').next()?)
    }

    fn find_dir(&self, rel: &str) -> Option<u32> {
        let mut cur = ROOT;
        for part in rel.split('\\').filter(|p| !p.is_empty()) {
            let w: Vec<u16> = part.to_lowercase().encode_utf16().collect();
            cur = self
                .nodes
                .iter()
                .enumerate()
                .find(|(i, n)| {
                    n.parent == cur
                        && n.attrs & ATTR_DIR != 0
                        && n.name_len as usize == w.len()
                        && String::from_utf16_lossy(self.name(*i)).to_lowercase().encode_utf16().eq(w.iter().copied())
                })?
                .1
                .rec;
        }
        Some(cur)
    }

    /// Lower-case name -> total size for each folder directly inside `rel`.
    pub fn child_sizes(&self, rel: &str) -> std::collections::HashMap<String, u64> {
        let Some(d) = self.find_dir(rel) else { return Default::default() };
        self.nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.parent == d && n.attrs & ATTR_DIR != 0)
            .map(|(i, n)| (String::from_utf16_lossy(self.name(i)).to_lowercase(), self.totals[n.rec as usize]))
            .collect()
    }

    /// Name search over the volume, limited to `under` (relative, may be empty).
    pub fn search(&self, query: &str, under: &str, hidden: bool, cancel: &AtomicBool, sink: &(dyn Fn(Listing) + Sync)) {
        let q = crate::query::Query::new(query);
        let mut prefix: Vec<char> = under.trim_matches('\\').to_lowercase().chars().collect();
        if !prefix.is_empty() {
            prefix.push('\\');
        }
        let next = AtomicUsize::new(0);
        const STEP: usize = 16384;
        let threads = std::thread::available_parallelism().map_or(4, |c| c.get()).min(12);
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    let mut low = Vec::new();
                    loop {
                        let a = next.fetch_add(STEP, Relaxed);
                        if a >= self.nodes.len() || cancel.load(Relaxed) {
                            return;
                        }
                        let mut hits = Listing::default();
                        for i in a..(a + STEP).min(self.nodes.len()) {
                            let n = &self.nodes[i];
                            if !hidden && n.attrs & ATTR_HIDDEN != 0 {
                                continue;
                            }
                            low.clear();
                            low.extend(
                                char::decode_utf16(self.name(i).iter().copied())
                                    .map(|c| c.unwrap_or('\u{fffd}'))
                                    .flat_map(char::to_lowercase),
                            );
                            let e = Entry {
                                attrs: n.attrs,
                                tag: n.tag,
                                size: n.size,
                                modified: n.modified,
                                created: n.created,
                                ..Default::default()
                            };
                            if !q.hit(&low, &e, &String::new) {
                                continue;
                            }
                            let Some(p) = self.path(i) else { continue };
                            let k = prefix.len();
                            if k > 0 {
                                let head: Vec<char> =
                                    String::from_utf16_lossy(&p).to_lowercase().chars().take(k).collect();
                                if head != prefix {
                                    continue;
                                }
                            }
                            let skip = if k > 0 { under.trim_matches('\\').encode_utf16().count() + 1 } else { 0 };
                            hits.push(&p[skip..], e);
                        }
                        if !hits.is_empty() {
                            sink(hits);
                        }
                    }
                });
            }
        });
    }

    pub fn write(&self, w: &mut impl Write) -> Result<()> {
        w.write_all(&self.method.to_le_bytes())?;
        w.write_all(&(self.nodes.len() as u64).to_le_bytes())?;
        w.write_all(&(self.names.len() as u64).to_le_bytes())?;
        w.write_all(&(self.by_rec.len() as u64).to_le_bytes())?;
        // SAFETY: plain integers without padding, viewed as bytes.
        unsafe {
            w.write_all(std::slice::from_raw_parts(self.nodes.as_ptr() as *const u8, size_of_val(&self.nodes[..])))?;
            w.write_all(std::slice::from_raw_parts(self.names.as_ptr() as *const u8, self.names.len() * 2))
        }
    }

    pub fn read(r: &mut impl Read) -> Result<Index> {
        let mut m = [0u8; 8];
        r.read_exact(&mut m)?;
        let mut h = [0u8; 24];
        r.read_exact(&mut h)?;
        let n: Vec<usize> = h.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap()) as usize).collect();
        if n.iter().any(|&x| x > u32::MAX as usize) {
            return Err(std::io::Error::other("bad index header"));
        }
        let mut ix = Index {
            method: u64::from_le_bytes(m),
            nodes: vec![Node::default(); n[0]],
            names: vec![0; n[1]],
            by_rec: vec![NONE; n[2]],
            totals: Vec::new(),
        };
        // SAFETY: every bit pattern is a valid Node and u16.
        unsafe {
            r.read_exact(std::slice::from_raw_parts_mut(ix.nodes.as_mut_ptr() as *mut u8, n[0] * size_of::<Node>()))?;
            r.read_exact(std::slice::from_raw_parts_mut(ix.names.as_mut_ptr() as *mut u8, n[1] * 2))?;
        }
        for (i, node) in ix.nodes.iter().enumerate() {
            if node.rec as usize >= n[2] || node.name_off as usize + node.name_len as usize > n[1] {
                return Err(std::io::Error::other("corrupt index"));
            }
            let s = &mut ix.by_rec[node.rec as usize];
            if *s == NONE {
                *s = i as u32;
            }
        }
        ix.total();
        Ok(ix)
    }
}

/// The elevated helper and its client end. The helper only ever answers "send me
/// a fresh index of volume X" on one private pipe, and exits when it closes.
pub mod helper {
    use super::*;
    use crate::engine::wide;
    use std::os::windows::io::FromRawHandle;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
    use windows::Win32::System::Pipes::*;
    use windows::Win32::System::Threading::{GetCurrentProcessId, GetProcessId, INFINITE, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows_core::{PCWSTR, w};

    static PIPE: Mutex<Option<File>> = Mutex::new(None);
    /// The user said no to the prompt; do not ask again until they turn an
    /// index feature on again.
    static REFUSED: AtomicBool = AtomicBool::new(false);
    pub fn allow_prompt() {
        REFUSED.store(false, Relaxed);
    }

    /// Fresh index of a drive letter. The first call shows one UAC prompt.
    pub fn index(drive: char) -> Result<Index> {
        let mut g = PIPE.lock().unwrap();
        if g.is_none() {
            if REFUSED.load(Relaxed) {
                return Err(std::io::Error::other("administrator permission was not given"));
            }
            *g = Some(start()?);
        }
        let f = g.as_mut().unwrap();
        let r = (|| {
            f.write_all(&[drive as u8])?;
            let mut ok = [0u8];
            f.read_exact(&mut ok)?;
            if ok[0] == 0 {
                let mut n = [0u8; 2];
                f.read_exact(&mut n)?;
                let mut e = vec![0u8; u16::from_le_bytes(n) as usize];
                f.read_exact(&mut e)?;
                return Ok(Err(String::from_utf8_lossy(&e).into_owned()));
            }
            Index::read(&mut std::io::BufReader::with_capacity(1 << 20, f)).map(Ok)
        })();
        match r {
            Ok(r) => r.map_err(|e| std::io::Error::other(format!("this drive cannot be indexed ({e})"))),
            Err(e) => {
                *g = None;
                Err(e)
            }
        }
    }

    pub fn running() -> bool {
        PIPE.try_lock().map_or(true, |p| p.is_some())
    }

    fn start() -> Result<File> {
        unsafe {
            let pid = GetCurrentProcessId();
            let mut seed = 0u64;
            for b in std::collections::hash_map::RandomState::new().hash_one_u64() {
                seed = seed << 8 | b as u64;
            }
            let name = format!(r"\\.\pipe\swiftexplorer-{pid}-{seed:016x}");
            let h = CreateNamedPipeW(
                PCWSTR(wide(&name).as_ptr()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                1 << 20,
                1 << 16,
                0,
                None,
            );
            if h.is_invalid() {
                return Err(std::io::Error::last_os_error());
            }
            let f = File::from_raw_handle(h.0);
            let exe = std::env::current_exe()?;
            let args = wide(&format!("--index-helper {name}"));
            let file = wide(exe.to_str().unwrap_or_default());
            let mut i = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_NOCLOSEPROCESS,
                lpVerb: w!("runas"),
                lpFile: PCWSTR(file.as_ptr()),
                lpParameters: PCWSTR(args.as_ptr()),
                nShow: SW_HIDE.0,
                ..Default::default()
            };
            if ShellExecuteExW(&mut i).is_err() || i.hProcess.is_invalid() {
                REFUSED.store(true, Relaxed);
                return Err(std::io::Error::other("administrator permission was not given"));
            }
            let helper = GetProcessId(i.hProcess);
            // If the helper dies before connecting, connect in its place so the
            // wait below ends instead of hanging for ever.
            let proc = i.hProcess.0 as usize;
            std::thread::spawn(move || {
                let h = HANDLE(proc as _);
                WaitForSingleObject(h, INFINITE);
                let _ = CloseHandle(h);
                let _ = File::options().read(true).write(true).open(&name);
            });
            let _ = ConnectNamedPipe(HANDLE(f.as_raw_handle()), None); // "already connected" is fine
            let mut client = 0;
            if GetNamedPipeClientProcessId(HANDLE(f.as_raw_handle()), &mut client).is_err() || client != helper {
                return Err(std::io::Error::other("the index helper did not start"));
            }
            Ok(f)
        }
    }

    /// Entry point of the elevated process.
    pub fn serve(pipe: &str) {
        if !pipe.starts_with(r"\\.\pipe\swiftexplorer-") {
            return;
        }
        // Whoever listens may learn who we are, but not act with our rights.
        const IDENTIFY: u32 = 1 << 16;
        let Ok(mut f) =
            std::os::windows::fs::OpenOptionsExt::security_qos_flags(File::options().read(true).write(true), IDENTIFY)
                .open(pipe)
        else {
            return;
        };
        let mut c = [0u8];
        while f.read_exact(&mut c).is_ok() && c[0].is_ascii_alphabetic() {
            let r = match scan(&format!("{}:", c[0] as char)) {
                Ok(ix) => f.write_all(&[1]).and_then(|_| {
                    let mut w = std::io::BufWriter::with_capacity(1 << 20, &mut f);
                    ix.write(&mut w).and_then(|_| w.flush())
                }),
                Err(e) => {
                    let e = e.to_string();
                    let e = &e.as_bytes()[..e.len().min(2000)];
                    f.write_all(&[&[0u8][..], &(e.len() as u16).to_le_bytes(), e].concat())
                }
            };
            if r.is_err() {
                return;
            }
        }
    }

    trait HashOne {
        fn hash_one_u64(&self) -> [u8; 8];
    }
    impl HashOne for std::collections::hash_map::RandomState {
        fn hash_one_u64(&self) -> [u8; 8] {
            use std::hash::BuildHasher;
            self.hash_one(std::time::Instant::now()).to_le_bytes()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attr(ty: u32, v: &[u8]) -> Vec<u8> {
        let len = (24 + v.len()).next_multiple_of(8);
        let mut a = vec![0u8; len];
        a[..4].copy_from_slice(&ty.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[16..20].copy_from_slice(&(v.len() as u32).to_le_bytes());
        a[20..22].copy_from_slice(&24u16.to_le_bytes());
        a[24..24 + v.len()].copy_from_slice(v);
        a
    }
    fn name(parent: u64, ns: u8, s: &str) -> Vec<u8> {
        let mut v = vec![0u8; 66];
        v[..8].copy_from_slice(&(parent | 1 << 48).to_le_bytes());
        v[64] = s.encode_utf16().count() as u8;
        v[65] = ns;
        v.extend(s.encode_utf16().flat_map(|c| c.to_le_bytes()));
        attr(0x30, &v)
    }
    fn nonres(size: u64, run: &[u8]) -> Vec<u8> {
        let mut a = vec![0u8; 80];
        a[..4].copy_from_slice(&0x80u32.to_le_bytes());
        a[4..8].copy_from_slice(&80u32.to_le_bytes());
        a[8] = 1;
        a[32..34].copy_from_slice(&64u16.to_le_bytes());
        a[48..56].copy_from_slice(&size.to_le_bytes());
        a[64..64 + run.len()].copy_from_slice(run);
        a
    }
    fn record(flags: u16, base: u64, attrs: &[Vec<u8>]) -> Vec<u8> {
        let mut r = vec![0u8; 1024];
        r[..4].copy_from_slice(b"FILE");
        r[4..6].copy_from_slice(&48u16.to_le_bytes());
        r[6..8].copy_from_slice(&3u16.to_le_bytes());
        r[20..22].copy_from_slice(&56u16.to_le_bytes());
        r[22..24].copy_from_slice(&flags.to_le_bytes());
        r[32..40].copy_from_slice(&base.to_le_bytes());
        let mut o = 56;
        for a in attrs {
            r[o..o + a.len()].copy_from_slice(a);
            o += a.len();
        }
        r[o..o + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        // Apply update sequence 7.
        r[48..50].copy_from_slice(&7u16.to_le_bytes());
        for i in 1..3 {
            let e = i * 512 - 2;
            let v = [r[e], r[e + 1]];
            r[48 + i * 2..50 + i * 2].copy_from_slice(&v);
            r[e..e + 2].copy_from_slice(&7u16.to_le_bytes());
        }
        r
    }

    /// A tiny volume image: MFT at cluster 1, 4 KB clusters.
    fn sample() -> Index {
        let mut recs = vec![vec![0u8; 1024]; 32];
        recs[0] = record(1, 0, &[nonres(32 * 1024, &[0x11, 8, 1])]);
        recs[20] = record(3, 0, &[name(5, 1, "Photos")]);
        recs[21] = record(1, 0, &[name(20, 2, "HOLIDA~1.JPG"), name(20, 1, "Holiday 2024.jpg"), nonres(5000, &[])]);
        recs[22] = record(1, 0, &[name(5, 0, "notes.txt"), attr(0x80, b"hello")]);
        recs[27] = record(1, 0, &[name(5, 1, "one.lib"), name(20, 1, "two.lib"), nonres(100, &[])]); // hard link
        recs[23] = record(0, 0, &[name(5, 0, "deleted.txt")]);
        recs[24] = record(1, 0, &[name(20, 1, "big.bin")]);
        recs[25] = record(1, 24, &[nonres(1 << 40, &[])]); // extension record of 24
        recs[26] = record(1, 0, &[name(5, 0, "torn")]);
        recs[26][510] ^= 1;
        let mut img = vec![0u8; 4096];
        img.extend(recs.concat());
        let path =
            std::env::temp_dir().join(format!("swx_mft_{}_{:?}", std::process::id(), std::thread::current().id()));
        std::fs::write(&path, &img).unwrap();
        let f = File::open(&path).unwrap();
        let ix = scan_with(&|b, at| f.seek_read(b, at), &|| File::open(&path), 4096, 1024, 32 * 1024, 4096).unwrap();
        drop(f);
        std::fs::remove_file(path).unwrap();
        ix
    }
    fn paths(ix: &Index, q: &str, under: &str) -> Vec<String> {
        let out = Mutex::new(Vec::new());
        ix.search(q, under, true, &AtomicBool::new(false), &|l| {
            out.lock().unwrap().extend((0..l.len()).map(|i| l.name(i)))
        });
        let mut v = out.into_inner().unwrap();
        v.sort();
        v
    }

    #[test]
    fn reads_volume_image() {
        let ix = sample();
        assert_eq!(
            paths(&ix, "", ""),
            ["Photos", "Photos\\Holiday 2024.jpg", "Photos\\big.bin", "Photos\\two.lib", "notes.txt", "one.lib"]
        );
        assert_eq!(paths(&ix, "*.jpg", "photos"), ["Holiday 2024.jpg"]);
        assert_eq!(ix.folder_size("Photos"), Some((1 << 40) + 5100));
        assert_eq!(ix.folder_size(""), Some((1 << 40) + 5205));
    }

    #[test]
    fn index_survives_the_pipe_format() {
        let a = sample();
        let mut b = Vec::new();
        a.write(&mut b).unwrap();
        let c = Index::read(&mut &b[..]).unwrap();
        assert_eq!(a.nodes, c.nodes);
        assert_eq!(c.folder_size("photos"), a.folder_size("photos"));
        assert!(Index::read(&mut &b[..b.len() - 3]).is_err());
    }

    #[test]
    fn decodes_runs() {
        assert_eq!(runs(&[0x21, 0x18, 0x34, 0x56, 0x11, 4, 0xF0, 0x01, 9, 0]), [(0x5634, 0x18), (0x5624, 4)]);
        assert_eq!(runs(&[0x88]), []);
    }
}
