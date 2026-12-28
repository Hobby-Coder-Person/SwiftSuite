//! Talks to SwiftDrive, the OneDrive sync program, when it is running: what it
//! is doing, sharing links, web addresses, and pictures of online-only files.
//! Everything here can wait for the network, so never call it on the UI thread.
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// The synced folder.
    pub root: String,
    pub text: String,
}
impl Status {
    pub fn covers(&self, path: &str) -> bool {
        let (r, p) = (self.root.trim_end_matches('\\').to_lowercase(), path.to_lowercase());
        !r.is_empty() && p.strip_prefix(&r).is_some_and(|x| x.is_empty() || x.starts_with('\\'))
    }
}

/// One request, one answer. Err also covers "not running".
fn ask(words: &[&str]) -> Result<String, String> {
    let name = format!(r"\\.\pipe\SwiftDrive.{}{}", std::env::var("USERNAME").unwrap_or_default(), std::env::var("SWIFTDRIVE_PIPE").unwrap_or_default());
    let mut tries = 0;
    let mut f = loop {
        // SECURITY_IDENTIFICATION: the program behind the pipe may not act as us.
        match std::fs::OpenOptions::new().read(true).write(true).security_qos_flags(1 << 16).open(&name) {
            Err(e) if e.raw_os_error() == Some(231) && tries < 50 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            r => break r.map_err(|e| e.to_string())?,
        }
    };
    f.write_all(format!("{}\n", words.join("\t")).as_bytes()).map_err(|e| e.to_string())?;
    let (mut b, mut c) = (Vec::new(), [0; 4096]);
    while let Ok(n) = f.read(&mut c) && n > 0 && b.len() < 1 << 20 {
        b.extend(&c[..n]);
    }
    let s = String::from_utf8_lossy(&b);
    match s.strip_prefix("ok") {
        Some(r) => Ok(r.trim().into()),
        None => Err(s.trim_start_matches("error\t").trim().into()),
    }
}

pub fn status() -> Option<Status> {
    ask(&["status"]).ok().map(|s| parse(&s))
}
fn parse(s: &str) -> Status {
    let get = |k: &str| s.lines().find_map(|l| l.split_once('\t').filter(|x| x.0 == k)).map(|x| x.1.to_owned()).unwrap_or_default();
    Status { root: get("root"), text: get("text") }
}

/// A sharing link (`web` false) or the address in OneDrive on the web.
pub fn address(path: &str, web: bool) -> Result<String, String> {
    ask(&[if web { "web" } else { "link" }, path]).and_then(|u| if u.starts_with("https://") { Ok(u) } else { Err("No address was returned.".into()) })
}

/// A picture file that shows what is in an online-only file.
pub fn thumbnail(path: &str) -> Result<String, String> {
    ask(&["thumb", path])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn status_is_read_and_covers_only_its_folder() {
        let s = parse("state\tok\ntext\tUp to date\nroot\tD:\\Cloud\nqueued\t0");
        assert_eq!(s, Status { root: "D:\\Cloud".into(), text: "Up to date".into() });
        assert!(s.covers("d:\\cloud") && s.covers("D:\\Cloud\\a.txt"));
        assert!(!s.covers("D:\\Clouds\\a.txt") && !Status::default().covers("C:\\x"));
    }
}
