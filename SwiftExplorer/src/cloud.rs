//! Cloud-file (OneDrive and other sync providers) state, derived from directory
//! enumeration data alone: no per-file open, no shell property query.
use windows::Win32::Storage::CloudFilters::*;
use windows::Win32::Storage::FileSystem::*;
use windows_core::PCWSTR;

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
