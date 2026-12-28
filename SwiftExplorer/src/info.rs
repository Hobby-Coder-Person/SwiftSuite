//! Facts for the Properties window, and the changes it can make. No UI here.
use crate::engine::{self, wide};
use crate::shell::{self, take};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::*;
use windows::Win32::Security::*;
use windows::Win32::Storage::EnhancedStorage::PKEY_PropList_FullDetails;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::StructuredStorage::{InitPropVariantFromStringAsVector, PROPVARIANT};
use windows::Win32::System::Com::*;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::UI::Shell::PropertiesSystem::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD;
use windows_core::{Interface, PCWSTR, PWSTR, Result};

pub const READONLY: u32 = 0x1;
pub const HIDDEN: u32 = 0x2;
pub const COMPRESSED: u32 = 0x800;
pub const NOT_INDEXED: u32 = 0x2000;

// ---------------------------------------------------------------- general

#[derive(Clone, Default, Debug)]
pub struct Basic {
    pub attrs: u32,
    pub dir: bool,
    pub size: u64,
    pub disk: u64,
    pub created: i64,
    pub modified: i64,
    pub accessed: i64,
    pub type_name: String,
    pub opens_with: String,
    /// Came from the internet and is still marked as such.
    pub blocked: bool,
    pub drive: Option<Drive>,
}
#[derive(Clone, Default, Debug)]
pub struct Drive {
    pub label: String,
    pub fs: String,
    pub total: u64,
    pub free: u64,
}

pub fn basic(path: &str) -> Result<Basic> {
    let w = engine::extended(path);
    let p = PCWSTR(w.as_ptr());
    let mut d = WIN32_FILE_ATTRIBUTE_DATA::default();
    unsafe { GetFileAttributesExW(p, GetFileExInfoStandard, &mut d as *mut _ as _)? };
    let ft = |t: FILETIME| (t.dwHighDateTime as i64) << 32 | t.dwLowDateTime as i64;
    let dir = d.dwFileAttributes & 0x10 != 0;
    let name = path.rsplit('\\').next().unwrap_or("");
    let ext = name.rfind('.').map_or("", |i| &name[i..]);
    let mut b = Basic {
        attrs: d.dwFileAttributes,
        dir,
        size: (d.nFileSizeHigh as u64) << 32 | d.nFileSizeLow as u64,
        created: ft(d.ftCreationTime),
        modified: ft(d.ftLastWriteTime),
        accessed: ft(d.ftLastAccessTime),
        type_name: shell::type_name(ext, dir),
        ..Default::default()
    };
    if path.len() <= 3 {
        b.type_name = "Drive".into();
        b.drive = drive(path);
    } else if !dir {
        b.disk = disk_size(path).unwrap_or(b.size);
        b.opens_with = assoc(ext);
        b.blocked = d.dwFileAttributes & crate::cloud::ATTR_RECALL_ON_DATA == 0
            && std::fs::metadata(format!("{path}:Zone.Identifier")).is_ok();
    }
    Ok(b)
}

/// A local drive, which answers at once.
pub fn is_quick(path: &str) -> bool {
    use windows::Win32::System::WindowsProgramming::DRIVE_FIXED;
    path.as_bytes().get(1) == Some(&b':') && unsafe { GetDriveTypeW(PCWSTR(wide(&path[..2]).as_ptr())) } == DRIVE_FIXED
}

fn disk_size(path: &str) -> Option<u64> {
    let w = engine::extended(path);
    unsafe {
        // No data access asked for, so an online-only file is not downloaded.
        let h = CreateFileW(
            PCWSTR(w.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
        .ok()?;
        let mut s = FILE_STANDARD_INFO::default();
        let r = GetFileInformationByHandleEx(
            h,
            FileStandardInfo,
            &mut s as *mut _ as _,
            size_of::<FILE_STANDARD_INFO>() as u32,
        );
        let _ = CloseHandle(h);
        r.ok().map(|_| s.AllocationSize as u64)
    }
}

fn drive(path: &str) -> Option<Drive> {
    let w = wide(path);
    let (mut label, mut fs, mut d) = ([0u16; 64], [0u16; 64], Drive::default());
    let s = |b: &[u16]| String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]);
    unsafe {
        GetVolumeInformationW(PCWSTR(w.as_ptr()), Some(&mut label), None, None, None, Some(&mut fs)).ok()?;
        GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), None, Some(&mut d.total), Some(&mut d.free)).ok()?;
    }
    (d.label, d.fs) = (s(&label), s(&fs));
    Some(d)
}

