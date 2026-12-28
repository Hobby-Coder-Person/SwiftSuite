//! Making SwiftExplorer the program that opens folders and answers Win+E, and
//! undoing it. Only this user's own settings change, never the computer's, and
//! what was there before is kept to be put back.
use crate::engine::wide;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::*;
use windows_core::{PCWSTR, Result};

/// The entry that earlier versions added to folders and drives.
const VERB: &str = "swiftexplorer";
/// What stands in our commands and in nobody else's.
const MARK: &str = "\" --open \"%1\"";
/// Everything that ends in a folder window. Whatever Windows opens as a folder
/// (disks, This PC, the Recycle Bin, servers, libraries) is a `Folder`; archives
/// and searches have commands of their own.
const OPENS: [&str; 6] = [
    r"Folder\shell\open",
    r"Folder\shell\explore",
    r"CompressedFolder\shell\Open",
    r"ArchiveFolder\shell\Open",
    r"search-ms\shell\open",
    r"search\shell\open",
];
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// The object behind Win+E and the taskbar's Explorer button.
const WIN_E: &str = r"CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow";
const CLASSES: &str = r"Software\Classes";
const KEPT: &str = r"Software\SwiftExplorer\Before";

pub(crate) fn read(key: &str, name: &str) -> Option<String> {
    let mut b = [0u16; 2048];
    let mut n = size_of_val(&b) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(wide(key).as_ptr()),
            PCWSTR(wide(name).as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(b.as_mut_ptr() as _),
            Some(&mut n),
        )
    };
    r.is_ok().then(|| String::from_utf16_lossy(&b[..(n as usize / 2).saturating_sub(1)]))
}
pub(crate) fn number(key: &str, name: &str) -> Option<u32> {
    let (mut v, mut n) = (0u32, 4);
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(wide(key).as_ptr()),
            PCWSTR(wide(name).as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut _ as _),
            Some(&mut n),
        )
    };
    r.is_ok().then_some(v)
}
/// Start a command when the user signs in, or no longer.
pub(crate) fn at_sign_in(name: &str, command: Option<&str>) -> Result<()> {
    match command {
        Some(c) => write(RUN, name, c),
        None => drop_value(RUN, name),
    }
}
/// Open these places again after the next sign-in, once. Windows takes no more
/// than 260 characters, so what does not fit is left out.
pub(crate) fn open_again(places: &[String]) {
    let Ok(exe) = std::env::current_exe() else { return };
    let mut c = format!("\"{}\"", exe.display());
    for p in places {
        let one = format!(" \"{p}{}\"", if p.ends_with('\\') { "\\" } else { "" });
        if c.encode_utf16().count() + one.encode_utf16().count() < 260 {
            c += &one;
        }
    }
    let _ = write(
        r"Software\Microsoft\Windows\CurrentVersion\RunOnce",
        &format!("SwiftExplorer {}", std::process::id()),
        &c,
    );
}
fn write(key: &str, name: &str, v: &str) -> Result<()> {
    let w = wide(v);
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(wide(key).as_ptr()),
            PCWSTR(wide(name).as_ptr()),
            REG_SZ.0,
            Some(w.as_ptr() as _),
            size_of_val(&w[..]) as u32,
        )
    }
    .ok()
}
fn fine(e: WIN32_ERROR) -> Result<()> {
    if e == ERROR_FILE_NOT_FOUND { Ok(()) } else { e.ok() }
}
fn drop_value(key: &str, name: &str) -> Result<()> {
    fine(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(wide(key).as_ptr()), PCWSTR(wide(name).as_ptr())) })
}
fn drop_tree(key: &str) -> Result<()> {
    fine(unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(wide(key).as_ptr())) })
}
/// Remove keys that have nothing left in them, from the inside out.
fn tidy(base: &str, below: &str) {
    let mut k = below;
    loop {
        let full = format!("{base}\\{k}");
        let mut h = HKEY::default();
        let (mut subs, mut vals) = (1, 1);
        unsafe {
            if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(wide(&full).as_ptr()), None, KEY_READ, &mut h).is_ok() {
                let _ = RegQueryInfoKeyW(
                    h,
                    None,
                    None,
                    None,
                    Some(&mut subs),
                    None,
                    None,
                    Some(&mut vals),
                    None,
                    None,
                    None,
                    None,
                );
                let _ = RegCloseKey(h);
            }
            if subs + vals > 0 || RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(wide(&full).as_ptr())).is_err() {
                return;
            }
        }
        let Some((up, _)) = k.rsplit_once('\\') else { return };
        k = up;
    }
}

pub fn is_on() -> bool {
    on_in(CLASSES)
}
fn on_in(base: &str) -> bool {
    read(&format!(r"{base}\{}\command", OPENS[0]), "").is_some_and(|c| c.ends_with(MARK))
}
/// Switched on by a version that took over folders and drives only.
fn old_in(base: &str) -> bool {
    read(&format!(r"{base}\Directory\shell"), "").as_deref() == Some(VERB)
}

