//! Making SwiftExplorer the program that opens folders and answers Win+E, and
//! undoing it. Only this user's own settings change, never the computer's, and
//! what was there before is kept to be put back.
use crate::engine::wide;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::*;
use windows_core::{PCWSTR, Result};

const VERB: &str = "swiftexplorer";
/// The object behind Win+E and the taskbar's Explorer button.
const WIN_E: &str = r"CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow";
const CLASSES: &str = r"Software\Classes";
const KEPT: &str = r"Software\SwiftExplorer\Before";

fn read(key: &str, name: &str) -> Option<String> {
    let mut b = [0u16; 2048];
    let mut n = size_of_val(&b) as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, PCWSTR(wide(key).as_ptr()), PCWSTR(wide(name).as_ptr()), RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as _), Some(&mut n)) };
    r.is_ok().then(|| String::from_utf16_lossy(&b[..(n as usize / 2).saturating_sub(1)]))
}
fn write(key: &str, name: &str, v: &str) -> Result<()> {
    let w = wide(v);
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(wide(key).as_ptr()), PCWSTR(wide(name).as_ptr()), REG_SZ.0, Some(w.as_ptr() as _), size_of_val(&w[..]) as u32) }.ok()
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
                let _ = RegQueryInfoKeyW(h, None, None, None, Some(&mut subs), None, None, Some(&mut vals), None, None, None, None);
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
    read(&format!(r"{base}\Directory\shell"), "").as_deref() == Some(VERB)
}

pub fn set(on: bool) -> Result<()> {
    let exe = std::env::current_exe().unwrap_or_default().to_string_lossy().into_owned();
    if on { enable(CLASSES, KEPT, &exe)? } else { disable(CLASSES, KEPT)? }
    use windows::Win32::UI::Shell::*;
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    Ok(())
}

fn enable(base: &str, kept: &str, exe: &str) -> Result<()> {
    if !on_in(base) {
        for c in ["Directory", "Drive"] {
            match read(&format!(r"{base}\{c}\shell"), "") {
                Some(v) => write(kept, c, &v)?,
                None => drop_value(kept, c)?,
            }
        }
    }
    let win_e = format!(r"{base}\{WIN_E}\command");
    write(&win_e, "DelegateExecute", "")?;
    write(&win_e, "", &format!("\"{exe}\""))?;
    for c in ["Drive", "Directory"] {
        let k = format!(r"{base}\{c}\shell");
        write(&format!(r"{k}\{VERB}"), "", "Open with SwiftExplorer")?;
        write(&format!(r"{k}\{VERB}"), "Icon", exe)?;
        write(&format!(r"{k}\{VERB}\command"), "", &format!("\"{exe}\" \"%1\""))?;
        write(&k, "", VERB)?;
    }
    Ok(())
}

fn disable(base: &str, kept: &str) -> Result<()> {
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
    drop_tree(&format!(r"{base}\{WIN_E}\command"))?;
    tidy(base, WIN_E);
    drop_tree(kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn puts_everything_back() {
        // A copy of the layout under a key of its own; the real one is not touched.
        let top = format!(r"Software\swx_test_{}", std::process::id());
        let (base, kept) = (format!(r"{top}\Classes"), format!(r"{top}\Before"));
        write(&format!(r"{base}\Drive\shell"), "", "other").unwrap();
        write(&format!(r"{base}\Drive\shell\other\command"), "", "x.exe").unwrap();
        enable(&base, &kept, r"C:\a b\s.exe").unwrap();
        enable(&base, &kept, r"C:\a b\s.exe").unwrap(); // twice does no harm
        assert!(on_in(&base));
        assert_eq!(read(&format!(r"{base}\Directory\shell\{VERB}\command"), "").as_deref(), Some("\"C:\\a b\\s.exe\" \"%1\""));
        assert_eq!(read(&format!(r"{base}\{WIN_E}\command"), "DelegateExecute").as_deref(), Some(""));
        disable(&base, &kept).unwrap();
        assert!(!on_in(&base));
        assert_eq!(read(&format!(r"{base}\Drive\shell"), "").as_deref(), Some("other"));
        assert_eq!(read(&format!(r"{base}\Drive\shell\other\command"), "").as_deref(), Some("x.exe"));
        let gone = |k: &str| unsafe {
            let mut h = HKEY::default();
            RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(wide(k).as_ptr()), None, KEY_READ, &mut h).is_err()
        };
        assert!(gone(&format!(r"{base}\Directory")) && gone(&format!(r"{base}\CLSID")) && gone(&kept));
        drop_tree(&top).unwrap();
    }
}