/// Name of the program a file type opens with.
fn assoc(ext: &str) -> String {
    let (mut b, mut n) = ([0u16; 260], 260u32);
    if ext.is_empty() {
        return String::new();
    }
    unsafe {
        let ok = AssocQueryStringW(
            ASSOCF_NONE,
            ASSOCSTR_FRIENDLYAPPNAME,
            PCWSTR(wide(ext).as_ptr()),
            None,
            Some(PWSTR(b.as_mut_ptr())),
            &mut n,
        )
        .is_ok();
        if ok { String::from_utf16_lossy(&b[..n.saturating_sub(1) as usize]) } else { String::new() }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Count {
    pub files: u64,
    pub folders: u64,
    pub bytes: u64,
    pub disk: u64,
    /// Folders that could not be read.
    pub denied: u64,
}

/// Add up everything under `paths`, reporting progress as it goes.
pub fn count(paths: &[String], cancel: &AtomicBool, step: &(dyn Fn(Count) + Sync)) -> Count {
    use std::sync::{Condvar, Mutex};
    let mut c = Count::default();
    let mut dirs = vec![];
    for p in paths {
        match basic(p) {
            Ok(b) if b.dir => dirs.push(p.trim_end_matches('\\').to_string()),
            Ok(b) => {
                c.files += 1;
                c.bytes += b.size;
                c.disk += b.disk;
            }
            Err(_) => c.denied += 1,
        }
    }
    if paths.len() > 1 {
        c.folders = dirs.len() as u64;
    }
    let state = Mutex::new((dirs, 0usize, c, std::time::Instant::now()));
    let cv = Condvar::new();
    let n = std::thread::available_parallelism().map_or(4, |c| c.get()).min(8);
    std::thread::scope(|s| {
        for _ in 0..n {
            s.spawn(|| {
                let mut g = state.lock().unwrap();
                loop {
                    if cancel.load(Relaxed) {
                        cv.notify_all();
                        return;
                    }
                    let Some(d) = g.0.pop() else {
                        if g.1 == 0 {
                            cv.notify_all();
                            return;
                        }
                        g = cv.wait_timeout(g, std::time::Duration::from_millis(50)).unwrap().0;
                        continue;
                    };
                    g.1 += 1;
                    drop(g);
                    let mut c = Count::default();
                    let mut more = vec![];
                    match engine::list_dir(&if d.ends_with(':') { format!("{d}\\") } else { d.clone() }, cancel, |_| {
                        true
                    }) {
                        Ok(l) => {
                            for i in 0..l.len() {
                                let e = &l.entries[i];
                                if e.is_dir() {
                                    c.folders += 1;
                                    // Links lead elsewhere; cloud folders do not.
                                    if e.attrs & 0x400 == 0 || crate::cloud::is_cloud_tag(e.tag) {
                                        more.push(format!("{d}\\{}", l.name(i)));
                                    }
                                } else {
                                    c.files += 1;
                                    c.bytes += e.size;
                                    c.disk += e.disk;
                                }
                            }
                        }
                        Err(_) => c.denied += 1,
                    }
                    g = state.lock().unwrap();
                    g.1 -= 1;
                    g.0.extend(more);
                    let t = &mut g.2;
                    t.files += c.files;
                    t.folders += c.folders;
                    t.bytes += c.bytes;
                    t.disk += c.disk;
                    t.denied += c.denied;
                    if g.3.elapsed().as_millis() > 100 {
                        g.3 = std::time::Instant::now();
                        step(g.2);
                    }
                    cv.notify_all();
                }
            });
        }
    });
    state.into_inner().unwrap().2
}

/// Turn attribute bits on and off, optionally for everything inside too.
pub fn set_attrs(path: &str, on: u32, off: u32, deep: bool) -> Result<()> {
    let w = engine::extended(path);
    unsafe {
        let now = GetFileAttributesW(PCWSTR(w.as_ptr()));
        if now == INVALID_FILE_ATTRIBUTES {
            return Err(windows_core::Error::from_thread());
        }
        if (on | off) & COMPRESSED != 0 && (now & COMPRESSED != 0) != (on & COMPRESSED != 0) {
            compress(&w, on & COMPRESSED != 0)?;
        }
        // Only these can be set this way; the rest are state, not settings.
        let keep = now & (READONLY | HIDDEN | 0x4 | 0x20 | 0x100 | 0x1000 | NOT_INDEXED | 0x80000 | 0x100000);
        let want = (keep | on & !COMPRESSED) & !off;
        if want != keep {
            SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(if want == 0 { 0x80 } else { want }))?;
        }
        if deep && now & 0x10 != 0 && now & 0x400 == 0 {
            let l = engine::list_dir(path, &AtomicBool::new(false), |_| true)
                .map_err(|e| windows_core::Error::new(E_FAIL, e.to_string()))?;
            for i in 0..l.len() {
                set_attrs(&shell::join(path, &l.name(i)), on, off, true)?;
            }
        }
    }
    Ok(())
}

fn compress(w: &[u16], on: bool) -> Result<()> {
    const FSCTL_SET_COMPRESSION: u32 = 0x9c040;
    unsafe {
        let h = CreateFileW(
            PCWSTR(w.as_ptr()),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )?;
        let v = on as u16;
        let mut n = 0;
        let r = DeviceIoControl(h, FSCTL_SET_COMPRESSION, Some(&v as *const _ as _), 2, None, 0, Some(&mut n), None);
        let _ = CloseHandle(h);
        r
    }
}

pub fn unblock(path: &str) -> std::io::Result<()> {
    std::fs::remove_file(format!("{path}:Zone.Identifier"))
}

pub fn set_label(drive: &str, label: &str) -> Result<()> {
    unsafe { SetVolumeLabelW(PCWSTR(wide(drive).as_ptr()), PCWSTR(wide(label).as_ptr())) }
}

/// The same with administrator rights, which drives inside the computer need.
/// Windows asks the user. An error of nothing in particular means they said no.
pub fn set_label_as_admin(drive: &str, label: &str) -> Result<()> {
    let exe = std::env::current_exe().map_err(fail)?;
    // The space keeps an empty name an argument, and a quote cannot be in one.
    crate::files::run_admin(&exe.to_string_lossy(), &format!("--label {} \"{label} \"", &drive[..2]))
        .map_or(Err(E_ABORT.into()), |c| windows_core::HRESULT(c as i32).ok())
}

// ---------------------------------------------------------------- shortcuts

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Link {
    pub target: String,
    pub args: String,
    pub start_in: String,
    pub comment: String,
    /// 1 normal, 3 maximised, 7 minimised.
    pub show: i32,
}

fn load_link(path: &str, mode: STGM) -> Result<(IShellLinkW, IPersistFile)> {
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let f: IPersistFile = l.cast()?;
        f.Load(PCWSTR(wide(path).as_ptr()), mode)?;
        Ok((l, f))
    }
}
pub fn link(path: &str) -> Result<Link> {
    let (l, _) = load_link(path, STGM_READ)?;
    let text = |f: &dyn Fn(&mut [u16]) -> Result<()>| {
        let mut b = vec![0u16; 2048];
        if f(&mut b).is_ok() {
            String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(0)])
        } else {
            String::new()
        }
    };
    unsafe {
        Ok(Link {
            target: text(&|b| l.GetPath(b, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)),
            args: text(&|b| l.GetArguments(b)),
            start_in: text(&|b| l.GetWorkingDirectory(b)),
            comment: text(&|b| l.GetDescription(b)),
            show: l.GetShowCmd().map_or(1, |s| s.0),
        })
    }
}
/// Change a shortcut, keeping what is not shown here (icon, hot key, ...).
pub fn set_link(path: &str, new: &Link, old: &Link) -> Result<()> {
    let (l, f) = load_link(path, STGM_READWRITE)?;
    write_link(&l, new, old)?;
    unsafe { f.Save(PCWSTR(wide(path).as_ptr()), true) }
}
fn write_link(l: &IShellLinkW, new: &Link, old: &Link) -> Result<()> {
    unsafe {
        if new.target != old.target {
            l.SetPath(PCWSTR(wide(&new.target).as_ptr()))?;
        }
        if new.args != old.args {
            l.SetArguments(PCWSTR(wide(&new.args).as_ptr()))?;
        }
        if new.start_in != old.start_in {
            l.SetWorkingDirectory(PCWSTR(wide(&new.start_in).as_ptr()))?;
        }
        if new.comment != old.comment {
            l.SetDescription(PCWSTR(wide(&new.comment).as_ptr()))?;
        }
        if new.show != old.show {
            l.SetShowCmd(SHOW_WINDOW_CMD(new.show))?;
        }
    }
    Ok(())
}
/// Make "<name> - Shortcut.lnk" beside a file. Returns its path.
pub fn make_link(target: &str) -> Result<String> {
    let (dir, _) = shell::split(target).ok_or_else(|| windows_core::Error::from(E_INVALIDARG))?;
    make_link_in(target, &dir)
}
pub fn make_link_in(target: &str, folder: &str) -> Result<String> {
    let (dir, name) = shell::split(target).ok_or_else(|| windows_core::Error::from(E_INVALIDARG))?;
    let out = shell::free_name(folder, &format!("{name} - Shortcut"), ".lnk");
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let start_in = if std::path::Path::new(target).is_dir() { String::new() } else { dir };
        write_link(&l, &Link { target: target.into(), start_in, ..Default::default() }, &Default::default())?;
        l.cast::<IPersistFile>()?.Save(PCWSTR(wide(&out).as_ptr()), true)?;
    }
    Ok(out)
}

