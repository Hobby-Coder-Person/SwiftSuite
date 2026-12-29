//! Cloud-file (OneDrive and other sync providers) state, derived from directory
//! enumeration data alone: no per-file open, no shell property query.
use crate::files::Live;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_IO_PENDING, ERROR_NOT_A_CLOUD_FILE, WAIT_TIMEOUT};
use windows::Win32::Storage::CloudFilters::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows_core::{PCWSTR, Result};

pub const ATTR_OFFLINE: u32 = 0x1000;
pub const ATTR_PINNED: u32 = 0x0008_0000;
pub const ATTR_UNPINNED: u32 = 0x0010_0000;
pub const ATTR_RECALL_ON_OPEN: u32 = 0x0004_0000;
pub const ATTR_RECALL_ON_DATA: u32 = 0x0040_0000;
const TAG_CLOUD: u32 = 0x9000_001A;
const TAG_CLOUD_MASK: u32 = 0x0000_F000;

#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub enum CloudState {
    /// Not managed by a sync provider.
    None,
    /// "Always available on this device" (solid green tick).
    AlwaysAvailable,
    /// "Available on this device" (outlined green tick).
    Available,
    /// "Available when online" (blue cloud).
    OnlineOnly,
    /// Local change not uploaded yet, or not adopted by the provider yet.
    Pending,
    /// The provider was told to skip this file.
    Excluded,
    /// On its way, and refused or failed: known only from the provider itself.
    Syncing,
    Error,
}

impl CloudState {
    pub fn label(self) -> &'static str {
        match self {
            CloudState::None => "",
            CloudState::AlwaysAvailable => "Always available on this device",
            CloudState::Available => "Available on this device",
            CloudState::OnlineOnly => "Available when online",
            CloudState::Pending => "Sync pending",
            CloudState::Excluded => "Excluded from sync",
            CloudState::Syncing => "Syncing",
            CloudState::Error => "Can't be synced",
        }
    }
}

pub fn is_cloud_tag(tag: u32) -> bool {
    tag & !TAG_CLOUD_MASK == TAG_CLOUD
}

/// `in_sync_root` says whether the containing folder belongs to a sync root.
///
/// The same inputs Explorer uses (attributes plus reparse tag); see docs/FINDINGS.md.
pub fn state(attrs: u32, tag: u32, in_sync_root: bool) -> CloudState {
    if !is_cloud_tag(tag) && !in_sync_root {
        return CloudState::None;
    }
    if attrs & ATTR_PINNED != 0 && attrs & ATTR_UNPINNED != 0 {
        return CloudState::Excluded;
    }
    if !is_cloud_tag(tag) {
        return CloudState::Pending;
    }
    let ps = unsafe { CfGetPlaceholderStateFromAttributeTag(attrs, tag) }.0;
    if ps & CF_PLACEHOLDER_STATE_IN_SYNC.0 == 0 {
        CloudState::Pending
    } else if ps & CF_PLACEHOLDER_STATE_PARTIAL.0 != 0 {
        // For a folder this means something inside is online-only.
        CloudState::OnlineOnly
    } else if attrs & ATTR_PINNED != 0 {
        CloudState::AlwaysAvailable
    } else {
        CloudState::Available
    }
}

/// Synced folders whose content is partly online carry the same attributes and
/// tag as fully local ones, so only the shell can tell them apart. Callers ask
/// `folder_state` for these, off the UI thread and only for visible rows.
pub fn needs_shell(attrs: u32, tag: u32) -> bool {
    attrs & crate::engine::ATTR_DIR != 0 && is_cloud_tag(tag)
}

/// System.StorageProviderState for one path.
pub fn folder_state(path: &str) -> CloudState {
    use windows::Win32::UI::Shell::IShellItem2;
    use windows_core::{GUID, Interface};
    let key = windows::Win32::Foundation::PROPERTYKEY {
        fmtid: GUID::from_u128(0xe77e90df_6271_4f5b_834f_2dd1f245dda4),
        pid: 3,
    };
    let v = crate::shell::item_from_path(path)
        .and_then(|i| i.cast::<IShellItem2>())
        .and_then(|i| unsafe { i.GetUInt32(&key) });
    match v {
        Ok(1) => CloudState::OnlineOnly,
        Ok(2) => CloudState::Available,
        Ok(3) => CloudState::AlwaysAvailable,
        Ok(9) => CloudState::Excluded,
        Ok(4..=8 | 10) => CloudState::Pending,
        _ => CloudState::None,
    }
}

