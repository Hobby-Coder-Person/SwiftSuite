//! Directory enumeration, natural sort, filtering and recursive search.
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::Win32::Foundation::*;
use windows::Win32::Globalization::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_core::{PCWSTR, Result, s, w};

pub const ATTR_HIDDEN: u32 = 2;
pub const ATTR_SYSTEM: u32 = 4;
pub const ATTR_DIR: u32 = 16;
pub const ATTR_REPARSE: u32 = 0x400;
/// Marks a folder entry whose `size` is a real total rather than NTFS noise.
pub const DIR_SIZED: u32 = 1;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// `\\?\` form, so paths beyond MAX_PATH work.
pub fn extended(path: &str) -> Vec<u16> {
    let p = path.replace('/', "\\");
    if p.starts_with(r"\\?\") || p.starts_with(r"\\.\") {
        wide(&p)
    } else if let Some(r) = p.strip_prefix(r"\\") {
        wide(&format!(r"\\?\UNC\{r}"))
    } else {
        wide(&format!(r"\\?\{p}"))
    }
}

/// End this process at once.
pub fn leave() -> ! {
    use std::io::Write;
    let _ = std::io::stdout().flush();
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        let _ = TerminateProcess(GetCurrentProcess(), 0);
    }
    std::process::exit(0)
}