// ---------------------------------------------------------------- details

#[derive(Clone, Debug)]
pub struct Detail {
    pub name: String,
    pub value: String,
    /// None for a heading.
    pub key: Option<PROPERTYKEY>,
    pub editable: bool,
}

/// Every property the file has, in Windows' own order and wording.
pub fn details(path: &str) -> Result<Vec<Detail>> {
    if path.starts_with(crate::model::NETWORK) {
        return device(path);
    }
    let b = basic(path).unwrap_or_default();
    // Reading inside an online-only file would download it.
    let fast = b.attrs & crate::cloud::ATTR_RECALL_ON_DATA != 0;
    let mut out: Vec<Detail> = vec![];
    unsafe {
        let i: IShellItem2 = shell::item_from_path(path)?.cast()?;
        let list: IPropertyDescriptionList = i.GetPropertyDescriptionList(&PKEY_PropList_FullDetails)?;
        // What can be edited has to be asked of a store opened for writing. Ask
        // first and close it: two open at once wait for each other.
        let keys: Vec<PROPERTYKEY> = (0..list.GetCount()?)
            .map(|n| {
                let mut k = PROPERTYKEY::default();
                let _ = list.GetAt::<IPropertyDescription>(n).and_then(|d| d.GetPropertyKey(&mut k));
                k
            })
            .collect();
        let write: Option<IPropertyStoreCapabilities> = if fast || b.dir || b.attrs & READONLY != 0 {
            None
        } else {
            i.GetPropertyStore::<IPropertyStore>(GPS_READWRITE).ok().and_then(|s| s.cast().ok())
        };
        let can: Vec<bool> =
            keys.iter().map(|k| write.as_ref().is_some_and(|c| c.IsPropertyWritable(k) == S_OK)).collect();
        drop(write);
        let store: IPropertyStore = i.GetPropertyStore(if fast { GPS_FASTPROPERTIESONLY } else { GPS_DEFAULT })?;
        for n in 0..list.GetCount()? {
            let d: IPropertyDescription = list.GetAt(n)?;
            let name = d.GetDisplayName().map(take).unwrap_or_default();
            if d.GetTypeFlags(PDTF_ISGROUP).is_ok_and(|f| f.contains(PDTF_ISGROUP)) {
                if out.last().is_some_and(|l| l.key.is_none()) {
                    out.pop(); // nothing under the previous heading
                }
                out.push(Detail { name, value: String::new(), key: None, editable: false });
                continue;
            }
            let mut key = PROPERTYKEY::default();
            if d.GetPropertyKey(&mut key).is_err() || name.is_empty() {
                continue;
            }
            let value = store.GetValue(&key).map(|v| crate::columns::show(&key, &v)).unwrap_or_default();
            let editable = d.GetTypeFlags(PDTF_ISINNATE).is_ok_and(|f| !f.contains(PDTF_ISINNATE)) && can[n as usize];
            if !value.is_empty() || editable {
                out.push(Detail { name, value, key: Some(key), editable });
            }
        }
    }
    if out.last().is_some_and(|l| l.key.is_none()) {
        out.pop();
    }
    Ok(out)
}

/// The properties Windows finds worth showing beside a file of its kind,
/// without those that every file has. `fast` never opens the file.
pub fn facts(path: &str, fast: bool) -> Result<Vec<(String, String)>> {
    const SHOWN: [&str; 9] = [
        "System.Size",
        "System.DateModified",
        "System.DateCreated",
        "System.DateAccessed",
        "System.ItemTypeText",
        "System.ItemNameDisplay",
        "System.FileAttributes",
        "System.OfflineAvailability",
        "System.SharedWith",
    ];
    let mut out = vec![];
    unsafe {
        let i: IShellItem2 = shell::item_from_path(path)?.cast()?;
        let list: IPropertyDescriptionList =
            i.GetPropertyDescriptionList(&crate::columns::key_of("System.PropList.PreviewDetails").ok_or(E_FAIL)?)?;
        let store: IPropertyStore = i.GetPropertyStore(if fast { GPS_FASTPROPERTIESONLY } else { GPS_DEFAULT })?;
        for n in 0..list.GetCount()? {
            let d: IPropertyDescription = list.GetAt(n)?;
            let mut key = PROPERTYKEY::default();
            if d.GetPropertyKey(&mut key).is_err()
                || d.GetCanonicalName().is_ok_and(|p| SHOWN.contains(&p.to_string().unwrap_or_default().as_str()))
            {
                continue;
            }
            let value = store.GetValue(&key).map(|v| crate::columns::show(&key, &v)).unwrap_or_default();
            let name = d.GetDisplayName().map(take).unwrap_or_default();
            if !value.trim().is_empty() && !name.is_empty() {
                out.push((name, value));
            }
        }
    }
    Ok(out)
}

