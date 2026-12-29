//! Talks to SwiftDrive, the OneDrive sync program: what it is doing, which files
//! are on their way or can't be sent, storage, sharing links, earlier versions,
//! and pictures of online-only files. Its docs/PROTOCOL.md describes the pipe.
//! Everything here can wait for the network, so never call it on the UI thread.
use crate::cloud::CloudState;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;

/// What the user can ask for from the OneDrive menu.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ask {
    Start,
    Show,
    Sync,
    /// For so many hours.
    Pause(u8),
    Resume,
    Confirm,
    Restore,
}

/// How far a large upload has come.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Copying {
    pub files: u64,
    pub bytes: u64,
    /// Files and bytes still to go, once they have been counted.
    pub left: Option<(u64, u64)>,
    pub seconds: Option<u64>,
}

/// SwiftDrive as last seen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Drive {
    pub running: bool,
    /// The synced folder.
    pub root: String,
    /// ok, syncing, paused, starting, held, problems or error.
    pub state: String,
    pub text: String,
    pub held: u64,
    pub readonly: bool,
    pub copying: Option<Copying>,
    /// Used and total bytes in the account.
    pub space: Option<(u64, u64)>,
    /// Path and reason of what can't be synced.
    pub problems: Vec<(String, String)>,
    /// What happened to which path, newest first.
    pub recent: Vec<(String, String)>,
    /// Marks for items, and for the folders they are in, by lower-case path.
    pub marks: HashMap<String, (CloudState, String)>,
}
impl Drive {
    pub fn covers(&self, path: &str) -> bool {
        let (r, p) = (self.root.trim_end_matches('\\').to_lowercase(), path.to_lowercase());
        !r.is_empty() && p.strip_prefix(&r).is_some_and(|x| x.is_empty() || x.starts_with('\\'))
    }
    pub fn mark(&self, path: &str) -> Option<&(CloudState, String)> {
        if self.marks.is_empty() { None } else { self.marks.get(&path.to_lowercase()) }
    }
    /// The picture for the state, and whether it asks for attention.
    pub fn glyph(&self) -> (&'static str, bool) {
        match self.state.as_str() {
            _ if !self.running => ("\u{E8D8}", true),
            "syncing" | "starting" => ("\u{E895}", false),
            "paused" => ("\u{E769}", false),
            "held" | "problems" | "error" => ("\u{E783}", true),
            _ => ("\u{E753}", false),
        }
    }
    /// The state in more detail, a line each.
    pub fn lines(&self) -> Vec<String> {
        let mut v = vec![];
        if !self.running {
            return vec!["SwiftDrive is not running, so nothing is synced".into()];
        }
        v.push(self.text.clone());
        let size = crate::engine::format_bytes;
        if let Some(c) = self.copying {
            v.push(match c.left {
                Some((f, b)) => format!("{} files sent, {} left ({})", grouped(c.files), grouped(f), size(b)),
                None => format!("{} files sent ({})", grouped(c.files), size(c.bytes)),
            });
            if let Some(s) = c.seconds.filter(|s| *s > 0) {
                v.push(format!("About {} left", span(s)));
            }
        }
        if let Some((used, all)) = self.space {
            v.push(if all > 0 {
                format!("{} used of {} ({}%)", size(used), size(all), used * 100 / all)
            } else {
                format!("{} used", size(used))
            });
        }
        v
    }
}
fn grouped(n: u64) -> String {
    crate::engine::format_size(n * 1024).trim_end_matches(" KB").into()
}
fn span(s: u64) -> String {
    let n = |v: u64, u: &str| format!("{v} {u}{}", if v == 1 { "" } else { "s" });
    match s {
        ..90 => "a minute".into(),
        90..5400 => n((s + 30) / 60, "minute"),
        5400..129_600 => n((s + 1800) / 3600, "hour"),
        _ => n((s + 43_200) / 86_400, "day"),
    }
}

// ---------------------------------------------------------------- the pipe

