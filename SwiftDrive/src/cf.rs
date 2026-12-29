//! Placeholders: the Windows cloud-files filter, and directory reading that shows them as they are.
use crate::db::Item;
use std::fs::File;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::CloudFilters::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::DeviceIoControl;
use windows_core::PCWSTR;

const E_PENDING: windows_core::HRESULT = windows_core::HRESULT(0x8000_000Au32 as i32);
pub const DIR: u32 = 0x10;
pub const REPARSE: u32 = 0x400;
pub const PINNED: u32 = 0x8_0000;
pub const UNPINNED: u32 = 0x10_0000;
/// Content is not (all) on this PC.
pub const RECALL: u32 = 0x40_0000;

pub fn is_cloud(tag: u32) -> bool {
    tag & !0xF000 == 0x9000_001A
}
pub fn in_sync(attrs: u32, tag: u32) -> bool {
    is_cloud(tag)
        && unsafe { CfGetPlaceholderStateFromAttributeTag(attrs, tag) }.0 & CF_PLACEHOLDER_STATE_IN_SYNC.0 != 0
}

/// Without this, Windows hides the cloud attributes from the process.
pub fn expose_placeholders() {
    windows_core::link!("ntdll.dll" "system" fn RtlSetProcessPlaceholderCompatibilityMode(mode: i8) -> i8);
    unsafe { RtlSetProcessPlaceholderCompatibilityMode(2) };
}