pub fn set(on: bool) -> Result<()> {
    let exe = std::env::current_exe().unwrap_or_default().to_string_lossy().into_owned();
    crate::helper::stop();
    if on {
        enable(CLASSES, KEPT, &exe)?;
        write(RUN, "SwiftExplorer", &format!("\"{exe}\" --helper"))?;
        crate::helper::start();
    } else {
        disable(CLASSES, KEPT)?;
        drop_value(RUN, "SwiftExplorer")?;
    }
    use windows::Win32::UI::Shell::*;
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    Ok(())
}
/// Bring what an earlier version set up, or a copy in another place, up to date.
pub fn refresh() {
    let exe = std::env::current_exe().unwrap_or_default().to_string_lossy().into_owned();
    if old_in(CLASSES) {
        let _ = set(true);
    } else if is_on() {
        // Only when the program it names is gone: running a second copy once
        // must not make that one the standard.
        let there = read(&format!(r"{CLASSES}\{}\command", OPENS[0]), "")
            .and_then(|c| c.trim_start_matches('"').split('"').next().map(|p| std::path::Path::new(p).exists()));
        if there == Some(false) {
            let _ = set(true);
        } else {
            crate::helper::start_with(
                read(RUN, "SwiftExplorer")
                    .and_then(|c| c.trim_start_matches('"').split('"').next().map(String::from))
                    .unwrap_or(exe),
            );
        }
    }
}

fn enable(base: &str, kept: &str, exe: &str) -> Result<()> {
    if old_in(base) {
        disable_old(base, kept)?;
    }
    let win_e = format!(r"{base}\{WIN_E}\command");
    write(&win_e, "DelegateExecute", "")?;
    write(&win_e, "", &format!("\"{exe}\""))?;
    for k in OPENS {
        let c = format!(r"{base}\{k}\command");
        // Another file manager may be here already.
        if !read(&c, "").is_some_and(|v| v.ends_with(MARK)) {
            for n in ["", "DelegateExecute"] {
                match read(&c, n) {
                    Some(v) => write(&format!(r"{kept}\{k}"), n, &v)?,
                    None => drop_value(&format!(r"{kept}\{k}"), n)?,
                }
            }
        }
        // Empty, or Windows would use its own object and not look at the command.
        write(&c, "DelegateExecute", "")?;
        write(&c, "", &format!("\"{exe}{MARK}"))?;
    }
    Ok(())
}

fn disable(base: &str, kept: &str) -> Result<()> {
    disable_old(base, kept)?;
    for k in OPENS {
        let c = format!(r"{base}\{k}\command");
        if read(&c, "").is_some_and(|v| v.ends_with(MARK)) {
            for n in ["", "DelegateExecute"] {
                match read(&format!(r"{kept}\{k}"), n) {
                    Some(v) => write(&c, n, &v)?,
                    None => drop_value(&c, n)?,
                }
            }
        }
        tidy(base, &format!(r"{k}\command"));
    }
    drop_tree(&format!(r"{base}\{WIN_E}\command"))?;
    tidy(base, WIN_E);
    drop_tree(kept)
}

fn disable_old(base: &str, kept: &str) -> Result<()> {
    for c in ["Directory", "Drive"] {
        let k = format!(r"{base}\{c}\shell");
        if read(&k, "").as_deref() == Some(VERB) {
            match read(kept, c) {
                Some(v) => write(&k, "", &v)?,
                None => drop_value(&k, "")?,
            }
        }
        drop_tree(&format!(r"{k}\{VERB}"))?;
        tidy(base, &format!(r"{c}\shell"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn gone(k: &str) -> bool {
        let mut h = HKEY::default();
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(wide(k).as_ptr()), None, KEY_READ, &mut h).is_err() }
    }
    #[test]
    fn puts_everything_back() {
        // A copy of the layout under a key of its own; the real one is not touched.
        let top = format!(r"Software\swx_test_{}", std::process::id());
        let (base, kept) = (format!(r"{top}\Classes"), format!(r"{top}\Before"));
        // Another program has taken over folders, and an old version of ours drives.
        write(&format!(r"{base}\Folder\shell\open\command"), "", "other.exe %1").unwrap();
        write(&format!(r"{base}\Drive\shell"), "", VERB).unwrap();
        write(&format!(r"{base}\Directory\shell"), "", VERB).unwrap();
        write(&format!(r"{base}\Directory\shell\{VERB}\command"), "", "x.exe").unwrap();
        write(&kept, "Drive", "before").unwrap();
        assert!(old_in(&base) && !on_in(&base));
        enable(&base, &kept, r"C:\a b\s.exe").unwrap();
        enable(&base, &kept, r"C:\a b\s.exe").unwrap(); // twice does no harm
        assert!(on_in(&base) && !old_in(&base));
        for k in OPENS {
            assert_eq!(read(&format!(r"{base}\{k}\command"), "").as_deref(), Some("\"C:\\a b\\s.exe\" --open \"%1\""));
            assert_eq!(read(&format!(r"{base}\{k}\command"), "DelegateExecute").as_deref(), Some(""));
        }
        disable(&base, &kept).unwrap();
        assert!(!on_in(&base));
        assert_eq!(read(&format!(r"{base}\Folder\shell\open\command"), "").as_deref(), Some("other.exe %1"));
        assert_eq!(read(&format!(r"{base}\Folder\shell\open\command"), "DelegateExecute"), None);
        assert_eq!(read(&format!(r"{base}\Drive\shell"), "").as_deref(), Some("before"));
        for k in [r"Directory", "CLSID", "CompressedFolder", "search-ms", r"Folder\shell\explore"] {
            assert!(gone(&format!(r"{base}\{k}")), "{k}");
        }
        assert!(gone(&kept));
        drop_tree(&top).unwrap();
    }
}
