//! What is typed in the search box. Words must all match; the filters are the
//! ones Explorer has: kind:, ext:, size:, date:, datecreated:, content:, NOT
//! and OR, with the same names for sizes and dates.
use crate::engine::{Entry, matches};
use crate::model::{local_offset, now_filetime};

const DAY: i64 = 864_000_000_000;

#[derive(Debug, PartialEq)]
enum Test {
    Name(Vec<char>),
    Ext(Vec<String>),
    Folder,
    Size(u64, u64),
    Modified(i64, i64),
    Created(i64, i64),
    Content(String),
}
#[derive(Debug)]
pub struct Query {
    /// Any of these lists, of which all must hold; the flag turns one round.
    any: Vec<Vec<(bool, Test)>>,
}

const KINDS: &[(&[&str], &str)] = &[
    (
        &["picture", "pictures", "pic", "image", "images", "photo", "photos"],
        "jpg jpeg jpe jfif png gif bmp dib tif tiff webp heic heif avif ico svg psd raw cr2 cr3 nef arw dng orf rw2 raf jxl jxr wdp",
    ),
    (&["video", "videos", "movie", "movies"], "mp4 m4v mkv avi mov wmv webm mpg mpeg m2ts mts ts 3gp flv ogv vob"),
    (&["music", "audio", "song", "songs"], "mp3 flac wav wma m4a aac ogg opus aiff aif alac mid midi ape"),
    (
        &["document", "documents", "docs", "doc"],
        "doc docx docm odt rtf txt md pdf xls xlsx xlsm ods csv ppt pptx pptm odp epub xps one tex log",
    ),
    (&["program", "programs"], "exe msi com bat cmd ps1 msix appx scr"),
    (&["archive", "archives"], "zip 7z rar tar gz tgz bz2 xz zst cab iso"),
    (&["link", "links", "shortcut"], "lnk url"),
];

impl Query {
    pub fn new(text: &str) -> Query {
        let mut any = vec![vec![]];
        let mut not = false;
        for w in words(text) {
            match w.as_str() {
                "OR" => any.push(vec![]),
                "NOT" => not = true,
                "AND" => {}
                _ => {
                    let bare = w.strip_prefix('-').filter(|r| !r.is_empty() && !r.starts_with('-'));
                    any.last_mut().unwrap().push((not || bare.is_some(), test(bare.unwrap_or(&w))));
                    not = false;
                }
            }
        }
        any.retain(|a| !a.is_empty());
        Query { any }
    }
    /// Whether files have to be opened, which an index can't help with.
    pub fn reads_files(&self) -> bool {
        self.any.iter().flatten().any(|t| matches!(t.1, Test::Content(_)))
    }
    /// The words that an index can look for inside files. None where that makes
    /// no sense: with OR, NOT, wildcards, or nothing but filters.
    pub fn words(&self) -> Option<Vec<String>> {
        let [all] = &self.any[..] else { return None };
        let v: Vec<String> = all
            .iter()
            .filter_map(|(not, t)| match t {
                Test::Name(n) => Some(
                    (!not
                        && n.len() > 1
                        && !n.iter().any(|c| matches!(c, '*' | '?'))
                        && n.iter().any(|c| c.is_alphanumeric()))
                    .then(|| n.iter().collect()),
                ),
                _ => None,
            })
            .collect::<Option<_>>()?;
        (!v.is_empty() && !self.reads_files()).then_some(v)
    }
    /// All filters hold, but not every word is in the name.
    pub fn only_inside(&self, low: &[char], e: &Entry) -> bool {
        let none = || String::new();
        let ok = |t: &(bool, Test)| t.0 != holds(&t.1, low, e, &none);
        self.any.first().is_some_and(|all| {
            let (names, rest): (Vec<_>, Vec<_>) = all.iter().partition(|t| matches!(t.1, Test::Name(_)));
            rest.into_iter().all(ok) && !names.into_iter().all(ok)
        })
    }
    /// `low` is the name in lower case. `path` is asked only for content.
    pub fn hit(&self, low: &[char], e: &Entry, path: &dyn Fn() -> String) -> bool {
        self.any.is_empty()
            || self.any.iter().any(|all| {
                // Look inside files last.
                let quick = |t: &(bool, Test)| !matches!(t.1, Test::Content(_));
                all.iter()
                    .filter(|t| quick(t))
                    .chain(all.iter().filter(|t| !quick(t)))
                    .all(|(not, t)| *not != holds(t, low, e, path))
            })
    }
}