pub fn wide(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let w: Vec<u16> = p.as_os_str().encode_wide().collect();
    let long = w.len() > 240 && !w.starts_with(&[92, 92]);
    r"\\?\".encode_utf16().filter(|_| long).chain(w).chain([0]).collect()
}
pub fn wides(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn err(e: windows_core::Error) -> io::Error {
    let c = e.code().0 as u32;
    if c >> 16 == 0x8007 { io::Error::from_raw_os_error((c & 0xFFFF) as i32) } else { io::Error::other(e) }
}
pub fn h(f: &File) -> HANDLE {
    HANDLE(f.as_raw_handle())
}

/// Open the item itself: no download, no link following, nobody else locked out.
pub fn open_meta(p: &Path, write: bool) -> io::Result<File> {
    let a = if write { FILE_READ_ATTRIBUTES.0 | FILE_WRITE_ATTRIBUTES.0 } else { FILE_READ_ATTRIBUTES.0 };
    std::fs::OpenOptions::new()
        .access_mode(a)
        .share_mode(7)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(p)
}

#[derive(Clone, Debug, Default)]
pub struct Stat {
    pub name: String,
    pub attrs: u32,
    pub tag: u32,
    pub size: i64,
    pub mtime: i64,
    pub ctime: i64,
    pub fid: i64,
}
impl Stat {
    pub fn dir(&self) -> bool {
        self.attrs & DIR != 0
    }
    pub fn cloud(&self) -> bool {
        is_cloud(self.tag)
    }
    pub fn in_sync(&self) -> bool {
        in_sync(self.attrs, self.tag)
    }
    /// A junction or symbolic link: never followed, never synced.
    pub fn link(&self) -> bool {
        self.attrs & REPARSE != 0 && !self.cloud() && matches!(self.tag, 0xA000_0003 | 0xA000_000C)
    }
}

pub fn stat_file(f: &File) -> io::Result<Stat> {
    unsafe {
        let mut i = BY_HANDLE_FILE_INFORMATION::default();
        GetFileInformationByHandle(h(f), &mut i).map_err(err)?;
        let mut t = FILE_ATTRIBUTE_TAG_INFO::default();
        GetFileInformationByHandleEx(h(f), FileAttributeTagInfo, &mut t as *mut _ as _, size_of_val(&t) as u32)
            .map_err(err)?;
        let q = |a: u32, b: u32| (a as i64) << 32 | b as i64;
        Ok(Stat {
            name: String::new(),
            attrs: t.FileAttributes,
            tag: t.ReparseTag,
            size: q(i.nFileSizeHigh, i.nFileSizeLow),
            mtime: q(i.ftLastWriteTime.dwHighDateTime, i.ftLastWriteTime.dwLowDateTime),
            ctime: q(i.ftCreationTime.dwHighDateTime, i.ftCreationTime.dwLowDateTime),
            fid: q(i.nFileIndexHigh, i.nFileIndexLow),
        })
    }
}
/// Whether the file behind an open handle was deleted, or taken out of the folder `root`. An open
/// handle keeps a deleted file alive, and follows one that goes to the Recycle Bin. Says no in doubt.
pub fn left(f: &File, path: &Path, root: &Path) -> bool {
    let mut i = FILE_STANDARD_INFO::default();
    let ok =
        unsafe { GetFileInformationByHandleEx(h(f), FileStandardInfo, &mut i as *mut _ as _, size_of_val(&i) as u32) };
    if ok.is_ok() && i.DeletePending != 0 {
        return true;
    }
    let at = |f: &File| {
        let mut b = vec![0u16; 32768];
        let n = unsafe { GetFinalPathNameByHandleW(h(f), &mut b, FILE_NAME_NORMALIZED) } as usize;
        (n > 0 && n < b.len()).then(|| String::from_utf16_lossy(&b[..n]).to_lowercase())
    };
    let (Some(now), Some(root)) = (at(f), open_meta(root, false).ok().and_then(|r| at(&r))) else { return false };
    let inside = now.strip_prefix(root.trim_end_matches('\\')).is_some_and(|r| r.starts_with('\\'));
    // A file with several names may be known by one outside.
    !inside && !matches!((stat(path), stat_file(f)), (Ok(a), Ok(b)) if a.fid == b.fid)
}
pub fn stat(p: &Path) -> io::Result<Stat> {
    stat_file(&open_meta(p, false)?)
}

/// List a folder, 64 KB at a time, with everything a scan needs to know about each entry.
pub fn list(p: &Path, buf: &mut Vec<u64>, mut f: impl FnMut(Stat)) -> io::Result<()> {
    buf.resize(8192, 0);
    let d = std::fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY.0)
        .share_mode(7)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(p)?;
    loop {
        if let Err(e) =
            unsafe { GetFileInformationByHandleEx(h(&d), FileIdExtdDirectoryInfo, buf.as_mut_ptr() as _, 65536) }
        {
            return if e.code() == ERROR_NO_MORE_FILES.to_hresult() { Ok(()) } else { Err(err(e)) };
        }
        let mut at = buf.as_ptr() as *const u8;
        loop {
            // The kernel lays the entries out one after another, each 8-byte aligned.
            let e = unsafe { &*(at as *const FILE_ID_EXTD_DIR_INFO) };
            let name = unsafe { std::slice::from_raw_parts(e.FileName.as_ptr(), e.FileNameLength as usize / 2) };
            if name != [46] && name != [46, 46] {
                f(Stat {
                    name: String::from_utf16_lossy(name),
                    attrs: e.FileAttributes,
                    tag: if e.FileAttributes & REPARSE != 0 { e.ReparsePointTag } else { 0 },
                    size: e.EndOfFile,
                    mtime: e.LastWriteTime,
                    ctime: e.CreationTime,
                    fid: i64::from_le_bytes(e.FileId.Identifier[..8].try_into().unwrap()),
                });
            }
            if e.NextEntryOffset == 0 {
                break;
            }
            at = unsafe { at.add(e.NextEntryOffset as usize) };
        }
    }
}

/// The cloud ID stored in a placeholder.
pub fn identity(f: &File) -> Option<String> {
    let mut b = [0u64; 64];
    unsafe {
        let mut n = 0;
        CfGetPlaceholderInfo(h(f), CF_PLACEHOLDER_INFO_BASIC, b.as_mut_ptr() as _, 512, Some(&mut n)).ok()?;
        let i = &*(b.as_ptr() as *const CF_PLACEHOLDER_BASIC_INFO);
        let at = i.FileIdentity.as_ptr() as usize - b.as_ptr() as usize;
        let s = std::slice::from_raw_parts(i.FileIdentity.as_ptr(), (i.FileIdentityLength as usize).min(512 - at));
        String::from_utf8(s.to_vec()).ok()
    }
}

