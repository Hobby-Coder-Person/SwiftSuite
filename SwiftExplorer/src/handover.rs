//! What Windows and other programs ask of us, and what we pass on to File
//! Explorer because only it can show it.
use crate::model::{BACKGROUNDS, GALLERY, HOME, LIBRARIES, LINUX, NETWORK, RECYCLE, THIS_PC};
use crate::shell::{self, Pidl};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{GUID, Interface, Result};

pub const S_TOP_BROWSER: GUID = GUID::from_u128(0x4C96BE40_915C_11CF_99D3_00AA004AE837);

#[derive(Debug, PartialEq, Default, Clone)]
pub struct Ask {
    pub path: String,
    /// Names to select there.
    pub select: Vec<String>,
    /// Words to search for there.
    pub find: Option<String>,
}

/// Places that we can show: anything on a disk or server, and the shell's own
/// folders that we know. The Control Panel and the like are pages, not folders.
pub fn ours(path: &str) -> bool {
    if path.is_empty() || path.starts_with("shell:") || path.starts_with("search") {
        return false;
    }
    if !path.starts_with("::") {
        return true;
    }
    let p = path.to_uppercase();
    [
        HOME,
        THIS_PC,
        RECYCLE,
        GALLERY,
        BACKGROUNDS,
        LIBRARIES,
        LINUX,
        NETWORK,
        "::{F874310E-B6B7-47DC-BC84-B9E6B38F5903}",
    ]
    .iter()
    .any(|k| p.strip_prefix(&k.to_uppercase()).is_some_and(|r| r.is_empty() || r.starts_with('\\')))
        && !p.contains("{26EE0668-A00A-44D7-9371-BEB064C98683}")
}

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let (mut o, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = (b[i] == b'%')
            .then(|| {
                s.get(i + 1..i + 3)
                    .filter(|h| h.bytes().all(|c| c.is_ascii_hexdigit()))
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
            })
            .flatten();
        o.push(hex.unwrap_or(if b[i] == b'+' { b' ' } else { b[i] }));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&o).into_owned()
}

/// `search-ms:query=…&crumb=location:…`, where a folder and words are named.
fn search_link(s: &str) -> Option<Ask> {
    let low = s.to_lowercase();
    let rest = &s[["search-ms:", "search:"].iter().find(|p| low.starts_with(**p))?.len()..];
    let mut a = Ask::default();
    for part in rest.split('&') {
        let Some((k, v)) = part.split_once('=') else { continue };
        let v = unescape(v);
        match k.to_lowercase().as_str() {
            "query" => a.find = Some(v),
            "crumb" => {
                if let Some(p) = v.get(..9).filter(|p| p.eq_ignore_ascii_case("location:")).map(|_| &v[9..]) {
                    a.path = p.into();
                } else if a.find.is_none() {
                    a.find = Some(v);
                }
            }
            _ => {}
        }
    }
    a.find = a.find.map(|f| f.trim().to_string()).filter(|f| !f.is_empty());
    if a.path.is_empty() {
        a.path = THIS_PC.into();
    }
    (a.find.is_some() && ours(&a.path)).then_some(a)
}

/// The `%1` of an "open" command. `None`: it is not for us, and has been passed on.
pub fn opened(arg: &str) -> Option<Ask> {
    // `"C:\"` arrives with the closing quote as part of the text.
    let arg = arg.trim_end_matches('"');
    if arg.to_lowercase().starts_with("search") && arg.contains(':') {
        let a = search_link(arg);
        if a.is_none() {
            to_explorer(arg);
        }
        return a;
    }
    let path = if arg.to_lowercase().starts_with("file:") { from_url(arg) } else { arg.to_string() };
    if in_explorer(&path) {
        return None;
    }
    if !ours(&path) {
        to_explorer(&path);
        return None;
    }
    Some(Ask { path, ..Default::default() })
}