/// One request, one answer. Err also covers "not running".
fn raw(words: &[&str]) -> Result<String, String> {
    if words.iter().any(|w| w.contains(['\t', '\n', '\r'])) {
        return Err("This name can't be sent to SwiftDrive.".into());
    }
    let name = format!(
        r"\\.\pipe\SwiftDrive.{}{}",
        std::env::var("USERNAME").unwrap_or_default(),
        std::env::var("SWIFTDRIVE_PIPE").unwrap_or_default()
    );
    let mut tries = 0;
    let mut f = loop {
        // SECURITY_IDENTIFICATION: the program behind the pipe may not act as us.
        match std::fs::OpenOptions::new().read(true).write(true).security_qos_flags(1 << 16).open(&name) {
            Err(e) if e.raw_os_error() == Some(231) && tries < 50 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            r => {
                break r.map_err(|e| {
                    if e.raw_os_error() == Some(2) { "SwiftDrive is not running.".into() } else { e.to_string() }
                })?;
            }
        }
    };
    f.write_all(format!("{}\n", words.join("\t")).as_bytes()).map_err(|e| e.to_string())?;
    let (mut b, mut c) = (Vec::new(), [0; 16384]);
    while let Ok(n) = f.read(&mut c)
        && n > 0
        && b.len() < 4 << 20
    {
        b.extend(&c[..n]);
    }
    Ok(String::from_utf8_lossy(&b).into_owned())
}
fn ask(words: &[&str]) -> Result<String, String> {
    let s = raw(words)?;
    match s.strip_prefix("ok") {
        Some(r) => Ok(r.trim().into()),
        None => Err(s.trim_start_matches("error\t").trim().into()),
    }
}

fn parse(s: &str) -> Drive {
    let get = |k: &str| s.lines().find_map(|l| l.split_once('\t').filter(|x| x.0 == k)).map(|x| x.1);
    let n = |k: &str| get(k).and_then(|v| v.parse::<u64>().ok());
    let t = |k: &str| get(k).unwrap_or_default().to_owned();
    Drive {
        running: true,
        root: t("root"),
        state: t("state"),
        text: t("text"),
        held: n("held").unwrap_or(0),
        readonly: n("readonly") == Some(1),
        copying: (n("copying") == Some(1)).then(|| Copying {
            files: n("copy files").unwrap_or(0),
            bytes: n("copy bytes").unwrap_or(0),
            left: n("copy files left").zip(n("copy bytes left")),
            seconds: n("copy seconds left"),
        }),
        ..Default::default()
    }
}
fn full(root: &str, rel: &str) -> String {
    crate::shell::join(root, rel)
}
/// Mark an item and every folder above it, up to the synced one. What needs
/// attention hides what is merely on its way.
fn mark(m: &mut HashMap<String, (CloudState, String)>, root: &str, rel: &str, s: CloudState, why: &str) {
    let mut at = rel;
    let mut text = why.to_string();
    loop {
        let k = full(root, at).to_lowercase();
        if m.get(&k).is_none_or(|x| x.0 < s) {
            m.insert(k, (s, text));
        }
        text = if s == CloudState::Error {
            "Something inside can't be synced".into()
        } else {
            "Something inside is being synced".into()
        };
        match at.rsplit_once('\\') {
            Some((d, _)) => at = d,
            None => return,
        }
    }
}