/// "Always keep on this device" (true) / "Free up space" (false).
pub fn set_pinned(path: &str, keep: bool) -> windows_core::Result<()> {
    let w: Vec<u16> = crate::engine::extended(path);
    unsafe {
        let h = CreateFileW(
            PCWSTR(w.as_ptr()),
            (FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )?;
        let st = if keep { CF_PIN_STATE_PINNED } else { CF_PIN_STATE_UNPINNED };
        let r = CfSetPinState(h, st, CF_SET_PIN_FLAG_RECURSE, None);
        let _ = windows::Win32::Foundation::CloseHandle(h);
        r
    }
}

/// Is this folder inside a registered sync root?
pub fn in_sync_root(path: &str) -> bool {
    let w = crate::engine::wide(path);
    let mut info = CF_SYNC_ROOT_BASIC_INFO::default();
    unsafe {
        CfGetSyncRootInfoByPath(
            PCWSTR(w.as_ptr()),
            CF_SYNC_ROOT_INFO_BASIC,
            &mut info as *mut _ as _,
            std::mem::size_of_val(&info) as u32,
            None,
        )
        .is_ok()
    }
}

/// The size of a file that opening would first download. Asks without opening it.
fn online(path: &str) -> Option<u64> {
    use std::os::windows::fs::MetadataExt;
    let m = std::fs::symlink_metadata(crate::files::long(path)).ok()?;
    (m.is_file() && m.file_attributes() & (ATTR_RECALL_ON_DATA | ATTR_RECALL_ON_OPEN) != 0).then_some(m.len())
}
/// How much of a file is on the disk.
fn arrived(path: &str) -> u64 {
    let w = crate::engine::extended(path);
    let mut high = 0;
    let low = unsafe { GetCompressedFileSizeW(PCWSTR(w.as_ptr()), Some(&mut high)) };
    if low == INVALID_FILE_SIZE { 0 } else { (high as u64) << 32 | low as u64 }
}

/// Have the whole file here before it is read. Just opening one that is
/// online-only can take as long as its download, with nothing to see and no
/// way to stop. Asked for like this, it can be followed and cancelled.
pub fn fetch(path: &str, live: &Live) -> Result<()> {
    let Some(size) = online(path) else { return Ok(()) };
    let name = crate::shell::split(path).map_or_else(|| path.to_string(), |x| x.1);
    *live.head.lock().unwrap() = "Downloading from the cloud".into();
    *live.name.lock().unwrap() = name;
    live.all_bytes.store(size, Relaxed);
    live.all_files.store(1, Relaxed);
    live.fetching.store(true, Relaxed);
    live.counted.store(true, Relaxed);

    // Asking how far it is may itself take a while, so nothing waits for that.
    let got = Arc::new((AtomicU64::new(0), AtomicBool::new(false)));
    std::thread::spawn({
        let (path, got) = (path.to_string(), got.clone());
        move || {
            while !got.1.load(Relaxed) {
                let n = match arrived(&path) {
                    0 => crate::drive::coming(&path).unwrap_or(0),
                    n => n,
                };
                got.0.fetch_max(n, Relaxed);
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    });
    let r = hydrate(path, &|| {
        live.bytes.store(got.0.load(Relaxed).min(size), Relaxed);
        live.stopped()
    });
    got.1.store(true, Relaxed);
    // What comes next counts from the start.
    live.counted.store(false, Relaxed);
    live.fetching.store(false, Relaxed);
    [&live.bytes, &live.all_bytes, &live.all_files].iter().for_each(|n| n.store(0, Relaxed));
    live.name.lock().unwrap().clear();
    if live.stopped() { Err(crate::files::err(1223)) } else { r }
}
/// Ask the provider for all of a file. `stop` is called often, and ends it with true.
fn hydrate(path: &str, stop: &dyn Fn() -> bool) -> Result<()> {
    /// Windows writes here until the request has ended.
    struct Request {
        at: OVERLAPPED,
        _file: OwnedHandle,
        _done: OwnedHandle,
    }
    let w = crate::engine::extended(path);
    unsafe {
        // Only this much access does not start a download by itself.
        let file = CreateFileW(
            PCWSTR(w.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OVERLAPPED,
            None,
        )?;
        let file_owner = OwnedHandle::from_raw_handle(file.0);
        let done = CreateEventW(None, true, false, None)?;
        let mut q = Box::new(Request {
            at: OVERLAPPED { hEvent: done, ..Default::default() },
            _file: file_owner,
            _done: OwnedHandle::from_raw_handle(done.0),
        });
        match CfHydratePlaceholder(file, 0, -1, CF_HYDRATE_FLAG_NONE, Some(&mut q.at)) {
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {}
            // Kept elsewhere in some other way: reading it will have to do.
            Err(e) if e.code() == ERROR_NOT_A_CLOUD_FILE.to_hresult() => return Ok(()),
            r => return r,
        }
        let mut since: Option<Instant> = None;
        while WaitForSingleObject(done, 50) == WAIT_TIMEOUT {
            if !stop() {
                continue;
            }
            let _ = CancelIoEx(file, Some(&q.at));
            if since.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(5) {
                std::mem::forget(q); // it may still be written to
                return Err(crate::files::err(1223));
            }
        }
        let mut n = 0;
        GetOverlappedResult(file, &q.at, &mut n, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn states() {
        assert_eq!(state(0x20, 0, false), CloudState::None);
        assert_eq!(state(0x20, 0, true), CloudState::Pending);
        assert_eq!(state(0x18_0420, 0x9000_701A, true), CloudState::Excluded);
        assert!(!is_cloud_tag(0xA000_0003)); // junction
    }
}