/// What a device on the network says about itself. Windows' folder knows little
/// more than its address, so the device is asked as well.
pub fn device(path: &str) -> Result<Vec<Detail>> {
    use windows::Win32::Devices::Enumeration::Pnp::*;
    use windows_core::{BSTR, GUID};
    let i: IShellItem2 = shell::item_from_path(path)?.cast()?;
    const PNPX: GUID = GUID::from_u128(0x656a3bb3_ecc0_43fd_8477_4ae0404a96cd);
    let get = |k: PROPERTYKEY| unsafe { i.GetProperty(&k) }.map(|v| crate::columns::show(&k, &v)).unwrap_or_default();
    let pnp = |pid| get(PROPERTYKEY { fmtid: PNPX, pid });
    let id = path.rsplit_once("uuid:").map(|x| format!("uuid:{}", x.1)).unwrap_or_default();
    let dev: Option<IUPnPDevice> = (!id.is_empty())
        .then(|| unsafe {
            let f: IUPnPDeviceFinder = CoCreateInstance(&UPnPDeviceFinder, None, CLSCTX_ALL).ok()?;
            f.FindByUDN(&BSTR::from(&id)).ok()
        })
        .flatten();
    let say = |f: &dyn Fn(&IUPnPDevice) -> Result<BSTR>, else_: String| {
        dev.as_ref()
            .and_then(|d| f(d).ok())
            .map(|s| String::from_utf16_lossy(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or(else_)
    };
    let rows = unsafe {
        [
            ("Name", i.GetDisplayName(SIGDN_NORMALDISPLAY).map(take).unwrap_or_default()),
            ("Category", crate::columns::key_of("System.Category").map(get).unwrap_or_default()),
            ("Manufacturer", say(&|d| d.ManufacturerName(), pnp(8192))),
            ("Model", say(&|d| d.ModelName(), pnp(8194))),
            ("Model number", say(&|d| d.ModelNumber(), pnp(8195))),
            ("Description", say(&|d| d.Description(), String::new())),
            ("Serial number", say(&|d| d.SerialNumber(), pnp(12290))),
            (WEB_PAGE, say(&|d| d.PresentationURL(), pnp(8198))),
            ("IP address", crate::columns::key_of("System.Devices.IpAddress").map(get).unwrap_or_default()),
            ("MAC address", pnp(12294)),
            ("Unique identifier", id),
        ]
    };
    let mut out = vec![Detail { name: "Network device".into(), value: String::new(), key: None, editable: false }];
    out.extend(rows.into_iter().filter(|r| !r.1.trim().is_empty()).map(|(n, v)| Detail {
        name: n.into(),
        value: v,
        key: Some(PROPERTYKEY::default()),
        editable: false,
    }));
    Ok(out)
}
const WEB_PAGE: &str = "Device web page";
/// Where the device can be set up in a browser. A device can claim anything,
/// so only web addresses count.
pub fn device_page(path: &str) -> Option<String> {
    let u = device(path).ok()?.into_iter().find(|d| d.name == WEB_PAGE)?.value;
    let l = u.to_lowercase();
    ((l.starts_with("http://") || l.starts_with("https://")) && !u.contains(['"', ' '])).then_some(u)
}

/// The names a folder is shared under. Read from where the server service
/// keeps them, as its own list hides the paths from ordinary users.
pub fn shares(path: &str) -> Vec<String> {
    use windows::Win32::System::Registry::*;
    let mut out = vec![];
    unsafe {
        let mut h = HKEY::default();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            windows_core::w!(r"SYSTEM\CurrentControlSet\Services\LanmanServer\Shares"),
            None,
            KEY_READ,
            &mut h,
        )
        .is_err()
        {
            return out;
        }
        for i in 0.. {
            let (mut n, mut b) = ([0u16; 300], [0u16; 2048]);
            let (mut nl, mut bl) = (300, size_of_val(&b) as u32);
            let r = RegEnumValueW(
                h,
                i,
                Some(windows_core::PWSTR(n.as_mut_ptr())),
                &mut nl,
                None,
                None,
                Some(b.as_mut_ptr() as _),
                Some(&mut bl),
            );
            if r == ERROR_NO_MORE_ITEMS {
                break;
            }
            let text = String::from_utf16_lossy(&b[..bl as usize / 2]);
            if r.is_ok()
                && text.split('\0').any(|l| {
                    l.strip_prefix("Path=")
                        .is_some_and(|p| p.trim_end_matches('\\').eq_ignore_ascii_case(path.trim_end_matches('\\')))
                })
            {
                out.push(String::from_utf16_lossy(&n[..nl as usize]));
            }
        }
        let _ = RegCloseKey(h);
    }
    out
}

/// Windows' "choose people to share with" window.
pub fn share_wizard(owner: HWND, path: &str) {
    use windows::Win32::System::LibraryLoader::*;
    unsafe {
        let Ok(m) = LoadLibraryW(windows_core::w!("ntshrui.dll")) else { return };
        if let Some(f) = GetProcAddress(m, windows_core::s!("ShowShareFolderUIW")) {
            let f: extern "system" fn(HWND, PCWSTR) -> windows_core::HRESULT = std::mem::transmute(f);
            let _ = f(owner, PCWSTR(wide(path).as_ptr()));
        }
    }
}

/// Give a folder another icon, or its usual one back.
pub fn set_folder_icon(path: &str, icon: Option<(&str, i32)>) -> Result<()> {
    let mut w = icon.map(|x| wide(x.0)).unwrap_or(vec![0]);
    let mut s = SHFOLDERCUSTOMSETTINGS {
        dwSize: size_of::<SHFOLDERCUSTOMSETTINGS>() as u32,
        dwMask: FCSM_ICONFILE,
        pszIconFile: windows_core::PWSTR(w.as_mut_ptr()),
        cchIconFile: 0,
        iIconIndex: icon.map_or(0, |x| x.1),
        ..Default::default()
    };
    unsafe {
        SHGetSetFolderCustomSettings(&mut s, PCWSTR(wide(path).as_ptr()), FCS_FORCEWRITE)?;
        SHChangeNotify(SHCNE_UPDATEITEM, SHCNF_PATHW, Some(wide(path).as_ptr() as _), None);
    }
    Ok(())
}

pub fn set_detail(path: &str, key: &PROPERTYKEY, text: &str) -> Result<()> {
    unsafe {
        let s: IPropertyStore =
            SHGetPropertyStoreFromParsingName(PCWSTR(wide(path).as_ptr()), None::<&IBindCtx>, GPS_READWRITE)?;
        let mut v = PROPVARIANT::default();
        if !text.trim().is_empty() {
            v = InitPropVariantFromStringAsVector(PCWSTR(wide(text).as_ptr()))?;
            PSCoerceToCanonicalValue(key, &mut v)?;
        }
        s.SetValue(key, &v)?;
        s.Commit()
    }
}

// ---------------------------------------------------------------- security

/// Name, access mask, applies to files as well as folders.
pub const RIGHTS: [(&str, u32); 5] = [
    ("Full control", 0x1f01ff),
    ("Modify", 0x1301bf),
    ("Read & execute", 0x1200a9),
    ("Read", 0x120089),
    ("Write", 0x100116),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Who {
    pub sid: Vec<u8>,
    pub name: String,
    /// Set on this item, and coming from the folder above.
    pub allow: u32,
    pub deny: u32,
    pub from_allow: u32,
    pub from_deny: u32,
}
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Security {
    pub owner: String,
    pub who: Vec<Who>,
    /// Does not take permissions from the folder above.
    pub protected: bool,
}

struct Desc(PSECURITY_DESCRIPTOR);
impl Drop for Desc {
    fn drop(&mut self) {
        unsafe {
            LocalFree(Some(HLOCAL(self.0.0)));
        }
    }
}

/// The user's identifier, which names their folder in each drive's bin.
pub fn my_sid() -> Option<String> {
    use windows::Win32::System::Threading::*;
    unsafe {
        let mut t = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut t).ok()?;
        let (mut b, mut n) = ([0u64; 32], 0);
        let ok = GetTokenInformation(t, TokenUser, Some(b.as_mut_ptr() as _), 256, &mut n);
        let _ = CloseHandle(t);
        ok.ok()?;
        let mut s = PWSTR::null();
        ConvertSidToStringSidW((*(b.as_ptr() as *const TOKEN_USER)).User.Sid, &mut s).ok()?;
        let out = s.to_string().ok();
        LocalFree(Some(HLOCAL(s.0 as _)));
        out
    }
}

fn account(sid: PSID) -> String {
    let (mut n, mut d) = ([0u16; 256], [0u16; 256]);
    let (mut nl, mut dl, mut u) = (256, 256, SID_NAME_USE::default());
    unsafe {
        if LookupAccountSidW(
            None,
            sid,
            Some(PWSTR(n.as_mut_ptr())),
            &mut nl,
            Some(PWSTR(d.as_mut_ptr())),
            &mut dl,
            &mut u,
        )
        .is_ok()
        {
            let (n, d) = (String::from_utf16_lossy(&n[..nl as usize]), String::from_utf16_lossy(&d[..dl as usize]));
            return if d.is_empty() || u == SidTypeWellKnownGroup { n } else { format!("{n} ({d})") };
        }
        let mut s = PWSTR::null();
        if ConvertSidToStringSidW(sid, &mut s).is_ok() {
            let t = s.to_string().unwrap_or_default();
            LocalFree(Some(HLOCAL(s.0 as _)));
            return t;
        }
    }
    "Unknown account".into()
}
fn sid_bytes(s: PSID) -> Vec<u8> {
    unsafe { std::slice::from_raw_parts(s.0 as *const u8, GetLengthSid(s) as usize).to_vec() }
}

fn acl_of(path: &str) -> Result<(Desc, *mut ACL, PSID)> {
    let w = engine::extended(path);
    let (mut sd, mut acl, mut owner) = (PSECURITY_DESCRIPTOR::default(), std::ptr::null_mut(), PSID::default());
    unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(w.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut acl),
            None,
            &mut sd,
        )
        .ok()?;
    }
    Ok((Desc(sd), acl, owner))
}