fn holds(t: &Test, low: &[char], e: &Entry, path: &dyn Fn() -> String) -> bool {
    match t {
        Test::Name(p) => matches(p, low),
        Test::Ext(v) => {
            !e.is_dir()
                && low.iter().rposition(|c| *c == '.').is_some_and(|i| {
                    let x = &low[i + 1..];
                    v.iter().any(|v| v.chars().eq(x.iter().copied()))
                })
        }
        Test::Folder => e.is_dir(),
        Test::Size(a, b) => !e.is_dir() && (*a..=*b).contains(&e.size),
        Test::Modified(a, b) => (*a..*b).contains(&e.modified),
        Test::Created(a, b) => (*a..*b).contains(&e.created),
        // Opening an online-only file would download it.
        Test::Content(s) => !e.is_dir() && e.attrs & crate::cloud::ATTR_RECALL_ON_DATA == 0 && inside(&path(), s),
    }
}

/// Text in either common encoding, whatever its case.
fn inside(path: &str, what: &str) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let forms = [what.as_bytes().to_vec(), what.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>()];
    let keep = forms[1].len();
    let mut buf = vec![0u8; keep + (1 << 18)];
    let (mut have, mut left) = (0, 256u64 << 20);
    loop {
        let n = f.read(&mut buf[have..]).unwrap_or(0);
        if n == 0 || left < n as u64 {
            return false;
        }
        left -= n as u64;
        buf[have..have + n].make_ascii_lowercase();
        let all = &buf[..have + n];
        if forms.iter().any(|w| find(all, w)) {
            return true;
        }
        let tail = all.len().min(keep);
        let from = all.len() - tail;
        buf.copy_within(from..from + tail, 0);
        have = tail;
    }
}
fn find(hay: &[u8], w: &[u8]) -> bool {
    let Some(&first) = w.first() else { return true };
    let mut at = 0;
    while let Some(p) = hay[at..].iter().position(|&b| b == first) {
        if hay[at + p..].starts_with(w) {
            return true;
        }
        at += p + 1;
    }
    false
}

/// The same search with another value for a filter, or without that filter if
/// it had this value already.
pub fn with(text: &str, key: &str, value: &str) -> String {
    let (mut parts, mut quoted) = (vec![String::new()], false);
    for c in text.chars() {
        quoted ^= c == '"';
        if c.is_whitespace() && !quoted {
            parts.push(String::new());
        } else {
            parts.last_mut().unwrap().push(c);
        }
    }
    let new = if value.contains(' ') { format!("{key}:\"{value}\"") } else { format!("{key}:{value}") };
    let had = parts.iter().any(|p| p.eq_ignore_ascii_case(&new));
    parts.retain(|p| !p.is_empty() && !p.to_lowercase().starts_with(&format!("{key}:")));
    if !had {
        parts.push(new);
    }
    parts.join(" ")
}
/// Whether a filter has this value.
pub fn has(text: &str, key: &str, value: &str) -> bool {
    with(text, key, value).len() < text.trim().len()
}
/// Look for the words inside files instead of in their names, or the reverse.
pub fn inside_out(text: &str) -> String {
    let v = words(text);
    match v.iter().position(|w| w.starts_with("content:")) {
        Some(_) => v.iter().map(|w| w.strip_prefix("content:").unwrap_or(w).to_string()).collect::<Vec<_>>().join(" "),
        None => {
            let (keep, plain): (Vec<String>, Vec<String>) = v.into_iter().partition(|w| w.contains(':'));
            let c = if plain.is_empty() { vec![] } else { vec![format!("content:\"{}\"", plain.join(" "))] };
            c.into_iter().chain(keep).collect::<Vec<_>>().join(" ")
        }
    }
}