/// (Bytes on this PC, bytes changed on this PC.)
pub fn amounts(f: &File) -> Option<(i64, i64)> {
    let mut b = [0u64; 64];
    unsafe {
        CfGetPlaceholderInfo(h(f), CF_PLACEHOLDER_INFO_STANDARD, b.as_mut_ptr() as _, 512, None).ok()?;
        let i = &*(b.as_ptr() as *const CF_PLACEHOLDER_STANDARD_INFO);
        Some((i.OnDiskDataSize, i.ModifiedDataSize))
    }
}

/// Does this placeholder hold changes the cloud has not seen? A rename also clears
/// the in-sync mark, but an online-only file nobody wrote to has nothing to send.
pub fn unsent(p: &Path, s: &Stat) -> bool {
    !s.in_sync()
        && !(s.attrs & RECALL != 0 && open_meta(p, false).ok().and_then(|f| amounts(&f)).is_some_and(|a| a.1 == 0))
}

/// Change-journal position of the file, 0 where the drive keeps no journal.
pub fn usn(f: &File) -> i64 {
    use windows::Win32::System::Ioctl::*;
    let mut b = [0u64; 80];
    let mut n = 0;
    unsafe {
        match DeviceIoControl(
            h(f),
            FSCTL_READ_FILE_USN_DATA,
            None,
            0,
            Some(b.as_mut_ptr() as _),
            640,
            Some(&mut n),
            None,
        ) {
            Ok(()) if n as usize >= size_of::<USN_RECORD_V2>() => (*(b.as_ptr() as *const USN_RECORD_V2)).Usn,
            _ => 0,
        }
    }
}

fn fs_meta(i: &Item) -> CF_FS_METADATA {
    CF_FS_METADATA {
        BasicInfo: FILE_BASIC_INFO {
            CreationTime: i.ctime,
            LastAccessTime: i.mtime,
            LastWriteTime: i.mtime,
            ChangeTime: i.mtime,
            FileAttributes: if i.dir { DIR } else { FILE_ATTRIBUTE_NORMAL.0 },
        },
        FileSize: if i.dir { 0 } else { i.size },
    }
}

/// New size and dates for a placeholder that exists. No attributes: Windows then leaves them as they
/// are; anything else wipes hidden, read-only, "Always keep on this device" and "Free up space".
fn fs_update(i: &Item) -> CF_FS_METADATA {
    let mut m = fs_meta(i);
    m.BasicInfo.FileAttributes = 0;
    m
}

/// Create placeholders in one folder. Returns one result per item.
pub fn create(dir: &Path, items: &[Item]) -> Vec<windows_core::HRESULT> {
    let names: Vec<Vec<u16>> = items.iter().map(|i| wides(&i.name)).collect();
    let mut v: Vec<_> = items
        .iter()
        .zip(&names)
        .map(|(i, n)| CF_PLACEHOLDER_CREATE_INFO {
            RelativeFileName: PCWSTR(n.as_ptr()),
            FsMetadata: fs_meta(i),
            FileIdentity: i.id.as_ptr() as _,
            FileIdentityLength: i.id.len() as u32,
            Flags: CF_PLACEHOLDER_CREATE_FLAG_MARK_IN_SYNC
                | if i.dir {
                    CF_PLACEHOLDER_CREATE_FLAG_DISABLE_ON_DEMAND_POPULATION
                } else {
                    CF_PLACEHOLDER_CREATE_FLAG_NONE
                },
            Result: E_PENDING,
            CreateUsn: 0,
        })
        .collect();
    let d = wide(dir);
    let r = unsafe { CfCreatePlaceholders(PCWSTR(d.as_ptr()), &mut v, CF_CREATE_FLAG_NONE, None) };
    v.iter()
        .map(|x| match (&r, x.Result) {
            (Err(e), E_PENDING) => e.code(),
            (_, c) => c,
        })
        .collect()
}

/// Turn an ordinary file or folder into a placeholder that is in sync.
pub fn convert(f: &File, id: &str) -> io::Result<()> {
    unsafe {
        CfConvertToPlaceholder(h(f), Some(id.as_ptr() as _), id.len() as u32, CF_CONVERT_FLAG_MARK_IN_SYNC, None, None)
    }
    .map_err(err)
}

