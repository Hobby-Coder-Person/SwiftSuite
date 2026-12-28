//! Earlier versions of a file or folder: from restore points and other
//! snapshots of the drive, and from File History.
use crate::engine::{extended, wide};
use crate::files::{self, long, meta};
use crate::shell::{self, join, split};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows_core::{Error, PCWSTR, Result, w};

#[derive(Clone, Debug, PartialEq)]
pub struct Version {
    pub path: String,
    /// When the item was last changed, in that version.
    pub modified: i64,
    pub size: u64,
    pub dir: bool,
    pub from: String,
    /// Kept by OneDrive under this name; `path` is then the file itself.
    pub cloud: Option<String>,
}

/// `local` together with the versions OneDrive keeps, which can take a while.
pub fn with_cloud(path: &str, mut local: Vec<Version>) -> std::result::Result<Vec<Version>, String> {
    let c = crate::drive::versions(path)?;
    local.extend(c.into_iter().map(|(id, modified, size)| Version {
        path: path.into(),
        modified,
        size,
        dir: false,
        from: "OneDrive".into(),
        cloud: Some(id),
    }));
    local.sort_by_key(|x| std::cmp::Reverse(x.modified));
    Ok(local)
}

/// Every version on this PC that differs from the item as it is now, newest first.
pub fn list(path: &str) -> Vec<Version> {
    let mut v = vec![];
    if let Some((root, rest)) = share_of(path) {
        for (token, when) in snapshots(&root) {
            add(
                &mut v,
                join(&format!("{root}{token}"), rest),
                format!("Snapshot, {}", crate::engine::format_time(when)),
            );
        }
    }
    // The dated way does not reach every restore point.
    if v.is_empty() && path.as_bytes().get(1) == Some(&b':') && !path.starts_with("::") {
        let serial = |p: &str| {
            let mut n = 0;
            unsafe { GetVolumeInformationW(PCWSTR(wide(p).as_ptr()), None, Some(&mut n), None, None, None) }
                .ok()
                .map(|_| n)
        };
        let here = serial(&path[..3.min(path.len())]);
        for n in (1..=512).rev() {
            let root = format!(r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy{n}\");
            if here.is_some() && serial(&root) == here {
                add(&mut v, format!("{root}{}", path.get(3..).unwrap_or("")), "Restore point".into());
            }
        }
    }
    if let Some(root) = history_root() {
        history(&root, path, &mut v);
    }
    tidy(v, meta(path).ok().filter(|m| !m.dir()).map(|m| (m.time, m.size)))
}
fn add(v: &mut Vec<Version>, path: String, from: String) {
    if let Ok(m) = meta(&path) {
        v.push(Version { path, modified: m.time, size: m.size, dir: m.dir(), from, cloud: None });
    }
}
fn tidy(mut v: Vec<Version>, now: Option<(i64, u64)>) -> Vec<Version> {
    v.sort_by_key(|x| std::cmp::Reverse(x.modified));
    // The same contents appear in one snapshot after another.
    let mut seen: Vec<(i64, u64)> = now.into_iter().collect();
    v.retain(|x| {
        x.dir || {
            let k = (x.modified, x.size);
            let new = !seen.contains(&k);
            seen.push(k);
            new
        }
    });
    v
}

/// The share a path is on, with a backslash, and the rest of it. Local drives
/// are asked through their own share, as Explorer does.
fn share_of(path: &str) -> Option<(String, &str)> {
    if let Some(p) = path.strip_prefix(r"\\") {
        if p.starts_with('?') || p.starts_with('.') || p.contains("@GMT-") {
            return None;
        }
        let n = p.match_indices('\\').nth(1).map_or(p.len(), |x| x.0);
        return p.contains('\\').then(|| (format!(r"\\{}\", &p[..n]), p.get(n + 1..).unwrap_or("")));
    }
    let b = path.as_bytes();
    (b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
        .then(|| (format!(r"\\localhost\{}$\", &path[..1]), path.get(3..).unwrap_or("")))
}

/// The snapshots a file server offers for a share.
fn snapshots(root: &str) -> Vec<(String, i64)> {
    type Control = unsafe extern "system" fn(
        HANDLE,
        HANDLE,
        usize,
        usize,
        *mut [usize; 2],
        u32,
        *const u8,
        u32,
        *mut u8,
        u32,
    ) -> i32;
    const ENUMERATE: u32 = 0x144064;
    unsafe {
        let Ok(h) = CreateFileW(
            PCWSTR(wide(root).as_ptr()),
            FILE_READ_ATTRIBUTES.0 | SYNCHRONIZE.0 | FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        ) else {
            return vec![];
        };
        let f = windows::Win32::System::LibraryLoader::GetModuleHandleW(w!("ntdll.dll")).ok().and_then(|m| {
            windows::Win32::System::LibraryLoader::GetProcAddress(m, windows_core::s!("NtFsControlFile"))
        });
        let mut b = vec![0u32; 32 << 10];
        let mut io = [0usize; 2];
        let ok = f.is_some_and(|f| {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, Control>(f)(
                h,
                HANDLE::default(),
                0,
                0,
                &mut io,
                ENUMERATE,
                std::ptr::null(),
                0,
                b.as_mut_ptr() as _,
                128 << 10,
            ) == 0
        });
        let _ = CloseHandle(h);
        if !ok {
            return vec![];
        }
        // Three counts, then names one after the other.
        let bytes = (b[2] as usize).min((128 << 10) - 12) / 2;
        let text = String::from_utf16_lossy(std::slice::from_raw_parts((b.as_ptr() as *const u16).add(6), bytes));
        text.split('\0').filter_map(|t| Some((t.to_string(), token_time(t)?))).collect()
    }
}
/// "@GMT-2026.12.22-14.09.32"
fn token_time(t: &str) -> Option<i64> {
    let n: Vec<u16> = t.strip_prefix("@GMT-")?.split(['.', '-']).map(|x| x.parse().ok()).collect::<Option<_>>()?;
    utc(&n)
}
/// "2026-12-28T07:28:06.038Z"
pub fn iso_time(t: &str) -> Option<i64> {
    let t = t.trim_end_matches('Z').split('.').next()?;
    utc(&t.split(['-', 'T', ':']).map(|x| x.parse().ok()).collect::<Option<Vec<u16>>>()?)
}
fn utc(n: &[u16]) -> Option<i64> {
    let [y, mo, d, h, mi, s] = n[..] else { return None };
    let t = SYSTEMTIME { wYear: y, wMonth: mo, wDay: d, wHour: h, wMinute: mi, wSecond: s, ..Default::default() };
    let mut f = FILETIME::default();
    unsafe { windows::Win32::System::Time::SystemTimeToFileTime(&t, &mut f) }.ok()?;
    Some((f.dwHighDateTime as i64) << 32 | f.dwLowDateTime as i64)
}

/// The folder File History copies this PC's files to, when it is set up.
fn history_root() -> Option<String> {
    let c = std::fs::read(format!(
        r"{}\Microsoft\Windows\FileHistory\Configuration\Config1.xml",
        std::env::var("LOCALAPPDATA").ok()?
    ))
    .ok()?;
    let c = if c.starts_with(&[0xff, 0xfe]) {
        String::from_utf16_lossy(&c[2..].chunks_exact(2).map(|x| u16::from_le_bytes([x[0], x[1]])).collect::<Vec<_>>())
    } else {
        String::from_utf8_lossy(&c).into_owned()
    };
    let tag =
        |t: &str| c.split_once(&format!("<{t}>")).and_then(|x| x.1.split_once("</")).map(|x| x.0.trim().to_string());
    Some(format!(
        r"{}\FileHistory\{}\{}\Data",
        tag("TargetUrl")?.trim_end_matches('\\'),
        tag("UserName")?,
        tag("PCName")?
    ))
}
/// Copies there are called "name (2026_12_28 01_02_03 UTC).ext".
fn history(root: &str, path: &str, v: &mut Vec<Version>) {
    let Some((dir, name)) = split(path) else { return };
    let there = format!(r"{root}\{}", dir.replacen(':', "", 1).trim_end_matches('\\'));
    let (stem, ext) = name.rfind('.').filter(|&p| p > 0).map_or((&name[..], ""), |p| name.split_at(p));
    let Ok(d) = std::fs::read_dir(long(&there)) else { return };
    for e in d.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        let Some(when) = n
            .strip_prefix(stem)
            .and_then(|r| r.strip_suffix(ext))
            .and_then(|r| r.strip_prefix(" ("))
            .and_then(|r| r.strip_suffix(" UTC)"))
        else {
            continue;
        };
        let Some(t) =
            when.split(['_', ' ']).map(|x| x.parse().ok()).collect::<Option<Vec<u16>>>().and_then(|n| utc(&n))
        else {
            continue;
        };
        add(v, join(&there, &n), format!("File History, {}", crate::engine::format_time(t)));
    }
}

/// A file that holds this version. One in the cloud is downloaded first.
pub fn local(v: &Version) -> Result<String> {
    match &v.cloud {
        Some(id) => crate::drive::fetch(&v.path, id).map_err(|e| Error::new(E_FAIL, e)),
        None => Ok(v.path.clone()),
    }
}

/// Look at a version without risk to it: files are opened from a copy.
pub fn open(v: &Version) -> Result<()> {
    if v.dir {
        let exe = std::env::current_exe().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
        shell::run(&exe, &format!("\"{}\"", v.path), "", "open");
        return Ok(());
    }
    let dir = files::temp_dir("Versions")?;
    let to = join(&dir, &split(&v.path).unwrap_or_default().1);
    let from = local(v)?;
    unsafe {
        CopyFileExW(
            PCWSTR(extended(&from).as_ptr()),
            PCWSTR(extended(&to).as_ptr()),
            None,
            None,
            None,
            Default::default(),
        )
    }?;
    unsafe { SetFileAttributesW(PCWSTR(extended(&to).as_ptr()), FILE_ATTRIBUTE_READONLY) }?;
    shell::run(&to, "", "", "open");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shares_and_dates() {
        assert_eq!(share_of(r"C:\a\b.txt"), Some((r"\\localhost\C$\".into(), r"a\b.txt")));
        assert_eq!(share_of(r"C:\"), Some((r"\\localhost\C$\".into(), "")));
        assert_eq!(share_of(r"\\nas\files\x\y"), Some((r"\\nas\files\".into(), r"x\y")));
        assert_eq!(share_of(r"\\nas\files"), Some((r"\\nas\files\".into(), "")));
        assert_eq!(share_of(r"\\?\C:\a"), None);
        assert_eq!(share_of(crate::model::THIS_PC), None);
        assert_eq!(token_time("@GMT-1601.01.01-00.00.01"), Some(10_000_000));
        assert_eq!(token_time("@GMT-2026.13.01-00.00.01"), None);
        assert_eq!(token_time("nonsense"), None);
        assert_eq!(iso_time("1601-01-01T00:00:01.250Z"), Some(10_000_000));
        assert_eq!(iso_time("soon"), None);
    }
    #[test]
    fn file_history_names() {
        let d = std::env::temp_dir().join(format!("swx_hist_{}", std::process::id()));
        let there = d.join(r"C\work");
        std::fs::create_dir_all(&there).unwrap();
        for n in [
            "a (2026_01_02 03_04_05 UTC).txt",
            "a (2026_02_02 03_04_05 UTC).txt",
            "a (copy).txt",
            "ab (2026_01_02 03_04_05 UTC).txt",
            "a (2026_01_02 03_04_05 UTC).doc",
        ] {
            std::fs::write(there.join(n), n).unwrap();
        }
        let mut v = vec![];
        history(d.to_str().unwrap(), r"C:\work\a.txt", &mut v);
        assert_eq!(v.len(), 2);
        assert!(v.iter().all(|x| x.from.starts_with("File History") && !x.dir));
        std::fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn repeats_are_dropped() {
        let v = |m, s, dir| Version {
            path: format!("{m}{s}"),
            modified: m,
            size: s,
            dir,
            from: String::new(),
            cloud: None,
        };
        let t = tidy(vec![v(1, 1, false), v(3, 1, false), v(1, 1, false), v(5, 5, false)], Some((5, 5)));
        assert_eq!(t.iter().map(|x| x.modified).collect::<Vec<_>>(), [3, 1]);
        assert_eq!(tidy(vec![v(1, 0, true), v(1, 0, true)], None).len(), 2);
    }
}