/// Split at spaces outside quotes. The quotes themselves go.
fn words(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted, mut had) = (vec![], String::new(), false, false);
    for c in s.chars() {
        match c {
            '"' => (quoted, had) = (!quoted, true),
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() || had {
                    out.push(std::mem::take(&mut cur));
                }
                had = false;
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out.retain(|w| !w.is_empty());
    out
}

fn test(w: &str) -> Test {
    let low = w.to_lowercase();
    let plain = || Test::Name(low.chars().collect());
    let Some((k, v)) = low.split_once(':').filter(|x| !x.1.is_empty()) else { return plain() };
    let list = |s: &str| {
        s.split([';', ',', ' '])
            .filter(|x| !x.is_empty())
            .map(|x| x.trim_start_matches(['*', '.']).to_string())
            .collect::<Vec<_>>()
    };
    match k {
        "name" | "filename" => Test::Name(v.chars().collect()),
        "ext" | "extension" | "fileext" | "fileextension" => Test::Ext(list(v)),
        "kind" | "type" => match v {
            "folder" | "folders" | "directory" => Test::Folder,
            _ => KINDS.iter().find(|x| x.0.contains(&v)).map_or_else(|| Test::Ext(list(v)), |x| Test::Ext(list(x.1))),
        },
        "size" => size(v).map_or_else(plain, |(a, b)| Test::Size(a, b)),
        "date" | "modified" | "datemodified" => date(v).map_or_else(plain, |(a, b)| Test::Modified(a, b)),
        "created" | "datecreated" => date(v).map_or_else(plain, |(a, b)| Test::Created(a, b)),
        "content" | "contents" => Test::Content(v.into()),
        _ => plain(),
    }
}

fn size(v: &str) -> Option<(u64, u64)> {
    const K: u64 = 1024;
    Some(match v {
        "empty" => (0, 0),
        "tiny" => (1, 16 * K),
        "small" => (16 * K + 1, K * K),
        "medium" => (K * K + 1, 128 * K * K),
        "large" => (128 * K * K + 1, K * K * K),
        "huge" => (K * K * K + 1, 4 * K * K * K),
        "gigantic" => (4 * K * K * K + 1, u64::MAX),
        _ => {
            let one = |s: &str| -> Option<u64> {
                let n = s.trim_end_matches(|c: char| c.is_ascii_alphabetic());
                let unit = match &s[n.len()..] {
                    "" | "b" | "bytes" => 1.0,
                    "k" | "kb" => 1024.0,
                    "m" | "mb" => 1048576.0,
                    "g" | "gb" => 1073741824.0,
                    "t" | "tb" => 1099511627776.0,
                    _ => return None,
                };
                Some((n.replace(',', "").parse::<f64>().ok()? * unit) as u64)
            };
            if let Some((a, b)) = v.split_once("..") {
                (one(a)?, one(b)?)
            } else if let Some(x) = v.strip_prefix(">=") {
                (one(x)?, u64::MAX)
            } else if let Some(x) = v.strip_prefix("<=") {
                (0, one(x)?)
            } else if let Some(x) = v.strip_prefix('>') {
                (one(x)?.saturating_add(1), u64::MAX)
            } else if let Some(x) = v.strip_prefix('<') {
                (0, one(x)?.checked_sub(1)?)
            } else {
                let x = one(v.trim_start_matches('='))?;
                (x, x)
            }
        }
    })
}

/// Days since 1601-01-01 for a calendar date.
pub fn day(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 584_694
}
/// The first day of the week that day `n` is in. `first`: 0 for Monday to 6 for Sunday.
pub fn week_of(n: i64, first: i64) -> i64 {
    n - (n - first).rem_euclid(7) // 1601-01-01 was a Monday
}
/// The day a week starts on in this user's region.
pub fn first_day() -> i64 {
    use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_IFIRSTDAYOFWEEK};
    static DAY: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *DAY.get_or_init(|| {
        let mut b = [0u16; 4];
        let n = unsafe { GetLocaleInfoEx(windows_core::PCWSTR::null(), LOCALE_IFIRSTDAYOFWEEK, Some(&mut b)) };
        if n > 0 && (48..=54).contains(&b[0]) { b[0] as i64 - 48 } else { 6 }
    })
}
/// Year and month of a day number.
pub fn month_of(n: i64) -> (i64, i64) {
    let mut y = 1601 + n / 366;
    while day(y + 1, 1, 1) <= n {
        y += 1;
    }
    (y, (1..=12).rev().find(|&m| day(y, m, 1) <= n).unwrap_or(1))
}

