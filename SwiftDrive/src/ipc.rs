//! Control of the running program over a named pipe, for the command line, the
//! Explorer menus and file managers. One request per connection: a line of
//! tab-separated words, answered by lines of text. docs/PROTOCOL.md describes it.
use crate::engine::{Cmd, Handle, Shared};
use crate::{auth, data_dir, engine};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::FromRawHandle;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Pipes::*;
use windows_core::PCWSTR;

pub fn pipe() -> String {
    // Tests run their own instance beside a real one.
    format!(
        r"\\.\pipe\SwiftDrive.{}{}",
        std::env::var("USERNAME").unwrap_or_default(),
        std::env::var("SWIFTDRIVE_PIPE").unwrap_or_default()
    )
}

/// Fails if the program is already running.
pub fn serve(h: &Handle) -> Result<(), String> {
    let name = crate::cf::wides(&pipe());
    // The default rights let only this user (and administrators) write to the pipe.
    let make = move |first: bool| unsafe {
        let f = if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { FILE_FLAGS_AND_ATTRIBUTES(0) };
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_DUPLEX | f,
            PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            65536,
            4096,
            0,
            None,
        )
    };
    let p = make(true);
    if p == INVALID_HANDLE_VALUE {
        return Err("SwiftDrive is already running".into());
    }
    let (sh, ask) = (h.shared.clone(), h.asker());
    let mut p0 = p.0 as usize;
    std::thread::spawn(move || {
        loop {
            let p = HANDLE(p0 as _);
            let ok = unsafe { ConnectNamedPipe(p, None) };
            let f = unsafe { File::from_raw_handle(p.0) };
            let connected = match ok {
                Ok(()) => true,
                Err(e) => e.code() == ERROR_PIPE_CONNECTED.to_hresult(),
            };
            loop {
                p0 = make(false).0 as usize;
                if p0 != INVALID_HANDLE_VALUE.0 as usize {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            if !connected {
                continue;
            }
            let (sh, ask) = (sh.clone(), ask.clone());
            std::thread::spawn(move || {
                let mut line = String::new();
                if BufReader::new((&f).take(65536)).read_line(&mut line).is_err() {
                    return;
                }
                let words: Vec<&str> = line.trim_end_matches(['\r', '\n']).split('\t').collect();
                let r = answer(&sh, &ask, &words);
                let _ = (&f).write_all(r.as_bytes());
                let _ = unsafe { FlushFileBuffers(crate::cf::h(&f)) };
            });
        }
    });
    Ok(())
}

pub fn state(sh: &Shared) -> (&'static str, String) {
    let s = sh.status.lock().unwrap();
    let n = s.queued + s.running + sh.hydrator.busy.load(Relaxed);
    if sh.paused.load(Relaxed) {
        ("paused", "Paused".into())
    } else if !s.error.is_empty() {
        ("error", s.error.clone())
    } else if s.held > 0 {
        ("held", "Many items were deleted here. Delete them from OneDrive too?".into())
    } else if !s.ready {
        ("starting", format!("Reading the list of files ({} so far)", s.items))
    } else if n > 0
        && let Some(w) = sh.graph.waiting().filter(|w| *w > 2)
    {
        ("syncing", format!("Microsoft asked to wait {w} s"))
    } else if n > 0 {
        ("syncing", format!("Syncing {n} item{}", if n == 1 { "" } else { "s" }))
    } else if !s.problems.is_empty() {
        (
            "problems",
            format!("{} item{} can't be synced", s.problems.len(), if s.problems.len() == 1 { "" } else { "s" }),
        )
    } else if sh.cfg.readonly {
        ("ok", "Up to date (read-only mode)".into())
    } else if let Some(o) = &sh.cfg.only {
        ("ok", format!("Up to date (uploading only from {o})"))
    } else {
        ("ok", "Up to date".into())
    }
}

pub fn answer(sh: &Arc<Shared>, ask: &dyn Fn(Cmd) -> String, w: &[&str]) -> String {
    let one = |r: Result<String, String>| match r {
        Ok(s) => format!("ok\t{s}\n"),
        Err(e) => format!("error\t{e}\n"),
    };
    let find = || match w.get(1) {
        Some(p) => match ask(Cmd::Find(p.into())) {
            s if s.is_empty() => Err("This item is not in OneDrive yet".to_owned()),
            s => Ok(s),
        },
        None => Err("which file?".into()),
    };
    let e = |e: crate::graph::Error| e.to_string();
    match w[0] {
        "status" => {
            let (k, text) = state(sh);
            let copy = sh.copy.view(&sh.graph).map_or(String::new(), |v| {
                let (f, b) = v.left.map_or(("?".into(), "?".into()), |l| (l.0.to_string(), l.1.to_string()));
                format!("copying\t{}\ncopy files\t{}\ncopy files left\t{f}\ncopy bytes\t{}\ncopy bytes left\t{b}\ncopy speed\t{:.0}\ncopy files a second\t{:.1}\ncopy seconds\t{}\ncopy seconds left\t{}\ncopy freed\t{}\n",
                    v.active as u8, v.files, v.bytes, v.speed, v.rate, v.seconds, v.seconds_left.map_or("?".into(), |s| s.to_string()), v.freed)
            });
            let s = sh.status.lock().unwrap();
            let clean = |t: &str| t.replace(['\t', '\n', '\r'], " ");
            format!(
                "ok\nstate\t{k}\ntext\t{}\nroot\t{}\nqueued\t{}\nrunning\t{}\ndownloads\t{}\nheld\t{}\nproblems\t{}\nup\t{}\ndown\t{}\nreadonly\t{}\n{copy}",
                clean(&text),
                sh.cfg.root.display(),
                s.queued,
                s.running,
                sh.hydrator.busy.load(Relaxed),
                s.held,
                s.problems.len(),
                sh.graph.up.load(Relaxed),
                sh.graph.down.load(Relaxed),
                sh.cfg.readonly as u8
            )
        }
        "activity" => sh
            .status
            .lock()
            .unwrap()
            .activity
            .iter()
            .map(|(t, what, rel)| format!("{}\t{what}\t{rel}\n", crate::time::to_iso(*t)))
            .collect(),
        "problems" => sh.status.lock().unwrap().problems.iter().map(|(rel, why)| format!("{rel}\t{why}\n")).collect(),
        "link" if sh.cfg.readonly => one(Err("Sharing is off in read-only mode".into())),
        "link" => one(find().and_then(|id| sh.graph.share(&id).map_err(e))),
        // The top folder is the drive itself.
        "web"
            if w.get(1).is_some_and(|p| {
                std::path::Path::new(&p.to_lowercase())
                    == std::path::Path::new(&sh.cfg.root.to_string_lossy().to_lowercase())
            }) =>
        {
            one(Ok(crate::graph::HOME.into()))
        }
        "web" => {
            one(find().and_then(|id| sh.graph.item(&id).map_err(e)).map(|r| crate::graph::page(&r.web_url).to_owned()))
        }
        "thumb" => one(find().and_then(|id| thumb(sh, &id))),
        "drive" => match crate::popup::storage(&sh.graph) {
            Some((used, total, owner)) => {
                format!("ok\nused\t{used}\ntotal\t{total}\nowner\t{}\n", owner.replace(['\t', '\n', '\r'], " "))
            }
            None => one(Err("not known yet".into())),
        },
        "moves" => {
            let m = sh.graph.moves.lock().unwrap().clone();
            let rows: String = m
                .iter()
                .filter(|m| !m.rel.is_empty())
                .map(|m| {
                    format!("{}\t{}\t{}\t{}\n", if m.up { "up" } else { "down" }, m.done.load(Relaxed), m.size, m.rel)
                })
                .collect();
            format!("ok\n{rows}")
        }
        "versions" => match find().and_then(|id| sh.graph.versions(&id).map_err(e)) {
            Ok(v) => format!(
                "ok\n{}",
                v.iter().map(|(id, t, n)| format!("{id}\t{}\t{n}\n", crate::time::to_iso(*t))).collect::<String>()
            ),
            Err(e) => one(Err(e)),
        },
        "getversion" => one(find().and_then(|id| get_version(sh, &id, w[1], w.get(2).ok_or("which version?")?))),
        "restoreversion" => one(w.get(2).ok_or("which version?".to_owned()).and_then(|v| {
            // The engine decides, as for every change to the cloud.
            let id = ask(Cmd::Change(w[1].into()));
            if let Some(why) = id.strip_prefix("no\t") {
                return Err(why.into());
            }
            sh.graph.restore_version(&id, v).map_err(e)?;
            // Fetch it now rather than at the next question.
            Ok(ask(Cmd::Sync))
        })),
        "pause" | "resume" => {
            let hours = match w.get(1).map(|h| h.parse::<u64>()) {
                None => 0,
                Some(Ok(h)) if w[0] == "pause" && (1..=168).contains(&h) => h,
                _ => return one(Err("for how many hours, 1 to 168?".into())),
            };
            sh.pause(w[0] == "pause");
            crate::tray::pause_ends(hours);
            one(Ok(String::new()))
        }
        "sync" => one(Ok(ask(Cmd::Sync))),
        "confirm" => one(Ok(ask(Cmd::ConfirmDeletes))),
        "restore" => one(Ok(ask(Cmd::RestoreDeletes))),
        "show" => {
            crate::tray::show();
            one(Ok(String::new()))
        }
        "quit" => {
            crate::tray::quit();
            one(Ok(String::new()))
        }
        _ => one(Err("unknown request".into())),
    }
}

/// Fetch an earlier version into a file of its own; its path. Kept for a day.
fn get_version(sh: &Shared, id: &str, path: &str, version: &str) -> Result<String, String> {
    use crate::graph::Error;
    let all = data_dir().join("versions");
    let io = |e: std::io::Error| e.to_string();
    for d in std::fs::read_dir(&all).into_iter().flatten().flatten() {
        let old = d.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if old.is_some_and(|t| t.as_secs() > 86400) {
            let _ = std::fs::remove_dir_all(d.path());
        }
    }
    let size = sh
        .graph
        .versions(id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|v| v.0 == version)
        .ok_or("There is no such version")?
        .2;
    let key: String =
        crate::hash::of(format!("{id}|{version}").as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    let name = std::path::Path::new(path).file_name().ok_or("which file?")?;
    let (dir, to) = (all.join(&key), all.join(&key).join(name));
    if std::fs::metadata(&to).is_ok_and(|m| m.len() as i64 == size) {
        return Ok(to.to_string_lossy().into());
    }
    std::fs::create_dir_all(&dir).map_err(io)?;
    // Two requests at once must not write to one file.
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let part = dir.join(format!("{}.part", N.fetch_add(1, Relaxed)));
    let r = (|| {
        let mut f = File::create(&part).map_err(io)?;
        if size > 0 {
            let url = sh.graph.version_url(id, version).map_err(|e| e.to_string())?;
            sh.graph
                .read_range(&url, 0, size, size, 1 << 20, &mut |_, b| {
                    f.write_all(b).map_err(|e| Error::Local(e.to_string()))
                })
                .map_err(|e| e.to_string())?;
        }
        drop(f);
        std::fs::rename(&part, &to).map_err(io)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    r.map(|_| to.to_string_lossy().into())
}

/// A picture of an online-only file, without downloading the file.
fn thumb(sh: &Shared, id: &str) -> Result<String, String> {
    let dir = data_dir().join("thumbs");
    let key: String = crate::hash::of(id.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    let p = dir.join(format!("{key}.jpg"));
    let old = std::fs::metadata(&p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    if old.is_none_or(|t| t.as_secs() > 86400) {
        let d = sh.graph.thumbnail(id).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        std::fs::write(&p, d).map_err(|e| e.to_string())?;
    }
    Ok(p.to_string_lossy().into())
}

pub fn request(words: &[&str]) -> Result<String, String> {
    let gone = |e: std::io::Error| {
        if matches!(e.raw_os_error(), Some(2)) { "SwiftDrive is not running".into() } else { e.to_string() }
    };
    let mut f = loop {
        match std::fs::OpenOptions::new().read(true).write(true).security_qos_flags(1 << 16).open(pipe()) {
            Err(e) if e.raw_os_error() == Some(231) => std::thread::sleep(std::time::Duration::from_millis(20)),
            r => break r.map_err(gone)?,
        }
    };
    f.write_all(format!("{}\n", words.join("\t")).as_bytes()).map_err(gone)?;
    let mut b = Vec::new();
    let mut c = [0; 65536];
    // The far end closing the pipe is the end of the answer.
    while let Ok(n) = f.read(&mut c)
        && n > 0
    {
        b.extend(&c[..n]);
    }
    Ok(String::from_utf8_lossy(&b).into_owned())
}

// ---------------------------------------------------------------- settings

pub fn settings() -> BTreeMap<String, String> {
    let t = std::fs::read_to_string(data_dir().join("settings.txt")).unwrap_or_default();
    t.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim().into(), v.trim().into())).collect()
}
pub fn set(k: &str, v: &str) -> std::io::Result<()> {
    let mut m = settings();
    m.insert(k.into(), v.into());
    std::fs::write(data_dir().join("settings.txt"), m.iter().map(|(k, v)| format!("{k}={v}\n")).collect::<String>())
}
fn unset(k: &str) -> std::io::Result<()> {
    let mut m = settings();
    m.remove(k);
    std::fs::write(data_dir().join("settings.txt"), m.iter().map(|(k, v)| format!("{k}={v}\n")).collect::<String>())
}
pub fn config() -> engine::Config {
    let s = settings();
    let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default());
    let mut c = engine::Config::new(s.get("root").map(PathBuf::from).unwrap_or(home.join("SwiftDrive")));
    let n = |k: &str| s.get(k).and_then(|v| v.parse::<u64>().ok());
    if let Some(v) = n("poll") {
        c.poll = std::time::Duration::from_secs(v.max(1))
    }
    if let Some(v) = n("mass_delete") {
        c.mass_delete = v as usize
    }
    if let Some(v) = n("workers") {
        c.workers = v.clamp(1, 64) as usize
    }
    c.readonly = s.get("writes").map(String::as_str) != Some("on");
    // A limit that makes no sense allows nothing.
    c.only = s.get("only").map(|o| o.trim_matches('\\').to_owned());
    c
}

// ---------------------------------------------------------------- commands

const HELP: &str = "sdctl <command>
  login <client-id>   sign in with your own app registration (see README)
  logout              forget the sign-in
  root <folder>       choose the synced folder (before the first start)
  only <folder>|off   with writes on: change OneDrive only inside this folder
  writes on|off       allow changes to OneDrive (off after installation)
  register            show the folder in Explorer, with its menu entries
  unregister          undo that; files stay
  check <folder>      compare a folder with the cloud: reads names only, changes nothing
  takeover <folder>   use a folder another sync program has let go of, where it is
  release <folder>    stop syncing a folder that is no longer used: its online-only files go
  autostart on|off    start with Windows
  status | activity | problems
  pause | resume | sync | quit
  show                open the window above the tray icon
  confirm             yes, delete the held items from OneDrive
  restore             no, bring the deleted items back
  keep <path>         always keep on this device
  free <path>         free up space
  link <path>         make a link anyone can view, and print it
  web <path>          print the address in OneDrive on the web";

pub fn cli(a: &[String]) -> i32 {
    let arg = |i: usize| a.get(i).map(String::as_str).unwrap_or("");
    let full = |p: &str| std::path::absolute(p).map(|p| p.to_string_lossy().into_owned()).unwrap_or(p.into());
    let on = || match arg(1) {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err("on or off?".to_owned()),
    };
    let s = |e: std::io::Error| e.to_string();
    let r: Result<String, String> = match arg(0) {
        "login" if a.len() == 2 => auth::login(arg(1)).map(|_| "Signed in.".into()).map_err(|e| e.to_string()),
        "logout" => {
            auth::logout();
            Ok("Signed out.".into())
        }
        "root" if a.len() == 2 => set("root", &full(arg(1))).map(|_| "Set.".into()).map_err(s),
        "writes" => on()
            .and_then(|v| set("writes", if v { "on" } else { "off" }).map_err(s))
            .map(|_| "Set. Restart SwiftDrive to apply.".into()),
        "only" if arg(1) == "off" && a.len() == 2 => {
            unset("only").map(|_| "No limit any more. Restart SwiftDrive to apply.".into()).map_err(s)
        }
        "only" if a.len() == 2 => {
            let (root, p) = (config().root.to_string_lossy().into_owned(), full(arg(1)));
            match p.get(root.len()..) {
                Some(rel) if rel.len() > 1 && crate::rules::within(&p, &root) => set("only", &rel[1..])
                    .map(|_| format!("Only {} may be uploaded. Restart SwiftDrive to apply.", &rel[1..]))
                    .map_err(s),
                _ => Err(format!("not a folder inside {root}")),
            }
        }
        "register" => crate::shell::register(&config().root).map(|_| "Registered.".into()),
        "unregister" => crate::shell::unregister(&config().root).map(|_| "Unregistered.".into()),
        "check" if a.len() == 2 => crate::db::Db::open(&data_dir().join("sync.db"))
            .map_err(|e| e.to_string())
            .and_then(|d| {
                if d.meta("ready").is_some() {
                    crate::takeover::check(full(arg(1)).as_ref(), &d)
                } else {
                    Err("the list of the cloud is not complete yet".into())
                }
            })
            .map(|r| r.text()),
        "takeover" if a.len() == 2 => crate::takeover::takeover(full(arg(1)).as_ref()),
        "release" if a.len() == 2 => {
            let p = PathBuf::from(full(arg(1)));
            let now = config().root.to_string_lossy().to_lowercase();
            if p.to_string_lossy().to_lowercase() == now {
                Err("This is the folder in use".into())
            } else if crate::cf::provider(&p).as_deref() != Some("SwiftDrive") {
                Err("SwiftDrive does not sync this folder".into())
            } else {
                let _ = crate::shell::unregister(&p);
                match crate::cf::provider(&p) {
                    Some(_) => crate::cf::unregister(&p).map_err(s),
                    None => Ok(()),
                }
                .map(|_| "Released. Files that were downloaded are ordinary files now.".into())
            }
        }
        "autostart" => on().and_then(crate::shell::autostart).map(|_| "Set.".into()),
        "keep" | "free" if a.len() == 2 => {
            crate::cf::set_pin(full(arg(1)).as_ref(), arg(0) == "keep", true).map(|_| "Done.".into()).map_err(s)
        }
        "link" | "web" | "thumb" if a.len() == 2 => request(&[arg(0), &full(arg(1))]),
        "status" | "activity" | "problems" | "pause" | "resume" | "sync" | "show" | "quit" | "confirm" | "restore" => {
            request(&[arg(0)])
        }
        _ => Err(HELP.into()),
    };
    match r {
        Ok(t) => {
            print!("{}{}", t, if t.ends_with('\n') { "" } else { "\n" });
            t.starts_with("error") as i32
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// `link <path>` and `web <path>` from an Explorer menu.
pub fn verb(a: &[String]) {
    let (Some(what), Some(path)) = (a.first(), a.get(1)) else { return };
    match request(&[what, path]) {
        Ok(t) if t.starts_with("ok\t") => {
            let url = t[3..].trim();
            if !url.starts_with("https://") {
            } else if what == "web" {
                crate::shell::open(url);
            } else if crate::shell::copy(url) {
                crate::tray::message("The link is on the clipboard. Anyone who has it can view the item.");
            }
        }
        Ok(t) => crate::tray::message(t.trim_start_matches("error\t").trim()),
        Err(e) => crate::tray::message(&e),
    }
}
