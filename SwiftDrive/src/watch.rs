//! Tells the engine which paths below the sync root changed.
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use windows::Win32::Storage::FileSystem::*;

/// Calls `f` with changed paths, or with nothing when Windows lost track and a scan is needed.
/// Runs until the folder goes away.
pub fn run(root: &Path, ready: impl FnOnce(), mut f: impl FnMut(Option<Vec<String>>)) -> std::io::Result<()> {
    let d = std::fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY.0)
        .share_mode(7)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(root)?;
    let what = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_ATTRIBUTES
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_LAST_WRITE
        | FILE_NOTIFY_CHANGE_CREATION;
    let mut b = vec![0u32; 512 << 10];
    let mut ready = Some(ready);
    loop {
        let mut n = 0;
        if let Some(r) = ready.take() {
            // The kernel starts recording at the first call; a zero-length wait is not
            // possible, so the caller scans after a moment. Scan and events may overlap.
            std::thread::scope(|s| {
                let h = crate::cf::h(&d).0 as usize;
                let (b, n) = (&mut b, &mut n);
                let t = s.spawn(move || unsafe {
                    ReadDirectoryChangesW(
                        windows::Win32::Foundation::HANDLE(h as _),
                        b.as_mut_ptr() as _,
                        2 << 20,
                        true,
                        what,
                        Some(n),
                        None,
                        None,
                    )
                });
                std::thread::sleep(std::time::Duration::from_millis(50));
                r();
                t.join().unwrap()
            })
            .map_err(std::io::Error::other)?;
        } else {
            unsafe {
                ReadDirectoryChangesW(
                    crate::cf::h(&d),
                    b.as_mut_ptr() as _,
                    2 << 20,
                    true,
                    what,
                    Some(&mut n),
                    None,
                    None,
                )
            }
            .map_err(std::io::Error::other)?;
        }
        if n == 0 {
            f(None);
            continue;
        }
        let mut v: Vec<String> = Vec::new();
        let mut at = b.as_ptr() as *const u8;
        loop {
            let e = unsafe { &*(at as *const FILE_NOTIFY_INFORMATION) };
            let s = String::from_utf16_lossy(unsafe {
                std::slice::from_raw_parts(e.FileName.as_ptr(), e.FileNameLength as usize / 2)
            });
            if v.last() != Some(&s) {
                v.push(s)
            }
            if e.NextEntryOffset == 0 {
                break;
            }
            at = unsafe { at.add(e.NextEntryOffset as usize) };
        }
        f(Some(v));
    }
}