/// Cloud placeholders are disguised as plain files unless a process opts in.
pub fn expose_placeholders() {
    unsafe {
        if let Ok(m) = GetModuleHandleW(w!("ntdll.dll"))
            && let Some(f) = GetProcAddress(m, s!("RtlSetProcessPlaceholderCompatibilityMode"))
        {
            let f: extern "system" fn(i8) -> i8 = std::mem::transmute(f);
            f(2); // PHCM_EXPOSE_PLACEHOLDERS
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Entry {
    pub(crate) name_off: u32,
    pub(crate) name_len: u16,
    /// Offset of the '.' in the name; equals name_len when there is none.
    pub(crate) ext_at: u16,
    pub attrs: u32,
    pub tag: u32,
    pub size: u64,
    pub modified: i64,
    pub created: i64,
    /// Space taken on disk.
    pub disk: u64,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.attrs & ATTR_DIR != 0
    }
}

/// One folder. Names share a single buffer: 100k files is two allocations.
#[derive(Clone, Default)]
pub struct Listing {
    names: Vec<u16>,
    pub entries: Vec<Entry>,
}

impl Listing {
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn name16(&self, i: usize) -> &[u16] {
        let e = &self.entries[i];
        &self.names[e.name_off as usize..][..e.name_len as usize]
    }
    /// Last path component; differs from `name` only in search results.
    pub fn leaf(&self, i: usize) -> String {
        let n = self.name16(i);
        let a = n.iter().rposition(|&c| c == b'\\' as u16).map_or(0, |i| i + 1);
        String::from_utf16_lossy(&n[a..])
    }
    pub fn append(&mut self, o: &Listing) {
        for i in 0..o.len() {
            self.push(o.name16(i), o.entries[i]);
        }
    }
    pub fn name(&self, i: usize) -> String {
        String::from_utf16_lossy(self.name16(i))
    }
    /// Extension including the dot; empty for folders.
    pub fn ext16(&self, i: usize) -> &[u16] {
        let e = &self.entries[i];
        if e.is_dir() { &[] } else { &self.name16(i)[e.ext_at as usize..] }
    }
    pub fn ext(&self, i: usize) -> String {
        String::from_utf16_lossy(self.ext16(i)).to_lowercase()
    }
    pub fn push(&mut self, name: &[u16], mut e: Entry) {
        e.name_off = self.names.len() as u32;
        e.name_len = name.len() as u16;
        // Search results hold relative paths, so look no further than the last folder.
        e.ext_at = name
            .iter()
            .rposition(|&c| c == b'.' as u16 || c == b'\\' as u16)
            .filter(|&i| name[i] == b'.' as u16)
            .unwrap_or(name.len()) as u16;
        if e.is_dir() && e.tag != DIR_SIZED {
            e.size = 0; // NTFS reports the size of its own index here
        }
        self.names.extend_from_slice(name);
        self.entries.push(e);
    }
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn open_dir(path: &str) -> Result<Handle> {
    let mut p = path.to_string();
    if p.ends_with(':') {
        p.push('\\');
    }
    let w = extended(&p);
    unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            FILE_LIST_DIRECTORY.0 | 0x0010_0000, // SYNCHRONIZE
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .map(Handle)
    }
}

/// Enumerate `path`. `progress` runs after every kernel batch; return false to stop.
///
/// Uses FileIdExtdDirectoryInfo because it carries the reparse tag, which the
/// cloud status needs, and falls back to FileFullDirectoryInfo on file systems
/// that lack it.
pub fn list_dir(path: &str, cancel: &AtomicBool, mut progress: impl FnMut(&Listing) -> bool) -> Result<Listing> {
    let h = open_dir(path)?;
    let mut buf = vec![0u64; 256 * 1024 / 8];
    let bytes = (buf.len() * 8) as u32;
    let mut out = Listing::default();
    let mut extd = true;
    let mut first = true;
    loop {
        if cancel.load(Relaxed) {
            return Err(ERROR_CANCELLED.to_hresult().into());
        }
        let class = match (extd, first) {
            (true, true) => FileIdExtdDirectoryRestartInfo,
            (true, false) => FileIdExtdDirectoryInfo,
            (false, true) => FileFullDirectoryRestartInfo,
            (false, false) => FileFullDirectoryInfo,
        };
        if let Err(e) = unsafe { GetFileInformationByHandleEx(h.0, class, buf.as_mut_ptr() as _, bytes) } {
            let is = |w: WIN32_ERROR| e.code() == w.to_hresult();
            if is(ERROR_NO_MORE_FILES) || (first && is(ERROR_FILE_NOT_FOUND)) {
                break;
            }
            if extd && first {
                extd = false;
                continue;
            }
            return Err(e);
        }
        first = false;
        let mut off = 0usize;
        loop {
            // SAFETY: the kernel returned a chain of 8-byte aligned records inside `buf`.
            unsafe {
                let p = (buf.as_ptr() as *const u8).add(off);
                let (next, name, e) = if extd {
                    let d = &*(p as *const FILE_ID_EXTD_DIR_INFO);
                    let n = std::slice::from_raw_parts(d.FileName.as_ptr(), d.FileNameLength as usize / 2);
                    (
                        d.NextEntryOffset,
                        n,
                        Entry {
                            attrs: d.FileAttributes,
                            tag: d.ReparsePointTag,
                            size: d.EndOfFile as u64,
                            disk: d.AllocationSize as u64,
                            modified: d.LastWriteTime,
                            created: d.CreationTime,
                            ..Default::default()
                        },
                    )
                } else {
                    let d = &*(p as *const FILE_FULL_DIR_INFO);
                    let n = std::slice::from_raw_parts(d.FileName.as_ptr(), d.FileNameLength as usize / 2);
                    let tag = if d.FileAttributes & ATTR_REPARSE != 0 { d.EaSize } else { 0 };
                    (
                        d.NextEntryOffset,
                        n,
                        Entry {
                            attrs: d.FileAttributes,
                            tag,
                            size: d.EndOfFile as u64,
                            disk: d.AllocationSize as u64,
                            modified: d.LastWriteTime,
                            created: d.CreationTime,
                            ..Default::default()
                        },
                    )
                };
                let dot = b'.' as u16;
                if name != [dot] && name != [dot, dot] {
                    out.push(name, e);
                }
                if next == 0 {
                    break;
                }
                off += next as usize;
            }
        }
        if !progress(&out) {
            return Err(ERROR_CANCELLED.to_hresult().into());
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortBy {
    Name,
    Modified,
    Type,
    Size,
    Created,
    Status,
    /// One of `columns::PROPS`.
    Prop(u8),
}

const KEY_FLAGS: u32 =
    LCMAP_SORTKEY | NORM_IGNORECASE.0 | NORM_IGNOREKANATYPE.0 | NORM_IGNOREWIDTH.0 | SORT_DIGITSASNUMBERS.0;

// Declared here because in sort-key mode the destination is bytes, which the
// `windows` crate's `&mut [u16]` signature cannot express.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LCMapStringEx(
        locale: *const u16,
        flags: u32,
        src: *const u16,
        n: i32,
        dst: *mut u8,
        cap: i32,
        ver: *const u8,
        res: *const u8,
        l: isize,
    ) -> i32;
}

/// Locale sort key in which digit runs order by value ("2" before "10").
pub fn sort_key(name: &[u16], out: &mut Vec<u8>) {
    let start = out.len();
    if name.is_empty() {
        return;
    }
    use std::ptr::null;
    unsafe {
        let cap = name.len() * 8 + 32;
        out.resize(start + cap, 0);
        let call = |buf: *mut u8, n: usize| {
            LCMapStringEx(null(), KEY_FLAGS, name.as_ptr(), name.len() as i32, buf, n as i32, null(), null(), 0)
        };
        let mut n = call(out.as_mut_ptr().add(start), cap);
        if n == 0 {
            let need = call(std::ptr::null_mut(), 0).max(0) as usize;
            out.resize(start + need, 0);
            n = call(out.as_mut_ptr().add(start), need);
        }
        out.truncate(start + n.max(0) as usize);
    }
}

fn threads_for(n: usize) -> usize {
    let cores = std::thread::available_parallelism().map_or(4, |c| c.get());
    (n / 2000).clamp(1, cores.min(12))
}

struct Key<'a> {
    group: u8,
    num: u64,
    prefix: u64,
    name: &'a [u8],
    idx: u32,
}

/// What an item is sorted by, where its entry says so itself.
pub fn sort_value(e: &Entry, by: SortBy, in_sync_root: bool) -> Option<u64> {
    Some(match by {
        SortBy::Modified => e.modified as u64,
        SortBy::Created => e.created as u64,
        SortBy::Size => e.size,
        SortBy::Status => crate::cloud::state(e.attrs, e.tag, in_sync_root) as u64,
        SortBy::Name | SortBy::Type | SortBy::Prop(_) => return None,
    })
}

/// Sort indices the way Explorer does: folders first, then the column, ties by
/// name. Descending flips the column and, as in Explorer, puts folders last.
pub fn sort(
    l: &Listing,
    idx: &mut [u32],
    by: SortBy,
    desc: bool,
    type_rank: &(dyn Fn(usize) -> u64 + Sync),
    in_sync_root: bool,
) {
    if idx.len() < 2 {
        return;
    }
    let per = idx.len().div_ceil(threads_for(idx.len()));
    // Stage 1: build name keys in parallel.
    let blocks: Vec<(Vec<u8>, Vec<(u32, u32, u32)>)> = std::thread::scope(|s| {
        let hs: Vec<_> = idx
            .chunks(per)
            .map(|c| {
                s.spawn(move || {
                    let mut bytes = Vec::with_capacity(c.len() * 48);
                    let mut spans = Vec::with_capacity(c.len());
                    for &i in c {
                        let a = bytes.len() as u32;
                        sort_key(l.name16(i as usize), &mut bytes);
                        spans.push((i, a, bytes.len() as u32));
                    }
                    (bytes, spans)
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let cmp = |a: &Key, b: &Key| {
        a.group
            .cmp(&b.group)
            .then(a.num.cmp(&b.num))
            .then(a.prefix.cmp(&b.prefix))
            .then_with(|| a.name.cmp(b.name))
            .then(a.idx.cmp(&b.idx))
    };
    // Stage 2: sort each block; the final stable sort then only merges runs.
    let mut keys: Vec<Key> = std::thread::scope(|s| {
        let hs: Vec<_> = blocks
            .iter()
            .map(|(bytes, spans)| {
                s.spawn(move || {
                    let mut v: Vec<Key> = spans
                        .iter()
                        .map(|&(i, a, b)| {
                            let e = &l.entries[i as usize];
                            let name = &bytes[a as usize..b as usize];
                            let mut p = [0u8; 8];
                            let n = name.len().min(8);
                            p[..n].copy_from_slice(&name[..n]);
                            let num = match by {
                                SortBy::Name => 0,
                                _ => sort_value(e, by, in_sync_root).unwrap_or_else(|| type_rank(i as usize)),
                            };
                            Key { group: !e.is_dir() as u8, num, prefix: u64::from_be_bytes(p), name, idx: i }
                        })
                        .collect();
                    v.sort_unstable_by(cmp);
                    v
                })
            })
            .collect();
        hs.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    if blocks.len() > 1 {
        keys.sort_by(cmp);
    }
    if desc {
        keys.reverse();
    }
    for (o, k) in idx.iter_mut().zip(&keys) {
        *o = k.idx;
    }
}

/// `*`/`?` wildcards, or a plain substring when neither is present. Both sides lower case.
pub fn matches(pattern: &[char], name: &[char]) -> bool {
    if !pattern.iter().any(|c| matches!(c, '*' | '?')) {
        return pattern.is_empty() || name.windows(pattern.len()).any(|w| w == pattern);
    }
    let (mut p, mut n, mut star, mut mark) = (0, 0, None, 0);
    while n < name.len() {
        if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            mark = n;
            p += 1;
        } else if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if let Some(s) = star {
            p = s + 1;
            mark += 1;
            n = mark;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// Parallel recursive name search. Names in the result are relative to `root`.
/// `sink` receives matches in batches. Links are not followed, so no cycles;
/// cloud folders are searched, since listing one does not download files.
pub fn search(root: &str, query: &str, hidden: bool, cancel: &AtomicBool, sink: &(dyn Fn(Listing) + Sync)) {
    use std::sync::{Condvar, Mutex};
    let q = crate::query::Query::new(query);
    // Without a root, every fixed drive; results are then full paths.
    let first = if root.is_empty() { fixed_drives() } else { vec![String::new()] };
    let under =
        |rel: &str| if root.is_empty() { rel.to_string() } else { format!("{}\\{rel}", root.trim_end_matches('\\')) };
    let state = Mutex::new((first, 0usize)); // relative dirs, busy workers
    let cv = Condvar::new();
    let n = std::thread::available_parallelism().map_or(4, |c| c.get()).min(12);
    std::thread::scope(|s| {
        for _ in 0..n {
            s.spawn(|| {
                loop {
                    let rel = {
                        let mut g = state.lock().unwrap();
                        loop {
                            if cancel.load(Relaxed) {
                                cv.notify_all();
                                return;
                            }
                            if let Some(d) = g.0.pop() {
                                g.1 += 1;
                                break d;
                            }
                            if g.1 == 0 {
                                cv.notify_all();
                                return;
                            }
                            g = cv.wait(g).unwrap();
                        }
                    };
                    let mut subs = Vec::new();
                    let mut hits = Listing::default();
                    if let Ok(l) = list_dir(&under(&rel), cancel, |_| true) {
                        for i in 0..l.len() {
                            let e = l.entries[i];
                            if !hidden && e.attrs & ATTR_HIDDEN != 0 {
                                continue;
                            }
                            let name = l.name(i);
                            let full = if rel.is_empty() { name.clone() } else { format!("{rel}\\{name}") };
                            let low: Vec<char> = name.to_lowercase().chars().collect();
                            if q.hit(&low, &e, &|| under(&full)) {
                                hits.push(&full.encode_utf16().collect::<Vec<_>>(), e);
                            }
                            let link = e.attrs & ATTR_REPARSE != 0 && !crate::cloud::is_cloud_tag(e.tag);
                            if e.is_dir() && !link {
                                subs.push(full);
                            }
                        }
                    }
                    if !hits.is_empty() {
                        sink(hits);
                    }
                    let mut g = state.lock().unwrap();
                    g.0.append(&mut subs);
                    g.1 -= 1;
                    cv.notify_all();
                }
            });
        }
    });
}

pub fn fixed_drives() -> Vec<String> {
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    let m = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| m >> i & 1 == 1)
        .map(|i| format!("{}:", (b'A' + i) as char))
        .filter(|d| unsafe { GetDriveTypeW(PCWSTR(wide(&format!("{d}\\")).as_ptr())) } == 3)
        .collect()
}

pub fn format_size(bytes: u64) -> String {
    // Explorer's Size column: whole KB, rounded up, digits grouped.
    let kb = bytes.div_ceil(1024).to_string();
    let mut s = String::new();
    for (i, c) in kb.chars().enumerate() {
        if i > 0 && (kb.len() - i).is_multiple_of(3) {
            s.push(',');
        }
        s.push(c);
    }
    s + " KB"
}

pub fn format_bytes(b: u64) -> String {
    const U: [&str; 6] = ["bytes", "KB", "MB", "GB", "TB", "PB"];
    let (mut v, mut u) = (b as f64, 0);
    while v >= 1000.0 && u < 5 {
        v /= 1024.0;
        u += 1;
    }
    match u {
        0 => format!("{b} bytes"),
        _ if v < 10.0 => format!("{v:.2} {}", U[u]),
        _ if v < 100.0 => format!("{v:.1} {}", U[u]),
        _ => format!("{v:.0} {}", U[u]),
    }
}

/// Date and time in the user's own regional format.
pub fn format_time(ft: i64) -> String {
    use windows::Win32::System::Time::*;
    if ft <= 0 {
        return String::new();
    }
    unsafe {
        let f = FILETIME { dwLowDateTime: ft as u32, dwHighDateTime: (ft >> 32) as u32 };
        let (mut u, mut l) = (SYSTEMTIME::default(), SYSTEMTIME::default());
        if FileTimeToSystemTime(&f, &mut u).is_err() || SystemTimeToTzSpecificLocalTime(None, &u, &mut l).is_err() {
            return String::new();
        }
        let (mut d, mut t) = ([0u16; 64], [0u16; 64]);
        let a = GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, Some(&l), PCWSTR::null(), Some(&mut d), PCWSTR::null());
        let b = GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&l), PCWSTR::null(), Some(&mut t));
        let g = |x: &[u16], n: i32| String::from_utf16_lossy(&x[..(n - 1).max(0) as usize]);
        format!("{} {}", g(&d, a), g(&t, b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Shell::StrCmpLogicalW;

    fn listing(names: &[&str]) -> Listing {
        let mut l = Listing::default();
        for n in names {
            l.push(&n.encode_utf16().collect::<Vec<_>>(), Entry::default());
        }
        l
    }

    #[test]
    fn natural_order_matches_shell() {
        let names = [
            "file10.txt",
            "file2.txt",
            "File1.txt",
            "a",
            "B",
            "img_100",
            "img_20",
            "é",
            "e",
            "z",
            "_x",
            "1",
            "02",
            "10",
            "report (2).doc",
            "report (10).doc",
            "x-1",
            "x1",
            "readme.md",
            "README",
            "a b",
            "ab",
            "a.b",
        ];
        let l = listing(&names);
        let mut idx: Vec<u32> = (0..names.len() as u32).collect();
        sort(&l, &mut idx, SortBy::Name, false, &|_| 0, false);
        for w in idx.windows(2) {
            let (a, b) = (wide(names[w[0] as usize]), wide(names[w[1] as usize]));
            let c = unsafe { StrCmpLogicalW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr())) };
            assert!(c <= 0, "{} should not precede {}", names[w[0] as usize], names[w[1] as usize]);
        }
    }

    #[test]
    fn wildcards() {
        let c = |s: &str| s.chars().collect::<Vec<_>>();
        assert!(matches(&c("*.rs"), &c("main.rs")));
        assert!(!matches(&c("*.rs"), &c("main.rst")));
        assert!(matches(&c("ain"), &c("main.rs")));
        assert!(matches(&c("m??n*"), &c("main.rs")));
        assert!(matches(&c(""), &c("x")));
        assert!(!matches(&c("longer than name"), &c("x")));
    }

    #[test]
    fn enumerates_everything_including_long_paths() {
        let mut dir = std::env::temp_dir().join(format!("swx_{}", std::process::id()));
        let root = dir.clone();
        for _ in 0..8 {
            dir = dir.join("d".repeat(40));
        }
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..3000 {
            std::fs::write(dir.join(format!("f{i}.txt")), b"x").unwrap();
        }
        let l = list_dir(dir.to_str().unwrap(), &AtomicBool::new(false), |_| true).unwrap();
        assert_eq!(l.len(), 3000);
        assert_eq!(l.ext(0), ".txt");
        let hits = std::sync::atomic::AtomicUsize::new(0);
        search(root.to_str().unwrap(), "f1*.txt", true, &AtomicBool::new(false), &|h| {
            hits.fetch_add(h.len(), Relaxed);
        });
        assert_eq!(hits.load(Relaxed), 1111);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn folders_first_and_sizes() {
        let mut l = listing(&["b", "a"]);
        l.push(&[b'z' as u16], Entry { attrs: ATTR_DIR, ..Default::default() });
        let mut idx = vec![0, 1, 2];
        sort(&l, &mut idx, SortBy::Name, false, &|_| 0, false);
        assert_eq!(idx, [2, 1, 0]);
        assert_eq!(format_size(1), "1 KB");
        assert_eq!(format_size(1234567 * 1024), "1,234,567 KB");
        assert_eq!(format_bytes(1536), "1.50 KB");
    }
}