/// Keeps SwiftDrive's state up to date, asking for each part only as often as it changes.
#[derive(Default)]
pub struct Follower {
    last: Drive,
    round: u32,
    /// Requests this SwiftDrive does not know.
    old: bool,
}
impl Follower {
    pub fn look(&mut self) -> Option<Drive> {
        let Ok(s) = ask(&["status"]) else {
            self.last = Drive::default();
            self.round = 0;
            return installed().map(|(_, root)| Drive { root, ..Default::default() });
        };
        let (turn, was) = (self.round, std::mem::take(&mut self.last));
        self.round += 1;
        let mut d = parse(&s);
        let many =
            s.lines().find_map(|l| l.strip_prefix("problems\t")).and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
        d.problems = if many == 0 {
            vec![]
        } else if many == was.problems.len() && turn % 5 != 0 {
            was.problems
        } else {
            raw(&["problems"])
                .unwrap_or_default()
                .lines()
                .filter_map(|l| l.split_once('\t'))
                .map(|(p, w)| (p.into(), w.into()))
                .collect()
        };
        d.recent = if turn % 3 != 0 {
            was.recent
        } else {
            raw(&["activity"])
                .unwrap_or_default()
                .lines()
                .take(12)
                .filter_map(|l| {
                    let mut w = l.splitn(3, '\t').skip(1);
                    Some((w.next()?.into(), full(&d.root, w.next()?)))
                })
                .collect()
        };
        for (p, why) in &d.problems {
            mark(&mut d.marks, &d.root, p, CloudState::Error, &format!("Can't be synced: {why}"));
        }
        d.space = was.space;
        if !self.old && turn % 10 == 0 {
            match ask(&["drive"]) {
                Ok(s) => {
                    let n = |k: &str| {
                        s.lines()
                            .find_map(|l| l.split_once('\t').filter(|x| x.0 == k))
                            .and_then(|x| x.1.parse::<u64>().ok())
                    };
                    d.space = n("used").map(|u| (u, n("total").unwrap_or(0)));
                }
                // Built before these were added.
                Err(e) => self.old = e == "unknown request",
            }
        }
        if !self.old
            && d.state == "syncing"
            && let Ok(s) = ask(&["moves"])
        {
            for l in s.lines() {
                let w: Vec<&str> = l.splitn(4, '\t').collect();
                let [way, done, size, rel] = w[..] else { continue };
                let (done, size) = (done.parse::<u64>().unwrap_or(0), size.parse::<u64>().unwrap_or(0));
                let part = if size > 0 {
                    format!(", {}% of {}", (done.min(size)) * 100 / size, crate::engine::format_bytes(size))
                } else {
                    String::new()
                };
                mark(
                    &mut d.marks,
                    &d.root,
                    rel,
                    CloudState::Syncing,
                    &format!("{}{part}", if way == "up" { "Uploading" } else { "Downloading" }),
                );
            }
        }
        self.last = d.clone();
        Some(d)
    }
}

/// Where SwiftDrive is and which folder it syncs, as it registered itself.
fn installed() -> Option<(String, String)> {
    let k = r"Software\Classes\AllFilesystemObjects\shell\SwiftDrive.web";
    let exe = crate::shell::reg_text(&format!(r"{k}\command"), "")?.strip_prefix('"')?.split('"').next()?.to_string();
    let of = crate::shell::reg_text(k, "AppliesTo")?;
    let root = of.split('"').nth(1)?.trim_end_matches('\\').to_string();
    std::path::Path::new(&exe).is_file().then_some((exe, root))
}

pub fn tell(what: Ask) -> Result<(), String> {
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    match what {
        Ask::Start => {
            let (exe, _) = installed().ok_or("SwiftDrive was not found.")?;
            return std::process::Command::new(exe).spawn().map(drop).map_err(|e| e.to_string());
        }
        Ask::Show => {
            // Its window may come to the front, since the user asked for it here.
            let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
            ask(&["show"])
        }
        Ask::Sync => ask(&["sync"]),
        // One that does not know the hours stays paused until told otherwise.
        Ask::Pause(h) => ask(&["pause", &h.to_string()]),
        Ask::Resume => ask(&["resume"]),
        Ask::Confirm => ask(&["confirm"]),
        Ask::Restore => ask(&["restore"]),
    }
    .map(drop)
}

/// A sharing link (`web` false) or the address in OneDrive on the web.
pub fn address(path: &str, web: bool) -> Result<String, String> {
    ask(&[if web { "web" } else { "link" }, path])
        .and_then(|u| if u.starts_with("https://") { Ok(u) } else { Err("No address was returned.".into()) })
}

/// A picture file that shows what is in an online-only file.
pub fn thumbnail(path: &str) -> Result<String, String> {
    ask(&["thumb", path])
}
/// How many bytes of a file on its way down are here, by what SwiftDrive says.
pub fn coming(path: &str) -> Option<u64> {
    down(&ask(&["moves"]).ok()?, path)
}
fn down(moves: &str, path: &str) -> Option<u64> {
    let p = path.to_lowercase();
    moves.lines().find_map(|l| {
        let w: Vec<&str> = l.splitn(4, '\t').collect();
        let [way, done, _, rel] = w[..] else { return None };
        (way == "down" && p.ends_with(&format!("\\{}", rel.to_lowercase()))).then(|| done.parse().ok())?
    })
}
/// Whether the service can be expected to have a picture of this kind of file.
pub fn pictured(ext: &str) -> bool {
    matches!(
        ext,
        ".jpg"
            | ".jpeg"
            | ".png"
            | ".gif"
            | ".bmp"
            | ".tif"
            | ".tiff"
            | ".webp"
            | ".heic"
            | ".heif"
            | ".dng"
            | ".cr2"
            | ".nef"
            | ".arw"
            | ".mp4"
            | ".mov"
            | ".m4v"
            | ".avi"
            | ".mkv"
            | ".wmv"
            | ".pdf"
            | ".docx"
            | ".xlsx"
            | ".pptx"
            | ".doc"
            | ".xls"
            | ".ppt"
    )
}