/// Mark an existing placeholder in sync, optionally with new details or a new cloud ID.
pub fn mark(f: &File, details: Option<&Item>, id: Option<&str>) -> io::Result<()> {
    let id = id.filter(|i| identity(f).as_deref() != Some(i));
    if details.is_some() || id.is_some() {
        let m = details.map(fs_update);
        return unsafe {
            CfUpdatePlaceholder(
                h(f),
                m.as_ref().map(|m| m as *const _),
                id.map(|s| s.as_ptr() as _),
                id.map_or(0, |s| s.len() as u32),
                None,
                // New details are for a file nobody has changed here. Windows makes sure of that.
                if m.is_some() {
                    CF_UPDATE_FLAG_MARK_IN_SYNC | CF_UPDATE_FLAG_VERIFY_IN_SYNC
                } else {
                    CF_UPDATE_FLAG_MARK_IN_SYNC
                },
                None,
                None,
            )
        }
        .map_err(err);
    }
    unsafe { CfSetInSyncState(h(f), CF_IN_SYNC_STATE_IN_SYNC, CF_SET_IN_SYNC_FLAG_NONE, None) }.map_err(err)
}

/// Mark something in sync that was so when it looked like `was`, and has only been renamed since.
/// A program may write to it just before the mark is set, which would hide that for good. So look
/// again afterwards: whatever is written later clears the mark by itself.
pub fn mark_unchanged(f: &File, was: &Stat) -> io::Result<()> {
    mark(f, None, None)?;
    let now = stat_file(f)?;
    if was.dir() || now.size == was.size && now.mtime == was.mtime && amounts(f).is_some_and(|a| a.1 == 0) {
        return Ok(());
    }
    unsafe { CfSetInSyncState(h(f), CF_IN_SYNC_STATE_NOT_IN_SYNC, CF_SET_IN_SYNC_FLAG_NONE, None) }.map_err(err)
}

/// Mark a file in sync whose content was read through `f` when it looked like `was`.
/// Fails if anyone wrote to it since, or still has it open for writing: the new
/// handle keeps writers out while size, date and change-journal position are compared.
/// (The API takes a journal position itself, but then refuses every changed file.)
pub fn settle(f: &File, was: &Stat, at: i64, id: &str) -> io::Result<()> {
    use std::os::windows::io::FromRawHandle;
    let g = unsafe {
        ReOpenFile(
            h(f),
            0x8000_0000 | FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
            FILE_FLAGS_AND_ATTRIBUTES(0),
        )
    }
    .map_err(err)?;
    let g = unsafe { File::from_raw_handle(g.0) };
    let now = stat_file(&g)?;
    if now.size != was.size || now.mtime != was.mtime || usn(&g) != at {
        return Err(io::Error::other("the file changed meanwhile"));
    }
    if was.cloud() { mark(&g, None, Some(id)) } else { convert(&g, id) }
}

/// A handle nobody can write behind. Breaks politely when another program wants the file.
/// A read-only file refuses that handle, so the mark is off for as long as it is held.
struct Locked(HANDLE, Option<File>);
impl Locked {
    fn open(p: &Path) -> io::Result<Locked> {
        let w = wide(p);
        let m = open_meta(p, true)?;
        let mut l = Locked(HANDLE::default(), None);
        if stat_file(&m)?.attrs & FILE_ATTRIBUTE_READONLY.0 != 0 {
            readonly(&m, false)?;
            l.1 = Some(m);
        }
        l.0 = unsafe {
            CfOpenFileWithOplock(PCWSTR(w.as_ptr()), CF_OPEN_FILE_FLAG_EXCLUSIVE | CF_OPEN_FILE_FLAG_WRITE_ACCESS)
        }
        .map_err(err)?;
        Ok(l)
    }
}
impl Drop for Locked {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe { CfCloseHandle(self.0) }
        }
        if let Some(m) = &self.1 {
            let _ = readonly(m, true);
        }
    }
}
/// Set or clear the read-only mark and nothing else: a date of 0 means "as it is".
fn readonly(f: &File, on: bool) -> io::Result<()> {
    let a = stat_file(f)?.attrs & !(REPARSE | RECALL | FILE_ATTRIBUTE_READONLY.0)
        | if on { FILE_ATTRIBUTE_READONLY.0 } else { 0 };
    let b = FILE_BASIC_INFO { FileAttributes: a, ..Default::default() };
    unsafe { SetFileInformationByHandle(h(f), FileBasicInfo, &b as *const _ as _, size_of_val(&b) as u32) }.map_err(err)
}