/// From (included) to (left out), as file times.
fn date(v: &str) -> Option<(i64, i64)> {
    let off = local_offset();
    let ft = |d: i64| d * DAY - off;
    let now = (now_filetime() + off).div_euclid(DAY);
    let (y, m) = month_of(now);
    let week = week_of(now, first_day());
    let next = |y: i64, m: i64| if m == 12 { day(y + 1, 1, 1) } else { day(y, m + 1, 1) };
    let (a, b) = match v.replace([' ', '-', '_'], "").as_str() {
        "today" => (now, now + 1),
        "yesterday" => (now - 1, now),
        "thisweek" => (week, week + 7),
        "lastweek" => (week - 7, week),
        "thismonth" => (day(y, m, 1), next(y, m)),
        "lastmonth" => {
            if m == 1 {
                (day(y - 1, 12, 1), day(y, 1, 1))
            } else {
                (day(y, m - 1, 1), day(y, m, 1))
            }
        }
        "thisyear" => (day(y, 1, 1), day(y + 1, 1, 1)),
        "lastyear" => (day(y - 1, 1, 1), day(y, 1, 1)),
        _ => {
            // 2024, 2024-03, 2024-03-15, or the day first or last as Windows has it.
            let one = |s: &str| -> Option<(i64, i64)> {
                let n: Vec<i64> = s.split(['-', '/', '.']).map(|x| x.parse().ok()).collect::<Option<_>>()?;
                let ok = |y: i64, m: i64, d: i64| {
                    ((1601..9999).contains(&y) && (1..=12).contains(&m) && d >= 1 && day(y, m, d) < next(y, m))
                        .then(|| (day(y, m, d), day(y, m, d) + 1))
                };
                match n[..] {
                    [y] if (1601..9999).contains(&y) => Some((day(y, 1, 1), day(y + 1, 1, 1))),
                    [y, m] if y > 31 && (1..=12).contains(&m) => Some((day(y, m, 1), next(y, m))),
                    [y, m, d] if y > 31 => ok(y, m, d),
                    [a, b, y] => {
                        if day_first() {
                            ok(y, b, a).or_else(|| ok(y, a, b))
                        } else {
                            ok(y, a, b).or_else(|| ok(y, b, a))
                        }
                    }
                    _ => None,
                }
            };
            const FAR: i64 = 9_000_000;
            if let Some((a, b)) = v.split_once("..") {
                (one(a)?.0, one(b)?.1)
            } else if let Some(x) = v.strip_prefix(">=") {
                (one(x)?.0, FAR)
            } else if let Some(x) = v.strip_prefix("<=") {
                (0, one(x)?.1)
            } else if let Some(x) = v.strip_prefix('>') {
                (one(x)?.1, FAR)
            } else if let Some(x) = v.strip_prefix('<') {
                (0, one(x)?.0)
            } else {
                one(v.trim_start_matches('='))?
            }
        }
    };
    Some((ft(a), ft(b)))
}
fn day_first() -> bool {
    use windows::Win32::Globalization::*;
    let mut b = [0u16; 4];
    unsafe { GetLocaleInfoEx(windows_core::PCWSTR::null(), LOCALE_IDATE, Some(&mut b)) };
    b[0] != b'0' as u16
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine;
    fn hit(q: &str, name: &str, e: Entry) -> bool {
        Query::new(q).hit(&name.to_lowercase().chars().collect::<Vec<_>>(), &e, &|| String::new())
    }
    #[test]
    fn filters_as_explorer_has_them() {
        let e = Entry { size: 5 << 20, modified: now_filetime(), ..Default::default() };
        let dir = Entry { attrs: engine::ATTR_DIR, ..Default::default() };
        for q in [
            "",
            "holiday",
            "HOL 2024",
            "holiday OR x",
            "ext:jpg",
            "ext:.png;jpg",
            "kind:picture",
            "kind:=x OR kind:pics OR kind:photo",
            "size:medium",
            "size:>1mb",
            "size:4mb..6mb",
            "date:today",
            "date:thisweek",
            "modified:>2020",
            "*.jpg",
            "NOT dog",
            "-dog",
            "\"day 2024\"",
            "holiday kind:picture size:<1gb",
        ] {
            assert!(hit(q, "Holiday 2024.jpg", e), "{q}");
        }
        for q in [
            "holiday dog",
            "ext:png",
            "kind:music",
            "size:large",
            "size:<1mb",
            "date:yesterday",
            "date:2001",
            "-holiday",
            "\"2024 holiday\"",
            "*.png",
            "kind:folder",
            "created:today",
        ] {
            assert!(!hit(q, "Holiday 2024.jpg", e), "{q}");
        }
        assert!(hit("kind:folder", "x", dir) && !hit("size:empty", "x", dir));
        // Not a filter, so part of a name.
        assert!(!hit("size:big", "x", e) && !hit("foo:bar", "x", e));
    }
    #[test]
    fn filters_are_put_in_and_taken_out() {
        assert_eq!(with("cat", "size", "large"), "cat size:large");
        assert_eq!(with("cat size:large", "size", "tiny"), "cat size:tiny");
        assert_eq!(with("cat size:large", "size", "large"), "cat");
        assert_eq!(with("\"my cat\"", "date", "this week"), "\"my cat\" date:\"this week\"");
        assert!(
            has("cat date:\"this week\"", "date", "this week")
                && !has("cat date:today", "date", "this week")
                && !has("cat", "size", "tiny")
        );
        assert_eq!(inside_out("black cat kind:docs"), "content:\"black cat\" kind:docs");
        assert_eq!(inside_out("content:\"black cat\" kind:docs"), "black cat kind:docs");
        assert_eq!(Query::new("black cat kind:docs").words(), Some(vec!["black".into(), "cat".into()]));
        assert!(["*.txt", "a OR b", "NOT cat", "size:tiny", "x"].iter().all(|q| Query::new(q).words().is_none()));
        let (q, e) = (Query::new("cat ext:txt"), Entry::default());
        let low = |s: &str| s.chars().collect::<Vec<_>>();
        assert!(
            q.only_inside(&low("a.txt"), &e)
                && !q.only_inside(&low("cat.txt"), &e)
                && !q.only_inside(&low("a.png"), &e)
        );
    }
    #[test]
    fn dates_and_days() {
        assert_eq!((day(1601, 1, 1), day(1601, 12, 31), day(1970, 1, 1)), (0, 364, 134_774));
        for n in [0, 58, 59, 145_000, 154_321, 160_000] {
            let (y, m) = month_of(n);
            assert!(day(y, m, 1) <= n && n - day(y, m, 1) < 31, "{n}");
        }
        assert_eq!(date("2024-02-29").map(|x| x.1 - x.0), Some(DAY));
        assert_eq!(date("2023-02-29"), None);
        assert_eq!(date("2024").map(|x| (x.1 - x.0) / DAY), Some(366));
    }
    #[test]
    fn looks_inside_files() {
        let d = std::env::temp_dir().join(format!("swx_query_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mut long = vec![b'a'; (1 << 18) - 3];
        long.extend(b"Needle here"); // across the edge between two reads
        std::fs::write(d.join("a.txt"), long).unwrap();
        std::fs::write(d.join("b.txt"), "xNEEDLE".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>())
            .unwrap();
        std::fs::write(d.join("c.txt"), "nothing").unwrap();
        let got = std::sync::Mutex::new(vec![]);
        engine::search(d.to_str().unwrap(), "content:needle", false, &Default::default(), &|l| {
            got.lock().unwrap().extend((0..l.len()).map(|i| l.name(i)))
        });
        std::fs::remove_dir_all(&d).unwrap();
        let mut got = got.into_inner().unwrap();
        got.sort();
        assert_eq!(got, ["a.txt", "b.txt"]);
    }
}