/// Earlier versions kept by the service: its name for each, time and size.
pub fn versions(path: &str) -> Result<Vec<(String, i64, u64)>, String> {
    let s = match ask(&["versions", path]) {
        Err(e) if e == "unknown request" => return Ok(vec![]),
        r => r?,
    };
    Ok(s.lines()
        .filter_map(|l| {
            let w: Vec<&str> = l.split('\t').collect();
            Some((w.first()?.to_string(), crate::versions::iso_time(w.get(1)?)?, w.get(2)?.parse().ok()?))
        })
        .collect())
}
/// Fetch an earlier version into a file of its own, and say where that is.
pub fn fetch(path: &str, id: &str) -> Result<String, String> {
    ask(&["getversion", path, id])
}
pub fn put_back(path: &str, id: &str) -> Result<(), String> {
    ask(&["restoreversion", path, id]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn status_is_read_and_covers_only_its_folder() {
        let s = parse(
            "state\tsyncing\ntext\tSyncing 3 items\nroot\tD:\\Cloud\nqueued\t0\nheld\t2\nreadonly\t0\ncopying\t1\ncopy files\t3368\ncopy files left\t415077\ncopy bytes\t10\ncopy bytes left\t2048\ncopy seconds left\t107365",
        );
        assert!(s.running && s.held == 2 && !s.readonly);
        assert_eq!(s.lines(), ["Syncing 3 items", "3,368 files sent, 415,077 left (2.00 KB)", "About 30 hours left"]);
        assert!(s.covers("d:\\cloud") && s.covers("D:\\Cloud\\a.txt"));
        assert!(!s.covers("D:\\Clouds\\a.txt") && !Drive::default().covers("C:\\x"));
        // Not counted yet.
        let c = parse("copying\t1\ncopy files\t5\ncopy files left\t?\ncopy bytes left\t?\ncopy seconds left\t?")
            .copying
            .unwrap();
        assert_eq!((c.files, c.left, c.seconds), (5, None, None));
        assert_eq!(parse("copying\t0\ncopy files\t5").copying, None);
        assert_eq!(Drive::default().lines().len(), 1);
    }
    #[test]
    fn marks_reach_the_folders_above() {
        let mut d = Drive { root: "D:\\Cloud".into(), ..Default::default() };
        mark(&mut d.marks, "D:\\Cloud", "A\\B\\bad.txt", CloudState::Error, "why");
        mark(&mut d.marks, "D:\\Cloud", "A\\new.txt", CloudState::Syncing, "Uploading");
        let of = |p: &str| d.mark(p).map(|m| m.0);
        assert_eq!(d.mark("d:\\cloud\\a\\b\\BAD.txt").unwrap().1, "why");
        assert_eq!(of("D:\\Cloud\\A\\B"), Some(CloudState::Error));
        assert_eq!(of("D:\\Cloud\\A"), Some(CloudState::Error));
        assert_eq!(of("D:\\Cloud\\A\\new.txt"), Some(CloudState::Syncing));
        assert_eq!(of("D:\\Cloud"), None);
        assert_eq!(of("D:\\Cloud\\A\\other.txt"), None);
    }
    #[test]
    fn progress_of_one_download() {
        let s = "up\t5\t9\tA\\x.zip\ndown\t70\t90\tA\\X.zip\ndown\t1\t2\tA\\xx.zip";
        assert_eq!(down(s, "D:\\Cloud\\a\\x.zip"), Some(70));
        assert_eq!(down(s, "D:\\Cloud\\x.zip"), None);
        assert_eq!(down("", "D:\\Cloud\\x.zip"), None);
    }
    #[test]
    fn names_that_would_break_a_request_are_refused() {
        assert!(raw(&["web", "a\tb"]).is_err());
    }
}
