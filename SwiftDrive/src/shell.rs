//! Explorer integration.
use std::path::Path;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows_core::{PCWSTR, w};

/// Open an address or a folder the way the user has it set up.
pub fn open(what: &str) {
    let t = crate::cf::wides(what);
    unsafe { ShellExecuteW(None, w!("open"), PCWSTR(t.as_ptr()), None, None, SW_SHOWNORMAL) };
}

/// Move to the Recycle Bin, without windows.
pub fn recycle(p: &Path) -> std::io::Result<()> {
    let mut from = crate::cf::wides(&p.to_string_lossy());
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT).0 as u16,
        ..Default::default()
    };
    let r = unsafe { SHFileOperationW(&mut op) };
    if r == 0 && !op.fAnyOperationsAborted.as_bool() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("Recycle Bin: error {r}")))
    }
}

/// Put text on the clipboard.
pub fn copy(t: &str) -> bool {
    use windows::Win32::Foundation::{GlobalFree, HANDLE};
    use windows::Win32::System::{DataExchange::*, Memory::*, Ole::CF_UNICODETEXT};
    let w = crate::cf::wides(t);
    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let ok = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2).ok().is_some_and(|g| {
            let p = GlobalLock(g) as *mut u16;
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            let _ = GlobalUnlock(g);
            let ok = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(g.0))).is_ok();
            if !ok {
                let _ = GlobalFree(Some(g));
            }
            ok
        });
        let _ = CloseClipboard();
        ok
    }
}

// ---------------------------------------------------------------- registration

fn sid() -> Result<String, String> {
    use windows::Win32::Foundation::*;
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::*;
    use windows::Win32::System::Threading::*;
    unsafe {
        let mut t = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut t).map_err(|e| e.to_string())?;
        let mut b = [0u64; 64];
        let mut n = 0;
        let r = GetTokenInformation(t, TokenUser, Some(b.as_mut_ptr() as _), 512, &mut n);
        let _ = CloseHandle(t);
        r.map_err(|e| e.to_string())?;
        let mut s = windows_core::PWSTR::null();
        ConvertSidToStringSidW((*(b.as_ptr() as *const TOKEN_USER)).User.Sid, &mut s).map_err(|e| e.to_string())?;
        let v = s.to_string().unwrap_or_default();
        LocalFree(Some(HLOCAL(s.0 as _)));
        Ok(v)
    }
}
fn root_id(root: &Path) -> Result<String, String> {
    // Several folders can be registered at once, so the ID depends on the folder.
    let k: String = crate::hash::of(root.to_string_lossy().to_lowercase().as_bytes())[..6]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(format!("SwiftDrive!{}!{k}", sid()?))
}

const VERBS: [(&str, &str, &str); 2] =
    [("link", "Copy OneDrive link", "imageres.dll,-5314"), ("web", "View online", "imageres.dll,-1043")];
const CLASSES: &str = r"Software\Classes\AllFilesystemObjects\shell";

fn reg(key: &str, name: Option<&str>, v: &str) -> Result<(), String> {
    use windows::Win32::System::Registry::*;
    let (k, n, d) = (crate::cf::wides(key), name.map(crate::cf::wides), crate::cf::wides(v));
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            n.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr())),
            REG_SZ.0,
            Some(d.as_ptr() as _),
            d.len() as u32 * 2,
        )
    }
    .ok()
    .map_err(|e| e.to_string())
}

/// Tell Explorer about the folder: navigation pane, status column, "Always keep"
/// and "Free up space" come from Windows itself once this is done.
pub fn register(root: &Path) -> Result<(), String> {
    use windows::Security::Cryptography::{BinaryStringEncoding, CryptographicBuffer};
    use windows::Storage::Provider::*;
    use windows::Storage::StorageFolder;
    use windows_core::HSTRING;
    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    if let Some(p) = crate::cf::provider(root)
        && p != "SwiftDrive"
    {
        return Err(format!("{} already belongs to {p}", root.display()));
    }
    let go = || -> windows_core::Result<()> {
        unsafe {
            let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
        }
        let i = StorageProviderSyncRootInfo::new()?;
        i.SetId(&HSTRING::from(root_id(root).unwrap_or_default()))?;
        i.SetPath(&StorageFolder::GetFolderFromPathAsync(&HSTRING::from(root.as_os_str()))?.join()?)?;
        i.SetDisplayNameResource(&HSTRING::from("SwiftDrive"))?;
        i.SetIconResource(&HSTRING::from(r"%SystemRoot%\system32\imageres.dll,-1043"))?;
        i.SetHydrationPolicy(StorageProviderHydrationPolicy::Progressive)?;
        i.SetHydrationPolicyModifier(StorageProviderHydrationPolicyModifier::AutoDehydrationAllowed)?;
        i.SetPopulationPolicy(StorageProviderPopulationPolicy::AlwaysFull)?;
        i.SetInSyncPolicy(
            StorageProviderInSyncPolicy::FileCreationTime
                | StorageProviderInSyncPolicy::DirectoryCreationTime
                | StorageProviderInSyncPolicy::FileLastWriteTime,
        )?;
        i.SetHardlinkPolicy(StorageProviderHardlinkPolicy::Allowed)?;
        i.SetShowSiblingsAsGroup(false)?;
        i.SetVersion(&HSTRING::from(env!("CARGO_PKG_VERSION")))?;
        i.SetAllowPinning(true)?;
        i.SetProtectionMode(StorageProviderProtectionMode::Personal)?;
        i.SetContext(&CryptographicBuffer::ConvertStringToBinary(
            &HSTRING::from("SwiftDrive"),
            BinaryStringEncoding::Utf8,
        )?)?;
        StorageProviderSyncRootManager::Register(&i)
    };
    go().map_err(|e| e.to_string())?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?.with_file_name("swiftdrive.exe");
    for (v, text, icon) in VERBS {
        let k = format!(r"{CLASSES}\SwiftDrive.{v}");
        reg(&k, None, text)?;
        reg(&k, Some("Icon"), icon)?;
        reg(&k, Some("MultiSelectModel"), "Single")?;
        reg(&k, Some("AppliesTo"), &format!("System.ItemPathDisplay:~<\"{}\\\"", root.display()))?;
        reg(&format!(r"{k}\command"), None, &format!("\"{}\" {v} \"%1\"", exe.display()))?;
    }
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    Ok(())
}

pub fn unregister(root: &Path) -> Result<(), String> {
    use windows::Win32::System::Registry::*;
    let r = windows::Storage::Provider::StorageProviderSyncRootManager::Unregister(&windows_core::HSTRING::from(
        root_id(root)?,
    ));
    for (v, _, _) in VERBS {
        let k = crate::cf::wides(&format!(r"{CLASSES}\SwiftDrive.{v}"));
        let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr())) };
    }
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    r.map_err(|e| e.to_string())
}

pub fn autostarts() -> bool {
    use windows::Win32::System::Registry::*;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Run"),
            w!("SwiftDrive"),
            RRF_RT_REG_SZ,
            None,
            None,
            None,
        )
    }
    .is_ok()
}
pub fn autostart(on: bool) -> Result<(), String> {
    use windows::Win32::System::Registry::*;
    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    let exe = std::env::current_exe().map_err(|e| e.to_string())?.with_file_name("swiftdrive.exe");
    if on {
        return reg(RUN, Some("SwiftDrive"), &format!("\"{}\"", exe.display()));
    }
    let k = crate::cf::wides(RUN);
    let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), w!("SwiftDrive")) };
    Ok(())
}
