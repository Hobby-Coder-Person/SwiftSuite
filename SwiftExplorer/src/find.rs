//! What a search needs from Windows: its index of what is inside files, and
//! the list of searches made before, which Explorer shows too.
use crate::engine::{self, Entry, Listing};
use crate::query::Query;
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Variant::VARIANT;
use windows_core::{BSTR, GUID, PCWSTR, Result, w};

/// Call something of an object by its name, as scripts do.
fn call(d: &IDispatch, name: &str, flags: DISPATCH_FLAGS, args: &mut [VARIANT]) -> Result<VARIANT> {
    let n = engine::wide(name);
    let (mut id, mut out) = (0, VARIANT::default());
    args.reverse(); // the last one goes first
    let p = DISPPARAMS { rgvarg: args.as_mut_ptr(), cArgs: args.len() as u32, ..Default::default() };
    unsafe {
        d.GetIDsOfNames(&GUID::zeroed(), &PCWSTR(n.as_ptr()), 1, 0x400, &mut id)?;
        d.Invoke(id, &GUID::zeroed(), 0x400, flags, &p, Some(&mut out), None, None)?;
    }
    Ok(out)
}
fn text(s: &str) -> VARIANT {
    VARIANT::from(BSTR::from(s))
}

/// The question to Windows' index: files under `root` with all these words inside.
fn question(root: &str, words: &[String]) -> String {
    let words: Vec<String> = words.iter().map(|w| format!("\"{}*\"", w.replace('"', "").replace('\'', "''"))).collect();
    let place = if root.is_empty() {
        String::new()
    } else {
        format!("SCOPE='file:{}' AND ", root.replace('\\', "/").replace('\'', "''"))
    };
    format!(
        "SELECT TOP 5000 System.ItemPathDisplay FROM SystemIndex WHERE {place}CONTAINS(System.Search.Contents,'{}')",
        words.join(" AND ")
    )
}
fn ask(sql: &str) -> Result<String> {
    unsafe {
        let c: IDispatch = CoCreateInstance(&CLSIDFromProgID(w!("ADODB.Connection"))?, None, CLSCTX_INPROC_SERVER)?;
        call(
            &c,
            "Open",
            DISPATCH_METHOD,
            &mut [text("Provider=Search.CollatorDSO;Extended Properties='Application=Windows';")],
        )?;
        let r = IDispatch::try_from(&call(&c, "Execute", DISPATCH_METHOD, &mut [text(sql)])?)?;
        // Fails when there is nothing, which is as good as an empty answer.
        let s = call(
            &r,
            "GetString",
            DISPATCH_METHOD,
            &mut [VARIANT::from(2), VARIANT::from(-1), text("\t"), text("\n"), text("")],
        )?;
        Ok(String::from_utf16_lossy(&BSTR::try_from(&s)?))
    }
}

/// Files with the words of the search inside them, as far as Windows has read
/// them. Those found by their name are left out: the search itself has them.
pub fn inside(root: &str, query: &str, hidden: bool) -> Listing {
    use std::os::windows::fs::MetadataExt;
    let (mut out, q) = (Listing::default(), Query::new(query));
    let Some(words) = q.words() else { return out };
    crate::shell::com_init();
    let base = if root.is_empty() { String::new() } else { format!("{}\\", root.trim_end_matches('\\')) };
    for p in ask(&question(root, &words)).unwrap_or_default().lines() {
        let (Some(rel), Ok(m)) = (p.get(base.len()..), std::fs::symlink_metadata(p)) else { continue };
        let e = Entry {
            attrs: m.file_attributes(),
            size: m.file_size(),
            modified: m.last_write_time() as i64,
            created: m.creation_time() as i64,
            ..Default::default()
        };
        let low: Vec<char> = rel.rsplit('\\').next().unwrap_or(rel).to_lowercase().chars().collect();
        if (hidden || e.attrs & engine::ATTR_HIDDEN == 0) && q.only_inside(&low, &e) {
            out.push(&rel.encode_utf16().collect::<Vec<_>>(), e);
        }
    }
    out
}

const WORDS: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\WordWheelQuery");
fn value(name: PCWSTR) -> Option<Vec<u8>> {
    let mut b = vec![0u8; 4096];
    let mut n = b.len() as u32;
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, WORDS, name, RRF_RT_REG_BINARY, None, Some(b.as_mut_ptr() as _), Some(&mut n))
    }
    .ok()
    .ok()?;
    b.truncate(n as usize);
    Some(b)
}
/// Searches made before, the newest first.
pub fn recent() -> Vec<String> {
    let order = value(w!("MRUListEx")).unwrap_or_default();
    order
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .take_while(|&n| n != u32::MAX)
        .filter_map(|n| {
            let b = value(PCWSTR(engine::wide(&n.to_string()).as_ptr()))?;
            let u: Vec<u16> =
                b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
            Some(String::from_utf16_lossy(&u)).filter(|s| !s.is_empty())
        })
        .collect()
}
/// Add one, or forget them all.
pub fn remember(new: Option<&str>) {
    let mut v = if new.is_some() { recent() } else { vec![] };
    if let Some(n) = new {
        v.retain(|o| !o.eq_ignore_ascii_case(n));
        v.insert(0, n.into());
        v.truncate(20);
    }
    let set = |name: &str, b: &[u8]| unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            WORDS,
            PCWSTR(engine::wide(name).as_ptr()),
            REG_BINARY.0,
            Some(b.as_ptr() as _),
            b.len() as u32,
        )
    };
    for (i, s) in v.iter().enumerate() {
        let _ = set(&i.to_string(), &engine::wide(s).iter().flat_map(|c| c.to_le_bytes()).collect::<Vec<u8>>());
    }
    let order: Vec<u8> = (0..v.len() as u32).chain([u32::MAX]).flat_map(u32::to_le_bytes).collect();
    let _ = set("MRUListEx", &order);
    for i in v.len()..64 {
        let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, WORDS, PCWSTR(engine::wide(&i.to_string()).as_ptr())) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_question_keeps_quotes_in_place() {
        assert_eq!(
            question(r"D:\it's", &["o'brien".into(), "a\"b".into()]),
            "SELECT TOP 5000 System.ItemPathDisplay FROM SystemIndex WHERE SCOPE='file:D:/it''s' AND CONTAINS(System.Search.Contents,'\"o''brien*\" AND \"ab*\"')"
        );
        assert!(!question("", &["x".into()]).contains("SCOPE"));
    }
}