pub fn security(path: &str) -> Result<Security> {
    let (sd, acl, owner) = acl_of(path)?;
    let mut out = Security::default();
    unsafe {
        out.owner = account(owner);
        let (mut ctl, mut rev) = (0u16, 0);
        if GetSecurityDescriptorControl(sd.0, &mut ctl, &mut rev).is_ok() {
            out.protected = ctl & SE_DACL_PROTECTED.0 != 0;
        }
        let map = GENERIC_MAPPING {
            GenericRead: 0x120089,
            GenericWrite: 0x120116,
            GenericExecute: 0x1200a0,
            GenericAll: 0x1f01ff,
        };
        for i in 0..if acl.is_null() { 0 } else { (*acl).AceCount as u32 } {
            let mut p = std::ptr::null_mut();
            if GetAce(acl, i, &mut p).is_err() {
                continue;
            }
            let h = &*(p as *const ACE_HEADER);
            // 0 allow, 1 deny; others are for auditing or conditions. Entries
            // that only affect new items inside are not this item's rights.
            if h.AceType > 1 || h.AceFlags & 0x8 != 0 {
                continue;
            }
            let a = &*(p as *const ACCESS_ALLOWED_ACE);
            let sid = PSID(&a.SidStart as *const _ as _);
            let mut mask = a.Mask;
            MapGenericMask(&mut mask, &map);
            let b = sid_bytes(sid);
            let k = out.who.iter().position(|w| w.sid == b).unwrap_or_else(|| {
                out.who.push(Who { sid: b, name: account(sid), allow: 0, deny: 0, from_allow: 0, from_deny: 0 });
                out.who.len() - 1
            });
            let w = &mut out.who[k];
            *match (h.AceType, h.AceFlags & 0x10 != 0) {
                (0, false) => &mut w.allow,
                (0, true) => &mut w.from_allow,
                (_, false) => &mut w.deny,
                _ => &mut w.from_deny,
            } |= mask;
        }
    }
    Ok(out)
}

/// Tick or untick one right in a mask, keeping the weaker ones still ticked.
pub fn toggle(mask: u32, right: usize, on: bool) -> u32 {
    let m = RIGHTS[right].1;
    if on {
        return mask | m;
    }
    RIGHTS
        .iter()
        .enumerate()
        .filter(|(i, r)| *i != right && r.1 & m != m && mask & r.1 == r.1)
        .fold(0, |a, (_, r)| a | r.1)
}

pub fn find_account(name: &str) -> Result<Who> {
    let (mut sid, mut n) = (vec![0u8; 256], 256u32);
    let (mut d, mut dl, mut u) = ([0u16; 256], 256u32, SID_NAME_USE::default());
    let p = PSID(sid.as_mut_ptr() as _);
    unsafe {
        LookupAccountNameW(
            None,
            PCWSTR(wide(name).as_ptr()),
            Some(p),
            &mut n,
            Some(PWSTR(d.as_mut_ptr())),
            &mut dl,
            &mut u,
        )?
    };
    let sid = sid_bytes(p);
    Ok(Who { name: account(PSID(sid.as_ptr() as _)), sid, allow: RIGHTS[2].1, deny: 0, from_allow: 0, from_deny: 0 })
}