/// The cloud has a new version: take its size and dates and drop the old content.
/// Refuses if there is a local change.
pub fn replace_content(p: &Path, i: &Item) -> io::Result<()> {
    // Windows drops no content of a file that is always kept here, so that mark is off meanwhile.
    let keep = stat(p)?.attrs & PINNED != 0;
    if keep {
        pin(p, CF_PIN_STATE_UNSPECIFIED, false)?
    }
    let r = Locked::open(p).and_then(|l| {
        let m = fs_update(i);
        unsafe {
            CfUpdatePlaceholder(
                l.0,
                Some(&m),
                Some(i.id.as_ptr() as _),
                i.id.len() as u32,
                None,
                CF_UPDATE_FLAG_VERIFY_IN_SYNC | CF_UPDATE_FLAG_MARK_IN_SYNC | CF_UPDATE_FLAG_DEHYDRATE,
                None,
                None,
            )
        }
        .map_err(err)
    });
    if keep {
        pin(p, CF_PIN_STATE_PINNED, false)?
    }
    r
}
/// "Free up space".
pub fn dehydrate(p: &Path) -> io::Result<()> {
    let l = Locked::open(p)?;
    unsafe { CfDehydratePlaceholder(l.0, 0, -1, CF_DEHYDRATE_FLAG_NONE, None) }.map_err(err)
}
/// Download everything.
pub fn hydrate(p: &Path) -> io::Result<()> {
    let f = open_meta(p, false)?;
    unsafe { CfHydratePlaceholder(h(&f), 0, -1, CF_HYDRATE_FLAG_NONE, None) }.map_err(err)
}
pub fn set_pin(p: &Path, keep: bool, recurse: bool) -> io::Result<()> {
    pin(p, if keep { CF_PIN_STATE_PINNED } else { CF_PIN_STATE_UNPINNED }, recurse)
}
fn pin(p: &Path, state: CF_PIN_STATE, recurse: bool) -> io::Result<()> {
    let f = open_meta(p, true)?;
    unsafe { CfSetPinState(h(&f), state, if recurse { CF_SET_PIN_FLAG_RECURSE } else { CF_SET_PIN_FLAG_NONE }, None) }
        .map_err(err)
}

/// Back to an ordinary file. Its content is downloaded first if it has to be.
pub fn revert(p: &Path) -> io::Result<()> {
    let f = open_meta(p, true)?;
    unsafe { CfRevertPlaceholder(h(&f), CF_REVERT_FLAG_NONE, None) }.map_err(err)
}

