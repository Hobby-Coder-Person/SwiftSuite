pub mod auth;
pub mod cf;
pub mod copy;
pub mod db;
pub mod engine;
pub mod graph;
pub mod hash;
pub mod hydrate;
pub mod ipc;
pub mod mock;
pub mod popup;
pub mod rules;
pub mod shell;
pub mod takeover;
pub mod time;
pub mod tray;
pub mod watch;

pub fn log(s: impl AsRef<str>) {
    use std::io::Write;
    static LOG: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);
    let mut g = LOG.lock().unwrap();
    if g.is_none() {
        let p = data_dir().join("swiftdrive.log");
        if std::fs::metadata(&p).is_ok_and(|m| m.len() > 4 << 20) {
            let _ = std::fs::rename(&p, p.with_extension("old.log"));
        }
        *g = std::fs::OpenOptions::new().create(true).append(true).open(p).ok();
    }
    let line = format!("{} {}\n", time::to_iso(time::now()), s.as_ref());
    // Hundreds of thousands of uploads must not fill the disk with words.
    if g.as_ref().is_some_and(|f| f.metadata().is_ok_and(|m| m.len() > 32 << 20)) {
        *g = None;
        let p = data_dir().join("swiftdrive.log");
        let _ = std::fs::rename(&p, p.with_extension("old.log"));
        *g = std::fs::OpenOptions::new().create(true).append(true).open(p).ok();
    }
    if let Some(f) = g.as_mut() {
        let _ = f.write_all(line.as_bytes());
    }
    if std::env::var_os("SWIFTDRIVE_LOG").is_some() {
        eprint!("{line}");
    }
}

/// Settings, database, log. `SWIFTDRIVE_DATA` moves it (used by the tests).
pub fn data_dir() -> std::path::PathBuf {
    let p = std::env::var_os("SWIFTDRIVE_DATA").map(Into::into).unwrap_or_else(|| {
        std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("SwiftDrive")
    });
    let _ = std::fs::create_dir_all(&p);
    p
}

/// Every decision, for hunting bugs: set `SWIFTDRIVE_TRACE`.
pub fn trace(s: impl FnOnce() -> String) {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("SWIFTDRIVE_TRACE").is_some());
    if *ON {
        log(format!("    . {}", s()))
    }
}