/// Set exactly these rights for the given accounts; others are left alone.
/// An account with no rights at all is taken off, also for what is inside.
pub fn set_security(path: &str, who: &[Who]) -> Result<()> {
    let dir = basic(path)?.dir;
    let (_sd, acl, _) = acl_of(path)?;
    if acl.is_null() {
        // No list means everyone has access; adding one entry would shut out all others.
        return Err(windows_core::Error::new(E_FAIL, "this item has no permission list to change"));
    }
    // Take out what these accounts have now. (Windows' own "revoke" leaves
    // denials behind.) `acl` is our private copy.
    // What an entry applied to stays as it was: this folder only, or all inside.
    let mut reach: std::collections::HashMap<(Vec<u8>, u8), u8> = Default::default();
    unsafe {
        for i in (0..(*acl).AceCount as u32).rev() {
            let mut p = std::ptr::null_mut();
            GetAce(acl, i, &mut p)?;
            let h = &*(p as *const ACE_HEADER);
            if h.AceType > 1 || h.AceFlags & 0x10 != 0 {
                continue; // inherited
            }
            let sid = sid_bytes(PSID(&(*(p as *const ACCESS_ALLOWED_ACE)).SidStart as *const _ as _));
            let Some(w) = who.iter().find(|w| w.sid == sid) else { continue };
            if h.AceFlags & 0x8 != 0 {
                // Only for items inside: not shown, so left alone, unless the account goes.
                if w.allow | w.deny == 0 {
                    DeleteAce(acl, i)?;
                }
                continue;
            }
            let (kind, f) = (h.AceType, h.AceFlags & 0x7);
            if reach.insert((sid, kind), f).is_some_and(|x| x != f) {
                return Err(windows_core::Error::new(
                    E_FAIL,
                    "this account has separate entries for the folder and for what is inside; change them in Windows' own advanced security window",
                ));
            }
            DeleteAce(acl, i)?;
        }
    }
    let mut made: Vec<*mut ACL> = vec![];
    let mut cur = acl as *const ACL;
    let mut run = || -> Result<()> {
        unsafe {
            for w in who {
                for (kind, mode, mask) in [(0, GRANT_ACCESS, w.allow), (1, DENY_ACCESS, w.deny)] {
                    if mask == 0 {
                        continue;
                    }
                    let mut e = EXPLICIT_ACCESS_W {
                        grfAccessPermissions: mask,
                        grfAccessMode: mode,
                        grfInheritance: match reach.get(&(w.sid.clone(), kind)) {
                            Some(f) => ACE_FLAGS(*f as u32),
                            None if dir => SUB_CONTAINERS_AND_OBJECTS_INHERIT,
                            None => NO_INHERITANCE,
                        },
                        Trustee: TRUSTEE_W::default(),
                    };
                    e.Trustee.TrusteeForm = TRUSTEE_IS_SID;
                    e.Trustee.ptstrName = PWSTR(w.sid.as_ptr() as _);
                    let mut next = std::ptr::null_mut();
                    SetEntriesInAclW(Some(&[e]), Some(cur), &mut next).ok()?;
                    made.push(next);
                    cur = next;
                }
            }
            let w = engine::extended(path);
            SetNamedSecurityInfoW(
                PCWSTR(w.as_ptr()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(cur),
                None,
            )
            .ok()
        }
    };
    let r = run();
    for m in made {
        unsafe {
            LocalFree(Some(HLOCAL(m as _)));
        }
    }
    r
}

// ---------------------------------------------------------------- programs

/// Who signed a file, checked against the certificates this PC trusts.
/// None when it carries no signature of its own.
pub fn signer(path: &str) -> Option<String> {
    use windows::Win32::Security::Cryptography::{CERT_NAME_SIMPLE_DISPLAY_TYPE, CertGetNameStringW};
    use windows::Win32::Security::WinTrust::*;
    let w = wide(path);
    unsafe {
        let mut f = WINTRUST_FILE_INFO {
            cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: PCWSTR(w.as_ptr()),
            ..Default::default()
        };
        let mut d = WINTRUST_DATA {
            cbStruct: size_of::<WINTRUST_DATA>() as u32,
            dwUIChoice: WTD_UI_NONE,
            fdwRevocationChecks: WTD_REVOKE_NONE,
            dwUnionChoice: WTD_CHOICE_FILE,
            dwStateAction: WTD_STATEACTION_VERIFY,
            dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL, // never goes online
            ..Default::default()
        };
        d.Anonymous.pFile = &mut f;
        let mut id = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let none = HWND(-1isize as _);
        let ok = WinVerifyTrust(none, &mut id, &mut d as *mut _ as _) == 0;
        let mut name = None;
        let p = WTHelperProvDataFromStateData(d.hWVTStateData);
        if !p.is_null() {
            let s = WTHelperGetProvSignerFromChain(p, 0, false, 0);
            if !s.is_null() {
                let c = WTHelperGetProvCertFromChain(s, 0);
                if !c.is_null() {
                    let mut b = [0u16; 256];
                    let n = CertGetNameStringW((*c).pCert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, None, Some(&mut b));
                    name = Some(String::from_utf16_lossy(&b[..n.saturating_sub(1) as usize]));
                }
            }
        }
        d.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(none, &mut id, &mut d as *mut _ as _);
        name.map(|n| if ok { n } else { format!("{n} (not valid)") })
    }
}

const LAYERS: PCWSTR = windows_core::w!(r"Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers");

/// Compatibility settings of a program for this user.
pub fn compat(path: &str) -> Vec<String> {
    use windows::Win32::System::Registry::*;
    let (mut b, mut n) = ([0u16; 512], 1024u32);
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            LAYERS,
            PCWSTR(wide(path).as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(b.as_mut_ptr() as _),
            Some(&mut n),
        )
    }
    .is_ok();
    let s = if ok { String::from_utf16_lossy(&b[..(n as usize / 2).saturating_sub(1)]) } else { String::new() };
    s.split_whitespace().filter(|x| *x != "~").map(Into::into).collect()
}
pub fn set_compat(path: &str, v: &[String]) -> Result<()> {
    use windows::Win32::System::Registry::*;
    let name = wide(path);
    unsafe {
        if v.is_empty() {
            let e = RegDeleteKeyValueW(HKEY_CURRENT_USER, LAYERS, PCWSTR(name.as_ptr()));
            return if e == ERROR_FILE_NOT_FOUND { Ok(()) } else { e.ok() };
        }
        let d = wide(&format!("~ {}", v.join(" ")));
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            LAYERS,
            PCWSTR(name.as_ptr()),
            REG_SZ.0,
            Some(d.as_ptr() as _),
            d.len() as u32 * 2,
        )
        .ok()
    }
}

// ---------------------------------------------------------------- archives

fn fail(e: impl ToString) -> windows_core::Error {
    windows_core::Error::new(E_FAIL, e.to_string())
}

/// Put items that share a folder into a new zip beside them. Returns its path.
pub fn zip(paths: &[String]) -> Result<String> {
    let bad = || windows_core::Error::from(E_INVALIDARG);
    let (dir, first) = shell::split(paths.first().ok_or_else(bad)?).ok_or_else(bad)?;
    let stem = if std::path::Path::new(&paths[0]).is_dir() {
        first.as_str()
    } else {
        first.rfind('.').filter(|&p| p > 0).map_or(first.as_str(), |p| &first[..p])
    };
    let out = shell::free_name(&dir, stem, ".zip");
    let r = write_zip(&out, paths);
    if r.is_err() {
        let _ = std::fs::remove_file(&out); // our own unfinished file
    }
    r.map(|_| out)
}

