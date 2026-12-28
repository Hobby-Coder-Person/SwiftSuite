//! Taking over a folder another sync program used, where it is.
//!
//! When a program lets go of its folder, Windows makes every file that has content an ordinary
//! file and removes the online-only ones. From there the engine does what it always does with
//! files it finds: the same content is linked, other content is kept beside the cloud's, and what
//! the cloud lacks is uploaded. Nothing here deletes a file.
use crate::db::{Db, ROOT};
use crate::{cf, engine, rules};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

#[derive(Default, Debug)]
pub struct Report {
    pub files: u64,
    /// Same name and size as in the cloud. Whether the content is the same shows when it is read.
    pub alike: u64,
    pub alike_bytes: i64,
    /// Same name, other size: both will be kept.
    pub differ: Vec<String>,
    /// Of `alike`: without content on this PC.
    pub online: u64,
    /// Not in the cloud.
    pub only: u64,
    pub only_bytes: i64,
    /// Places with the most of them: files, bytes.
    pub places: BTreeMap<String, (u64, i64)>,
    /// Online-only here and not in the cloud: gone once the other program lets go.
    pub lost: Vec<String>,
    /// Files that cannot be synced, and why.
    pub refused: Vec<(String, &'static str)>,
    /// Names that are never synced, such as *.tmp.
    pub ignored: u64,
    pub unreadable: Vec<String>,
    /// Still linked to a sync program.
    pub linked: u64,
    /// In the cloud and not here.
    pub absent: u64,
}

/// Compare a folder with the list of the cloud in `db`. Reads names and attributes, no content.
pub fn check(folder: &Path, db: &Db) -> Result<Report, String> {
    let e = |e: rusqlite::Error| e.to_string();
    cf::expose_placeholders();
    let mut r = Report::default();
    let mut found = 0u64;
    let mut buf = Vec::new();
    let mut todo = vec![(Some(ROOT), String::new())];
    while let Some((rid, rel)) = todo.pop() {
        let mut kids: HashMap<String, crate::db::Item> = match rid {
            Some(x) => db.children(x).map_err(e)?.into_iter().map(|i| (i.name.to_lowercase(), i)).collect(),
            None => HashMap::new(),
        };
        let mut here = Vec::new();
        if let Err(x) = cf::list(&folder.join(&rel), &mut buf, |s| here.push(s)) {
            if rel.is_empty() {
                return Err(format!("{}: {x}", folder.display()));
            }
            r.unreadable.push(rel);
            continue;
        }
        for s in here {
            let p = if rel.is_empty() { s.name.clone() } else { format!("{rel}\\{}", s.name) };
            if s.cloud() {
                r.linked += 1
            }
            let known = kids.remove(&s.name.to_lowercase()).filter(|k| k.dir == s.dir());
            let why = if s.link() {
                Some("is a link, and links can't be synced")
            } else if let Some(w) = rules::invalid(&s.name) {
                Some(w)
            } else if p.chars().count() > rules::MAX_PATH {
                Some("has a path that is too long")
            } else if !s.dir() && s.size > rules::MAX_FILE {
                Some("is too large")
            } else {
                None
            };
            if s.dir() {
                if rules::ignored(&s.name) {
                    r.ignored += 1;
                    continue;
                }
                if let Some(w) = why {
                    r.refused.push((p, w));
                    continue;
                }
                todo.push((known.map(|k| k.rid), p));
                continue;
            }
            r.files += 1;
            let away = s.attrs & cf::RECALL != 0;
            if let Some(k) = known {
                found += 1;
                if away {
                    r.online += 1
                }
                if k.size == s.size {
                    r.alike += 1;
                    if !away {
                        r.alike_bytes += s.size
                    }
                } else {
                    r.differ.push(p)
                }
                continue;
            }
            if away {
                r.lost.push(p);
                continue;
            }
            if rules::ignored(&s.name) {
                r.ignored += 1;
                continue;
            }
            if let Some(w) = why {
                r.refused.push((p, w));
                continue;
            }
            r.only += 1;
            r.only_bytes += s.size;
            let place: Vec<&str> = p.split('\\').collect();
            let at = r.places.entry(place[..place.len().saturating_sub(1).min(2)].join("\\")).or_default();
            *at = (at.0 + 1, at.1 + s.size);
        }
    }
    let all: i64 = db.c.query_row("SELECT count(*) FROM items WHERE dir=0", [], |x| x.get(0)).map_err(e)?;
    r.absent = all as u64 - found;
    Ok(r)
}

impl Report {
    /// Why the takeover must not begin.
    pub fn blockers(&self) -> Vec<String> {
        let mut v = Vec::new();
        if self.linked > 0 {
            v.push(format!("{} items still belong to another sync program", self.linked))
        }
        if !self.lost.is_empty() {
            v.push(format!("{} online-only files are not in the cloud list", self.lost.len()))
        }
        v
    }
    pub fn text(&self) -> String {
        use crate::popup::{count, size};
        use std::fmt::Write;
        let n = |x: u64| count(x as i64);
        let mut t = String::new();
        let _ = writeln!(t, "{} files in the folder", n(self.files));
        let _ = writeln!(
            t,
            "{} are in the cloud with the same size ({} online-only; {} to compare)",
            n(self.alike),
            n(self.online),
            size(self.alike_bytes)
        );
        let _ = writeln!(
            t,
            "{} are in the cloud with another size: both versions will be kept",
            n(self.differ.len() as u64)
        );
        let _ = writeln!(t, "{} are only here ({}) and will be uploaded", n(self.only), size(self.only_bytes));
        let mut p: Vec<_> = self.places.iter().collect();
        p.sort_by_key(|x| std::cmp::Reverse(x.1.0));
        for (k, (c, b)) in p.iter().take(12) {
            let _ = writeln!(t, "    {:>9}  {:>9}  {}", n(*c), size(*b), if k.is_empty() { "(top folder)" } else { k });
        }
        let _ = writeln!(t, "{} in the cloud are missing here and will appear as online-only", n(self.absent));
        let _ = writeln!(t, "{} temporary or system files stay here and are not uploaded", n(self.ignored));
        let some = |t: &mut String, what: &str, v: Vec<String>| {
            let _ = writeln!(t, "{} {what}", n(v.len() as u64));
            for x in v.iter().take(10) {
                let _ = writeln!(t, "    {x}");
            }
        };
        some(
            &mut t,
            "cannot be synced and stay only here",
            self.refused.iter().map(|(p, w)| format!("{p}: {w}")).collect(),
        );
        some(&mut t, "folders could not be read", self.unreadable.clone());
        some(&mut t, "online-only files are NOT in the cloud list and would be lost", self.lost.clone());
        let b = self.blockers();
        let _ = writeln!(
            t,
            "{}",
            if b.is_empty() { "Ready for a takeover.".into() } else { format!("Not ready: {}.", b.join("; ")) }
        );
        t
    }
}

/// A database for `folder` that knows the cloud from `old` and nothing about the disk yet.
/// `new` must not exist.
pub fn seed(old: &Path, new: &Path, folder: &Path) -> Result<(), String> {
    let e = |e: rusqlite::Error| e.to_string();
    if new.exists() {
        return Err(format!("{} already exists", new.display()));
    }
    let from = Db::open(old).map_err(e)?;
    if from.meta("ready").is_none() {
        return Err("the list of the cloud is not complete yet".into());
    }
    from.c.execute("VACUUM INTO ?", [new.to_string_lossy()]).map_err(e)?;
    let make = || -> rusqlite::Result<()> {
        let db = Db::open(new)?;
        db.c.execute_batch("BEGIN")?;
        db.c.execute("UPDATE items SET state=0, fid=0 WHERE rid<>?", [ROOT])?;
        db.c.execute("DELETE FROM uploads", [])?;
        db.set_meta("root_path", &folder.to_string_lossy().to_lowercase())?;
        db.c.execute_batch("COMMIT")?;
        db.c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
    };
    make().map_err(|x| {
        let _ = std::fs::remove_file(new);
        e(x)
    })
}

fn real(p: &Path) -> Result<std::path::PathBuf, String> {
    let r = std::fs::canonicalize(p).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(r.to_string_lossy().trim_start_matches(r"\\?\").into())
}

/// Make SwiftDrive use `folder` from its next start on, in read-only mode.
pub fn takeover(folder: &Path) -> Result<String, String> {
    use crate::ipc;
    if ipc::request(&["status"]).is_ok() {
        return Err("Quit SwiftDrive first: sdctl quit".into());
    }
    let (folder, old) = (real(folder)?, real(&ipc::config().root)?);
    let low = |p: &Path| format!("{}\\", p.to_string_lossy().to_lowercase().trim_end_matches('\\'));
    if low(&folder).starts_with(&low(&old)) || low(&old).starts_with(&low(&folder)) {
        return Err("The two folders must not be the same or inside each other".into());
    }
    if let Some(p) = cf::provider(&folder) {
        return Err(format!("{} still belongs to {p}. Unlink it there first.", folder.display()));
    }
    let file = crate::data_dir().join("sync.db");
    let (new, kept) = (file.with_file_name("sync.new.db"), file.with_file_name("sync.before-takeover.db"));
    if kept.exists() {
        return Err(format!("{} is in the way: there was a takeover before", kept.display()));
    }
    // Changes in the present folder that were never sent would be forgotten.
    cf::expose_placeholders();
    let d = engine::scan(&old, &file, &[String::new()])?;
    if !d.is_empty() {
        return Err(format!("{} items in {} are not in sync yet, such as {}", d.len(), old.display(), d[0]));
    }
    let r = check(&folder, &Db::open(&file).map_err(|e| e.to_string())?)?;
    let b = r.blockers();
    if !b.is_empty() {
        return Err(b.join("; "));
    }
    let io = |e: std::io::Error| e.to_string();
    // Left from a try that did not get to the end.
    if new.exists() {
        std::fs::remove_file(&new).map_err(io)?
    }
    seed(&file, &new, &folder)?;
    // From here each step can be repeated. Read-only comes first, the folder last.
    ipc::set("writes", "off").map_err(io)?;
    let _ = Db::open(&file).and_then(|d| d.c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())));
    std::fs::rename(&file, &kept).map_err(io)?;
    if let Err(e) = std::fs::rename(&new, &file).and_then(|_| ipc::set("root", &folder.to_string_lossy())) {
        let _ = std::fs::rename(&kept, &file);
        return Err(e.to_string());
    }
    Ok(format!(
        "{}\nSwiftDrive will use {} from its next start, in read-only mode.\nThe old folder {} is no longer synced; run: sdctl release {}",
        r.text(),
        folder.display(),
        old.display(),
        old.display()
    ))
}
