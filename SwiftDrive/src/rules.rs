//! Which names OneDrive accepts, and how conflicting copies are named.

pub const MAX_PATH: usize = 400;
pub const MAX_FILE: i64 = 268_435_456_000; // OneDrive's own policy: 250 GB

/// Names the client keeps local, silently.
pub fn ignored(name: &str) -> bool {
    let l = name.to_lowercase();
    l.starts_with("~$")
        || l.ends_with(".tmp")
        || l.ends_with(".laccdb")
        || matches!(l.as_str(), "desktop.ini" | "thumbs.db" | ".ds_store" | ".lock" | "$recycle.bin")
}

/// Why OneDrive would refuse this name, if it would.
pub fn invalid(name: &str) -> Option<&'static str> {
    let l = name.to_lowercase();
    if name.chars().any(|c| "\"*:<>?/\\|".contains(c) || (c as u32) < 32) {
        return Some("contains characters that aren't allowed");
    }
    if name.starts_with(' ') || name.ends_with(' ') || name.ends_with('.') {
        return Some("begins or ends with a space, or ends with a full stop");
    }
    let stem = l.split('.').next().unwrap_or("");
    let port = |p: &str| stem.len() == 4 && stem.starts_with(p) && stem.as_bytes()[3].is_ascii_digit();
    if matches!(stem, "con" | "prn" | "aux" | "nul") || port("com") || port("lpt") || l.contains("_vti_") {
        return Some("is a reserved name");
    }
    None
}

/// `Report.docx` -> `Report-PCNAME.docx`, then `-PCNAME-2`, as OneDrive names them.
pub fn conflict_name(name: &str, device: &str, n: u32) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    if n < 2 { format!("{stem}-{device}{ext}") } else { format!("{stem}-{device}-{n}{ext}") }
}

pub fn device() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into())
}

#[test]
fn names() {
    assert!(ignored("~$a.docx") && ignored("x.TMP") && !ignored("tmp.txt"));
    assert!(
        invalid("con.txt").is_some() && invalid("COM1").is_some() && invalid("a ").is_some() && invalid("a.").is_some()
    );
    assert!(invalid("console.txt").is_none() && invalid("común.txt").is_none() && invalid(".gitignore").is_none());
    assert_eq!(conflict_name("a.b.txt", "PC", 1), "a.b-PC.txt");
    assert_eq!(conflict_name(".env", "PC", 2), ".env-PC-2");
}

/// Is `rel` the folder `dir` or something in it? An empty `dir` holds nothing.
pub fn within(rel: &str, dir: &str) -> bool {
    let (r, d) = (rel.to_lowercase(), dir.to_lowercase());
    !d.is_empty() && r.strip_prefix(&d).is_some_and(|x| x.is_empty() || x.starts_with('\\'))
}