fn from_url(u: &str) -> String {
    let mut b = [0u16; 2084];
    let mut n = b.len() as u32;
    let ok = unsafe {
        PathCreateFromUrlW(
            windows_core::PCWSTR(crate::engine::wide(u).as_ptr()),
            windows_core::PWSTR(b.as_mut_ptr()),
            &mut n,
            0,
        )
    }
    .is_ok();
    if ok { String::from_utf16_lossy(&b[..n as usize]) } else { u.into() }
}

/// Started directly, Explorer shows a place itself and asks nobody.
pub fn to_explorer(what: &str) {
    use std::os::windows::process::CommandExt;
    let dir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let _ = std::process::Command::new(format!(r"{dir}\explorer.exe"))
        .raw_arg(if what.starts_with("::") { format!("shell:{what}") } else { format!("\"{what}\"") })
        .spawn();
}

pub fn class_of(h: HWND) -> String {
    let mut b = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut b) } as usize;
    String::from_utf16_lossy(&b[..n])
}

/// The Explorer window with this handle, as programs can use it.
pub fn browser_of(h: HWND) -> Option<IWebBrowser2> {
    unsafe {
        let all: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok()?;
        (0..all.Count().ok()?)
            .filter_map(|i| all.Item(&VARIANT::from(i)).ok()?.cast::<IWebBrowser2>().ok())
            .find(|b| b.HWND().is_ok_and(|x| x.0 == h.0 as isize))
    }
}
pub fn view_of(b: &IWebBrowser2) -> Result<IFolderView> {
    unsafe {
        b.cast::<IServiceProvider>()?.QueryService::<IShellBrowser>(&S_TOP_BROWSER)?.QueryActiveShellView()?.cast()
    }
}
pub fn place_of(v: &IFolderView) -> Result<Pidl> {
    unsafe { v.GetFolder::<IPersistFolder2>()?.GetCurFolder().map(Pidl) }
}
pub fn variant(p: &Pidl) -> Result<VARIANT> {
    unsafe { InitVariantFromBuffer(p.0 as _, ILGetSize(Some(p.0))) }
}

/// A folder opened inside one of Explorer's own windows (the Control Panel's, say)
/// opens in that window, as it did without us.
fn in_explorer(path: &str) -> bool {
    unsafe {
        let h = GetForegroundWindow();
        if class_of(h) != "CabinetWClass" {
            return false;
        }
        shell::com_init();
        let go = || -> Option<()> {
            let b = browser_of(h)?;
            let (here, to) = (place_of(&view_of(&b).ok()?).ok()?, Pidl::parse(path).ok()?);
            if !ILIsParent(here.0, to.0, false).as_bool() || ILIsEqual(here.0, to.0).as_bool() {
                return None;
            }
            b.Navigate2(&variant(&to).ok()?, None, None, None, None).ok()
        };
        go().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn understands_searches() {
        let a = search_link("search-ms:displayname=x&query=b%20c&crumb=location:C%3A%5CUsers%5CJ%C3%B6").unwrap();
        assert_eq!((a.path.as_str(), a.find.as_deref()), (r"C:\Users\Jö", Some("b c")));
        assert_eq!(search_link("search-ms:query=b").unwrap().path, THIS_PC);
        assert_eq!(search_link("search-ms:crumb=location:C%3A"), None);
        assert_eq!(unescape("100%+a%zz%"), "100% a%zz%");
    }
    #[test]
    fn leaves_the_control_panel_to_explorer() {
        assert!(
            ours(r"C:\")
                && ours(r"\\server\x")
                && ours(THIS_PC)
                && ours(&format!(r"{LIBRARIES}\Documents.library-ms"))
                && ours(&RECYCLE.to_lowercase())
        );
        for p in [
            "",
            "::{26EE0668-A00A-44D7-9371-BEB064C98683}",
            r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\::{26EE0668-A00A-44D7-9371-BEB064C98683}",
            "::{5399E694-6CE5-4D6C-8FCE-1D8870FDCBA0}",
            "search-ms:x",
        ] {
            assert!(!ours(p), "{p}");
        }
    }
}