/// Where the file with this NTFS ID is now.
pub fn path_of_fid(root: &Path, fid: i64) -> Option<std::path::PathBuf> {
    path_on(&open_meta(root, false).ok()?, fid)
}
/// The same, with something open on the drive in question: quicker for many files.
pub fn path_on(r: &File, fid: i64) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::FromRawHandle;
    let d = FILE_ID_DESCRIPTOR {
        dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: FileIdType,
        Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: fid },
    };
    unsafe {
        let f = OpenFileById(
            h(r),
            &d,
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )
        .ok()?;
        let f = File::from_raw_handle(f.0);
        let mut b = vec![0u16; 32768];
        let n = GetFinalPathNameByHandleW(h(&f), &mut b, FILE_NAME_NORMALIZED) as usize;
        let s = std::ffi::OsString::from_wide(b.get(..n)?).into_string().ok()?;
        Some(s.strip_prefix(r"\\?\").unwrap_or(&s).into())
    }
}

/// `(hydration, population, in-sync rules)` compared with OneDrive's own: see research/onedrive-sync-client.md.
pub fn register(root: &Path) -> io::Result<()> {
    let (w, n, v) = (wide(root), wides("SwiftDrive"), wides(env!("CARGO_PKG_VERSION")));
    let id = b"SwiftDrive";
    let r = CF_SYNC_REGISTRATION {
        StructSize: size_of::<CF_SYNC_REGISTRATION>() as u32,
        ProviderName: PCWSTR(n.as_ptr()),
        ProviderVersion: PCWSTR(v.as_ptr()),
        SyncRootIdentity: id.as_ptr() as _,
        SyncRootIdentityLength: id.len() as u32,
        FileIdentity: id.as_ptr() as _,
        FileIdentityLength: id.len() as u32,
        ProviderId: windows_core::GUID::from_u128(0x5b1c6c0e_52a7_4d0c_9a55_0d5c3d7e9f21),
    };
    let p = CF_SYNC_POLICIES {
        StructSize: size_of::<CF_SYNC_POLICIES>() as u32,
        Hydration: CF_HYDRATION_POLICY {
            Primary: CF_HYDRATION_POLICY_PROGRESSIVE,
            Modifier: CF_HYDRATION_POLICY_MODIFIER_AUTO_DEHYDRATION_ALLOWED,
        },
        Population: CF_POPULATION_POLICY {
            Primary: CF_POPULATION_POLICY_ALWAYS_FULL,
            Modifier: CF_POPULATION_POLICY_MODIFIER_NONE,
        },
        InSync: CF_INSYNC_POLICY_TRACK_FILE_CREATION_TIME
            | CF_INSYNC_POLICY_TRACK_DIRECTORY_CREATION_TIME
            | CF_INSYNC_POLICY_TRACK_FILE_LAST_WRITE_TIME,
        HardLink: CF_HARDLINK_POLICY_ALLOWED,
        PlaceholderManagement: CF_PLACEHOLDER_MANAGEMENT_POLICY_DEFAULT,
    };
    // Leave a good registration alone: Windows can refuse to renew it, and then deletes it. It does
    // so from the moment a program changes the folder in a file transaction until Windows restarts.
    let same = with_info(root, |i| {
        name(i) == "SwiftDrive"
            && i.HydrationPolicy == p.Hydration
            && i.PopulationPolicy == p.Population
            && i.InSyncPolicy == p.InSync
            && i.HardLinkPolicy == p.HardLink
    });
    if same == Some(true) {
        return Ok(());
    }
    let mut tries = 0;
    loop {
        match unsafe {
            CfRegisterSyncRoot(
                PCWSTR(w.as_ptr()),
                &r,
                &p,
                CF_REGISTER_FLAG_UPDATE
                    | CF_REGISTER_FLAG_DISABLE_ON_DEMAND_POPULATION_ON_ROOT
                    | CF_REGISTER_FLAG_MARK_IN_SYNC_ON_ROOT,
            )
        } {
            // "Element not found": another root was being registered at the same moment.
            // "Access is denied": see above; it is also said while another program has the old record open.
            Err(e)
                if (e.code() == ERROR_NOT_FOUND.to_hresult() || e.code() == ERROR_ACCESS_DENIED.to_hresult())
                    && tries < 10 =>
            {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50 * tries));
            }
            r => return r.map_err(err),
        }
    }
}
pub fn unregister(root: &Path) -> io::Result<()> {
    let w = wide(root);
    unsafe { CfUnregisterSyncRoot(PCWSTR(w.as_ptr())) }.map_err(err)
}
/// What Windows has on record about the synced folder that `p` is in, if any.
fn with_info<T>(p: &Path, f: impl FnOnce(&CF_SYNC_ROOT_STANDARD_INFO) -> T) -> Option<T> {
    let w = wide(p);
    let mut b = vec![0u64; 512];
    unsafe {
        CfGetSyncRootInfoByPath(PCWSTR(w.as_ptr()), CF_SYNC_ROOT_INFO_STANDARD, b.as_mut_ptr() as _, 4096, None)
            .ok()?;
        Some(f(&*(b.as_ptr() as *const CF_SYNC_ROOT_STANDARD_INFO)))
    }
}
fn name(i: &CF_SYNC_ROOT_STANDARD_INFO) -> String {
    String::from_utf16_lossy(&i.ProviderName).trim_end_matches('\0').to_owned()
}
/// Who syncs this folder, if anyone.
pub fn provider(p: &Path) -> Option<String> {
    with_info(p, name)
}