/// Pack into a .7z or .tar with Windows' own tar.
pub fn pack(paths: &[String], ext: &str) -> Result<String> {
    use std::os::windows::process::CommandExt;
    let bad = || windows_core::Error::from(E_INVALIDARG);
    let (dir, first) = shell::split(paths.first().ok_or_else(bad)?).ok_or_else(bad)?;
    let stem = if std::path::Path::new(&paths[0]).is_dir() {
        first.as_str()
    } else {
        first.rfind('.').filter(|&p| p > 0).map_or(first.as_str(), |p| &first[..p])
    };
    let out = shell::free_name(&dir, stem, ext);
    let exe = format!("{}\\System32\\tar.exe", std::env::var("SystemRoot").unwrap_or("C:\\Windows".into()));
    // A name may look like an option or a list of names.
    let names = paths
        .iter()
        .filter_map(|p| shell::split(p))
        .map(|x| if x.1.starts_with(['-', '@']) { format!("./{}", x.1) } else { x.1 });
    let r = std::process::Command::new(exe)
        .args(["-a", "-c", "-f", &out])
        .args(names)
        .current_dir(&dir)
        .creation_flags(0x0800_0000)
        .output()
        .map_err(fail)?;
    if !r.status.success() {
        let _ = std::fs::remove_file(&out); // our own unfinished file
        return Err(fail(String::from_utf8_lossy(&r.stderr).trim().to_string()));
    }
    Ok(out)
}

fn write_zip(out: &str, paths: &[String]) -> Result<()> {
    use ::zip::{CompressionMethod, DateTime, ZipWriter, write::SimpleFileOptions};
    let f = std::fs::File::create_new(out).map_err(fail)?;
    let mut z = ZipWriter::new(std::io::BufWriter::with_capacity(1 << 20, f));
    // (path, name inside the archive), folders before what is in them
    let mut todo: Vec<(String, String)> =
        paths.iter().rev().filter_map(|p| Some((p.clone(), shell::split(p)?.1))).collect();
    while let Some((p, name)) = todo.pop() {
        let e = |x: &dyn std::fmt::Display| fail(format!("{name}: {x}"));
        let b = basic(&p).map_err(|x| e(&x.message()))?;
        let t = local_time(b.modified)
            .and_then(|t| {
                DateTime::from_date_and_time(
                    t.wYear,
                    t.wMonth as u8,
                    t.wDay as u8,
                    t.wHour as u8,
                    t.wMinute as u8,
                    t.wSecond as u8,
                )
                .ok()
            })
            .unwrap_or_default();
        let o = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(t)
            .large_file(b.size >= u32::MAX as u64);
        if b.dir {
            z.add_directory(format!("{name}/"), o).map_err(|x| e(&x))?;
            if b.attrs & 0x400 != 0 && std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_symlink()) {
                continue; // a link to somewhere else
            }
            for k in std::fs::read_dir(&p).map_err(|x| e(&x))? {
                let k = k.map_err(|x| e(&x))?.file_name().to_string_lossy().into_owned();
                todo.push((shell::join(&p, &k), format!("{name}/{k}")));
            }
        } else {
            let mut f = std::fs::File::open(&p).map_err(|x| e(&x))?;
            z.start_file(name.as_str(), o).map_err(|x| e(&x))?;
            std::io::copy(&mut f, &mut z).map_err(|x| e(&x))?;
        }
    }
    use std::io::Write;
    z.finish().map_err(fail)?.flush().map_err(fail)
}

pub fn local_time(t: i64) -> Option<SYSTEMTIME> {
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let (mut u, mut l) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        FileTimeToSystemTime(&FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 }, &mut u).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &u, &mut l).ok()?;
    }
    Some(l)
}

/// Unpack an archive into a new folder beside it. Returns the folder.
pub fn unzip(path: &str) -> Result<String> {
    let (dir, name) = shell::split(path).ok_or_else(|| windows_core::Error::from(E_INVALIDARG))?;
    let out = shell::free_name(&dir, name.rfind('.').map_or(name.as_str(), |p| &name[..p]), "");
    if name.to_lowercase().ends_with(".zip") {
        let mut z =
            ::zip::ZipArchive::new(std::io::BufReader::new(std::fs::File::open(path).map_err(fail)?)).map_err(fail)?;
        // Checks each name, so nothing can land outside the new folder.
        z.extract(&out).map_err(fail)?;
    } else {
        std::fs::create_dir(&out).map_err(fail)?;
        if let Err(e) = untar(path, &out) {
            let _ = std::fs::remove_dir(&out); // only if nothing came out
            return Err(e);
        }
    }
    Ok(out)
}

/// Other formats go through tar.exe, the archive program that ships with
/// Windows. It misreads names outside the system's code page, so it is given
/// the archive under a plain name: a second link to the same file.
fn untar(path: &str, out: &str) -> Result<()> {
    use std::os::windows::process::CommandExt;
    let exe = format!("{}\\System32\\tar.exe", std::env::var("SystemRoot").unwrap_or(r"C:\Windows".into()));
    let link = shell::join(out, "swiftexplorer-source.tmp");
    let linked = std::fs::hard_link(path, &link).is_ok();
    let from = if linked { "swiftexplorer-source.tmp" } else { path };
    let r =
        std::process::Command::new(exe).args(["-x", "-f", from]).current_dir(out).creation_flags(0x0800_0000).output();
    if linked {
        let _ = std::fs::remove_file(&link);
    }
    let o = r.map_err(fail)?;
    if o.status.success() {
        Ok(())
    } else {
        Err(fail(String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or("the archive could not be read")))
    }
}

/// Where the user picks default programs; Windows allows no other way.
pub fn open_default_apps() {
    shell::run("ms-settings:defaultapps", "", "", "open");
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dir(n: &str) -> String {
        let d = std::env::temp_dir().join(format!("swx_info_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.to_str().unwrap().into()
    }
    #[test]
    fn rights_toggle_like_windows() {
        let full = toggle(0, 0, true);
        assert!(RIGHTS.iter().all(|r| full & r.1 == r.1));
        let no_full = toggle(full, 0, false);
        assert_eq!(no_full & RIGHTS[0].1, no_full);
        assert!(no_full & RIGHTS[0].1 != RIGHTS[0].1 && no_full & RIGHTS[1].1 == RIGHTS[1].1);
        // Without Read there can be no Full, Modify or Read & execute.
        assert_eq!(toggle(full, 3, false), RIGHTS[4].1);
    }
    #[test]
    fn attributes_unblock_and_count() {
        let d = dir("a");
        std::fs::create_dir(format!("{d}\\in")).unwrap();
        for (f, n) in [("one.txt", 10), ("in\\two.txt", 5000)] {
            std::fs::write(format!("{d}\\{f}"), vec![b'x'; n]).unwrap();
        }
        let f = format!("{d}\\one.txt");
        std::fs::write(format!("{f}:Zone.Identifier"), "[ZoneTransfer]\r\nZoneId=3").unwrap();
        let b = basic(&f).unwrap();
        assert!(b.blocked && b.size == 10 && !b.dir);
        unblock(&f).unwrap();
        set_attrs(&d, READONLY | HIDDEN, 0, true).unwrap();
        let b = basic(&f).unwrap();
        assert!(!b.blocked && b.attrs & 3 == 3);
        assert!(basic(&format!("{d}\\in\\two.txt")).unwrap().attrs & 3 == 3);
        set_attrs(&d, 0, READONLY | HIDDEN, true).unwrap();
        assert_eq!(basic(&f).unwrap().attrs & 3, 0);
        let c = count(std::slice::from_ref(&d), &AtomicBool::new(false), &|_| {});
        assert_eq!((c.files, c.folders, c.bytes, c.denied), (2, 1, 5010, 0));
        std::fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn permissions_change_and_restore() {
        let d = dir("s");
        let f = format!("{d}\\x.txt");
        std::fs::write(&f, "x").unwrap();
        let before = security(&f).unwrap();
        assert!(!before.owner.is_empty() && !before.who.is_empty());
        let mut g = find_account("Guest").or_else(|_| find_account("Everyone")).unwrap();
        (g.allow, g.deny) = (RIGHTS[3].1, 0x2);
        set_security(&f, &[g.clone()]).unwrap();
        let now = security(&f).unwrap();
        let w = now.who.iter().find(|w| w.sid == g.sid).unwrap();
        assert_eq!((w.allow, w.deny), (RIGHTS[3].1, 0x2));
        // Everyone else is untouched.
        assert!(before.who.iter().all(|b| now.who.contains(b)));
        (g.allow, g.deny) = (0, 0);
        set_security(&f, &[g]).unwrap();
        assert_eq!(security(&f).unwrap().who, before.who);
        std::fs::remove_dir_all(d).unwrap();
    }
    /// Entries for what is inside go with the account, and otherwise keep their reach.
    #[test]
    fn permissions_for_what_is_inside() {
        let d = dir("si");
        let ic = |a: &[&str]| {
            String::from_utf8_lossy(&std::process::Command::new("icacls").arg(&d).args(a).output().unwrap().stdout)
                .to_string()
        };
        let g = |v: &Security| v.who.iter().find(|w| w.sid == find_account("Guest").unwrap().sid).cloned();
        ic(&["/grant", "Guest:(R)"]);
        ic(&["/grant", "Guest:(OI)(CI)(IO)(F)"]);
        let mut w = g(&security(&d).unwrap()).unwrap();
        w.allow |= 0x2;
        set_security(&d, &[w.clone()]).unwrap();
        let now = ic(&[]);
        assert!(now.contains("(OI)(CI)(IO)(F)") && now.matches("Guest:").count() == 2, "{now}");
        assert!(!now.lines().any(|l| l.contains("Guest:(OI)(CI)(") && !l.contains("(IO)")), "{now}");
        (w.allow, w.deny) = (0, 0);
        set_security(&d, &[w]).unwrap();
        assert!(!ic(&[]).contains("Guest:"), "{}", ic(&[]));
        std::fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn details_read_and_write() {
        shell::com_init();
        let d = dir("d");
        // The smallest picture Windows can write: made by its own encoder.
        let f = format!("{d}\\p.jpg");
        std::fs::write(&f, include_bytes!("testdata/pixel.jpg")).unwrap();
        let t = std::time::Instant::now();
        let v = details(&f).unwrap();
        assert!(t.elapsed().as_secs() < 5);
        let title = v
            .iter()
            .find(|x| {
                x.key.is_some_and(|k| {
                    k.fmtid == windows_core::GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9) && k.pid == 2
                })
            })
            .expect("title is listed");
        assert!(title.editable && title.value.is_empty());
        set_detail(&f, &title.key.unwrap(), "Ünïcode 名").unwrap();
        assert!(details(&f).unwrap().iter().any(|x| x.key == title.key && x.value == "Ünïcode 名"));
        std::fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn shortcuts_and_archives() {
        shell::com_init();
        let d = dir("z");
        let f = format!("{d}\\-odd ünï 名.txt");
        std::fs::write(&f, "hello").unwrap();
        let l = make_link(&f).unwrap();
        let old = link(&l).unwrap();
        assert_eq!(old.target, f);
        let new = Link { args: "/a".into(), comment: "note".into(), show: 3, ..old.clone() };
        set_link(&l, &new, &old).unwrap();
        assert_eq!(link(&l).unwrap(), new);
        let z = zip(std::slice::from_ref(&f)).unwrap();
        let u = unzip(&z).unwrap();
        assert_ne!(u, z);
        let got: Vec<_> =
            std::fs::read_dir(&u).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert_eq!(got, ["-odd ünï 名.txt"]);
        assert_eq!(std::fs::read_to_string(shell::join(&u, &got[0])).unwrap(), "hello");
        // A folder tree, and a format that goes through tar.exe.
        std::fs::create_dir_all(format!("{d}\\tree\\empty")).unwrap();
        std::fs::write(format!("{d}\\tree\\n.txt"), vec![b'q'; 100_000]).unwrap();
        let z = zip(&[format!("{d}\\tree"), f.clone()]).unwrap();
        assert!(std::fs::metadata(&z).unwrap().len() < 5000);
        let u = unzip(&z).unwrap();
        assert!(std::path::Path::new(&format!("{u}\\tree\\empty")).is_dir());
        assert_eq!(std::fs::read(format!("{u}\\tree\\n.txt")).unwrap().len(), 100_000);
        let t = format!("{d}\\名.tar");
        let ok = std::process::Command::new("tar.exe")
            .args(["-c", "-f", "plain.tar", "tree"])
            .current_dir(&d)
            .status()
            .unwrap();
        assert!(ok.success());
        std::fs::rename(format!("{d}\\plain.tar"), &t).unwrap();
        let u = unzip(&t).unwrap();
        assert!(
            std::path::Path::new(&format!("{u}\\tree\\n.txt")).exists()
                && !std::path::Path::new(&format!("{u}\\swiftexplorer-source.tmp")).exists()
        );
        std::fs::remove_dir_all(d).unwrap();
    }
}
