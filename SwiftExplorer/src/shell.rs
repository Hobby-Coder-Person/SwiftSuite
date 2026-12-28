//! Bridge to the Windows shell: context menus, copy engine, clipboard, drag and
//! drop, icons and virtual folders. Installed extensions keep working because
//! these are the same interfaces Explorer uses.
use crate::engine::{ATTR_DIR, ATTR_HIDDEN, Entry, Listing, wide};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemServices::*;
use windows::Win32::UI::Shell::Common::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{GUID, HRESULT, Interface, PCSTR, PCWSTR, PWSTR, Ref, Result, implement, w};

/// Owned absolute (or child) item id list.
pub struct Pidl(pub *mut ITEMIDLIST);
unsafe impl Send for Pidl {}
unsafe impl Sync for Pidl {}
impl Drop for Pidl {
    fn drop(&mut self) {
        unsafe { ILFree(Some(self.0)) }
    }
}
impl Clone for Pidl {
    fn clone(&self) -> Self {
        Pidl(if self.0.is_null() { self.0 } else { unsafe { ILClone(self.0) } })
    }
}
impl Pidl {
    pub fn parse(path: &str) -> Result<Pidl> {
        let one = |s: &str| {
            let mut p = std::ptr::null_mut();
            unsafe { SHParseDisplayName(PCWSTR(wide(s).as_ptr()), None::<&IBindCtx>, &mut p, 0, None) }.map(|_| Pidl(p))
        };
        // Folders outside the desktop's own children (Home) need the shell: form.
        one(path).or_else(|e| if path.starts_with("::") { one(&format!("shell:{path}")) } else { Err(e) })
    }
    /// Step by step from the desktop. `parse` takes a short cut to Downloads and
    /// the like, and Windows does not see that the two are the same place.
    pub fn parse_long(path: &str) -> Result<Pidl> {
        if path.starts_with("::") {
            return Self::parse(path);
        }
        let mut p = std::ptr::null_mut();
        unsafe {
            SHGetDesktopFolder()?.ParseDisplayName(
                HWND::default(),
                None,
                PCWSTR(wide(path).as_ptr()),
                None,
                &mut p,
                std::ptr::null_mut(),
            )
        }
        .map(|_| Pidl(p))
    }
    pub fn item(&self) -> Result<IShellItem> {
        unsafe { SHCreateItemFromIDList(self.0) }
    }
    pub fn name(&self, kind: SIGDN) -> Option<String> {
        unsafe { SHGetNameFromIDList(self.0, kind).ok().map(take) }
    }
}

/// Names and places from below the desktop down to `path`.
pub fn way_to(path: &str) -> Option<Vec<(String, String)>> {
    let p = Pidl::parse(path).ok()?;
    let mut out = vec![];
    loop {
        // An empty list is the desktop itself.
        if unsafe { (*p.0).mkid.cb } == 0 {
            break;
        }
        let full = p.name(SIGDN_DESKTOPABSOLUTEPARSING)?;
        out.push((p.name(SIGDN_NORMALDISPLAY)?, full));
        if !unsafe { ILRemoveLastID(Some(p.0)) }.as_bool() {
            break;
        }
    }
    if let Some(l) = out.first_mut() {
        l.1 = path.into(); // as it was asked for
    }
    out.reverse();
    Some(out)
}
/// What Windows' own tip says of an item.
pub fn info_tip(path: &str) -> Option<String> {
    let q: IQueryInfo = unsafe { Pidl::parse(path).ok()?.item().ok()?.BindToHandler(None, &BHID_SFUIObject) }.ok()?;
    let s = take(unsafe { q.GetInfoTip(QITIPF_USESLOWTIP) }.ok()?);
    Some(s.replace("\r\n", "\n").trim().to_string()).filter(|s| !s.is_empty())
}
/// Windows opens items with one click when it is set so.
pub fn one_click() -> bool {
    let mut s = SHELLSTATEA::default();
    unsafe { SHGetSetSettings(Some(&mut s), SSF_DOUBLECLICKINWEBVIEW, false) };
    s._bitfield1 & 1 << 5 == 0
}
/// Fonts have to be installed, which copying does not do.
pub fn is_fonts(path: &str) -> bool {
    known_folder(&FOLDERID_Fonts).is_some_and(|f| f.eq_ignore_ascii_case(path.trim_end_matches('\\')))
}
/// A real folder, not an archive that can be opened like one.
pub fn is_folder(p: &Pidl) -> bool {
    p.item()
        .and_then(|i| unsafe { i.GetAttributes(SFGAO_FOLDER | SFGAO_STREAM) })
        .is_ok_and(|a| a.contains(SFGAO_FOLDER) && !a.contains(SFGAO_STREAM))
}

/// Convert and free a CoTaskMem string.
pub fn take(p: PWSTR) -> String {
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

pub fn com_init() {
    unsafe {
        let _ = OleInitialize(None);
    }
}

pub fn item_from_path(path: &str) -> Result<IShellItem> {
    unsafe { SHCreateItemFromParsingName(PCWSTR(wide(path).as_ptr()), None::<&IBindCtx>) }
}

pub fn known_folder(id: &GUID) -> Option<String> {
    unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok().map(take) }
}

/// This program's own icon, for windows.
pub fn app_icon(small: bool) -> HICON {
    let s = unsafe { GetSystemMetrics(if small { SM_CXSMICON } else { SM_CXICON }) };
    let m = unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None) }.unwrap_or_default();
    unsafe { LoadImageW(Some(m.into()), PCWSTR(1 as _), IMAGE_ICON, s, s, LR_SHARED) }
        .map_or(HICON::default(), |h| HICON(h.0))
}

pub fn reg_text(key: &str, name: &str) -> Option<String> {
    let mut b = [0u16; 1024];
    let mut n = size_of_val(&b) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(wide(key).as_ptr()),
            PCWSTR(wide(name).as_ptr()),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            None,
            Some(b.as_mut_ptr() as _),
            Some(&mut n),
        )
    };
    r.is_ok().then(|| String::from_utf16_lossy(&b[..(n as usize / 2).saturating_sub(1)])).filter(|s| !s.is_empty())
}
fn reg_keys(key: &str) -> Vec<String> {
    let mut out = vec![];
    unsafe {
        let mut h = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(wide(key).as_ptr()), None, KEY_READ, &mut h).is_err() {
            return out;
        }
        for i in 0.. {
            let mut b = [0u16; 256];
            let mut n = 256;
            if RegEnumKeyExW(h, i, Some(PWSTR(b.as_mut_ptr())), &mut n, None, None, None, None).is_err() {
                break;
            }
            out.push(String::from_utf16_lossy(&b[..n as usize]));
        }
        let _ = RegCloseKey(h);
    }
    out
}

/// Folders that OneDrive, Dropbox, Google Drive and the like put in Explorer's
/// tree, with their names there.
pub fn cloud_roots() -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> =
        reg_keys(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace")
            .iter()
            .filter_map(|id| {
                let k = format!(r"Software\Classes\CLSID\{id}");
                let mut on = 0u32;
                let mut n = 4u32;
                let r = unsafe {
                    RegGetValueW(
                        HKEY_CURRENT_USER,
                        PCWSTR(wide(&k).as_ptr()),
                        w!("System.IsPinnedToNameSpaceTree"),
                        RRF_RT_REG_DWORD,
                        None,
                        Some(&mut on as *mut _ as _),
                        Some(&mut n),
                    )
                };
                let path = reg_text(&format!(r"{k}\Instance\InitPropertyBag"), "TargetFolderPath")?;
                (r.is_ok() && on == 1)
                    .then(|| (reg_text(&k, "").unwrap_or_else(|| path.rsplit('\\').next().unwrap_or("").into()), path))
            })
            .collect();
    for k in ["OneDriveConsumer", "OneDriveCommercial", "OneDrive"] {
        if let Ok(p) = std::env::var(k)
            && !p.is_empty()
            && !v.iter().any(|x| x.1.eq_ignore_ascii_case(&p))
        {
            v.push((p.rsplit('\\').next().unwrap_or("OneDrive").into(), p));
        }
    }
    tell_apart(&mut v);
    v
}
/// One program can sync several folders under the same name.
fn tell_apart(v: &mut [(String, String)]) {
    let names: Vec<String> = v.iter().map(|x| x.0.clone()).collect();
    for x in v.iter_mut().filter(|x| names.iter().filter(|n| **n == x.0).count() > 1) {
        x.0 = format!("{} ({})", x.0, x.1.trim_end_matches('\\').rsplit('\\').next().unwrap_or(&x.1));
    }
}

/// Whether a Linux system is installed, for its place in the tree.
pub fn has_linux() -> bool {
    reg_keys(r"Software\Microsoft\Windows\CurrentVersion\Lxss").iter().any(|k| k.starts_with('{'))
}

/// The firewall's "Network Discovery" group for the network in use.
pub fn net_visible() -> Result<bool> {
    use windows::Win32::NetworkManagement::WindowsFirewall::*;
    unsafe {
        let p: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_ALL)?;
        Ok(p.get_IsRuleGroupCurrentlyEnabled(&windows_core::BSTR::from("@FirewallAPI.dll,-32752"))?.as_bool())
    }
}

// ---------------------------------------------------------------- virtual folders

#[derive(Clone)]
pub struct VirtualItem {
    pub pidl: Pidl,
    /// Parsing name: a file system path when `is_fs`.
    pub parse: String,
    pub is_fs: bool,
    pub folder: bool,
    pub type_name: String,
    /// Free / total bytes for drives.
    pub space: Option<(u64, u64)>,
    /// Values of the extra columns asked for.
    pub props: Vec<(u8, crate::columns::Val)>,
    /// On Home: put there by the user, not by use.
    pub pinned: bool,
}

const PKEY_SIZE: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac), pid: 12 };
const PKEY_TYPE: PROPERTYKEY = PROPERTYKEY { fmtid: PKEY_SIZE.fmtid, pid: 4 };
const PKEY_MODIFIED: PROPERTYKEY = PROPERTYKEY { fmtid: PKEY_SIZE.fmtid, pid: 14 };
const PKEY_CAPACITY: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0x9b174b35_40ff_11d2_a27e_00c04fc30871), pid: 3 };
const PKEY_FREE: PROPERTYKEY = PROPERTYKEY { fmtid: PKEY_CAPACITY.fmtid, pid: 2 };

/// List any shell folder that is not a plain directory: This PC, Recycle Bin,
/// Network, Home, zip archives, phones.
pub fn list_virtual(pidl: &Pidl) -> Result<(Listing, Vec<VirtualItem>)> {
    let mut l = Listing::default();
    let mut v = Vec::new();
    each_virtual(pidl, &[], &mut |n, e, i| {
        l.push(n, e);
        v.push(i);
        true
    })?;
    Ok((l, v))
}

/// The same, one at a time as they are found, until `f` returns false.
/// Finding computers on the network takes half a minute.
pub fn each_virtual(pidl: &Pidl, cols: &[u8], f: &mut dyn FnMut(&[u16], Entry, VirtualItem) -> bool) -> Result<()> {
    let home = pidl.name(SIGDN_DESKTOPABSOLUTEPARSING).as_deref() == Some(crate::model::HOME);
    let pin = home.then(|| crate::columns::key_of("System.Home.IsPinned")).flatten();
    unsafe {
        let en: IEnumShellItems = pidl.item()?.BindToHandler(None::<&IBindCtx>, &BHID_EnumItems)?;
        loop {
            let mut got = [None];
            let mut n = 0;
            if en.Next(&mut got, Some(&mut n)).is_err() || n == 0 {
                break;
            }
            let Some(it) = got[0].take() else { break };
            let name = it.GetDisplayName(SIGDN_NORMALDISPLAY).map(take).unwrap_or_default();
            let parse = it.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING).map(take).unwrap_or_default();
            let a = it.GetAttributes(SFGAO_FOLDER | SFGAO_FILESYSTEM | SFGAO_HIDDEN | SFGAO_STREAM).unwrap_or_default();
            // Archives are folders and streams at once; treat them as files here.
            let folder = a.contains(SFGAO_FOLDER) && !a.contains(SFGAO_STREAM);
            let mut e = Entry {
                attrs: if folder { ATTR_DIR } else { 0 } | if a.contains(SFGAO_HIDDEN) { ATTR_HIDDEN } else { 0 },
                ..Default::default()
            };
            let (mut space, mut pinned) = (None, false);
            let (mut type_name, mut props) = (String::new(), vec![]);
            if let Ok(i2) = it.cast::<IShellItem2>() {
                e.size = i2.GetUInt64(&PKEY_SIZE).unwrap_or(0);
                if let Ok(t) = i2.GetFileTime(&PKEY_MODIFIED) {
                    e.modified = (t.dwHighDateTime as i64) << 32 | t.dwLowDateTime as i64;
                }
                type_name = i2.GetString(&PKEY_TYPE).map(take).unwrap_or_default();
                pinned = pin.is_some_and(|k| i2.GetBool(&k).is_ok_and(|b| b.as_bool()));
                props = crate::columns::of_item(&i2, cols, !a.contains(SFGAO_FILESYSTEM));
                if parse.len() == 3 && parse.ends_with(":\\") {
                    space = i2.GetUInt64(&PKEY_CAPACITY).ok().map(|c| (i2.GetUInt64(&PKEY_FREE).unwrap_or(0), c));
                }
            }
            let Ok(id) = SHGetIDListFromObject(&it) else { continue };
            if !f(
                &name.encode_utf16().collect::<Vec<_>>(),
                e,
                VirtualItem {
                    pidl: Pidl(id),
                    parse,
                    is_fs: a.contains(SFGAO_FILESYSTEM),
                    folder: a.contains(SFGAO_FOLDER),
                    type_name,
                    space,
                    props,
                    pinned,
                },
            ) {
                break;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- selections

/// Absolute id lists for a selection. File children are parsed through their
/// parent folder with prepared find data, so no per-file disk access is needed.
pub fn pidls_in(folder: &str, items: &[(String, u32)]) -> Vec<Pidl> {
    let slow = || items.iter().filter_map(|(n, _)| Pidl::parse(&join(folder, n)).ok()).collect();
    let Ok(parent) = Pidl::parse(folder) else { return slow() };
    unsafe {
        let Ok(sf) = parent.item().and_then(|i| i.BindToHandler::<_, IShellFolder>(None::<&IBindCtx>, &BHID_SFObject))
        else {
            return slow();
        };
        items
            .iter()
            .filter_map(|(n, _)| {
                if n.contains('\\') {
                    return Pidl::parse(&join(folder, n)).ok();
                }
                let mut c = std::ptr::null_mut();
                let mut a = 0u32;
                sf.ParseDisplayName(HWND::default(), None::<&IBindCtx>, PCWSTR(wide(n).as_ptr()), None, &mut c, &mut a)
                    .ok()?;
                let abs = ILCombine(Some(parent.0), Some(c));
                ILFree(Some(c));
                Some(Pidl(abs))
            })
            .collect()
    }
}

pub fn join(folder: &str, name: &str) -> String {
    if folder.ends_with('\\') { format!("{folder}{name}") } else { format!("{folder}\\{name}") }
}

/// A path in `dir` that is not taken: "a.zip", "a (2).zip", ...
pub fn free_name(dir: &str, stem: &str, ext: &str) -> String {
    (1..)
        .map(|n| join(dir, &if n == 1 { format!("{stem}{ext}") } else { format!("{stem} ({n}){ext}") }))
        .find(|p| std::fs::symlink_metadata(p).is_err())
        .unwrap()
}

pub fn array_of(p: &[Pidl]) -> Result<IShellItemArray> {
    let v: Vec<*const ITEMIDLIST> = p.iter().map(|p| p.0 as *const _).collect();
    unsafe { SHCreateShellItemArrayFromIDLists(&v) }
}

pub fn data_object(p: &[Pidl]) -> Result<IDataObject> {
    unsafe { array_of(p)?.BindToHandler(None::<&IBindCtx>, &BHID_DataObject) }
}

// ---------------------------------------------------------------- clipboard

fn cf_drop_effect() -> u16 {
    unsafe { RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT) as u16 }
}

fn global_u32(v: u32) -> Result<HGLOBAL> {
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, 4)?;
        *(GlobalLock(h) as *mut u32) = v;
        let _ = GlobalUnlock(h);
        Ok(h)
    }
}

pub fn clip_set(p: &[Pidl], cut: bool) -> Result<()> {
    let d = data_object(p)?;
    let eff = if cut { DROPEFFECT_MOVE.0 } else { DROPEFFECT_COPY.0 | DROPEFFECT_LINK.0 };
    let fe = FORMATETC {
        cfFormat: cf_drop_effect(),
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let st = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: global_u32(eff)? },
        pUnkForRelease: std::mem::ManuallyDrop::new(None),
    };
    unsafe {
        d.SetData(&fe, &st, true)?;
        OleSetClipboard(&d)
    }
}

pub fn clip_text(s: &str) {
    let w = wide(s);
    unsafe {
        if OpenClipboard(None).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(h) = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2) {
            std::ptr::copy_nonoverlapping(w.as_ptr(), GlobalLock(h) as *mut u16, w.len());
            let _ = GlobalUnlock(h);
            let _ = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(h.0)));
        }
        let _ = CloseClipboard();
    }
}

/// Plain files on a data object, if that is what it holds.
pub fn files_of(d: &IDataObject) -> Vec<String> {
    let fe = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let mut out = Vec::new();
    unsafe {
        if let Ok(mut st) = d.GetData(&fe) {
            let h = HDROP(st.u.hGlobal.0);
            for i in 0..DragQueryFileW(h, u32::MAX, None) {
                let mut b = vec![0u16; DragQueryFileW(h, i, None) as usize + 1];
                let n = DragQueryFileW(h, i, Some(&mut b)) as usize;
                out.push(String::from_utf16_lossy(&b[..n]));
            }
            ReleaseStgMedium(&mut st);
        }
    }
    out
}

/// Files on the clipboard and whether they were cut.
pub fn clip_files() -> Option<(Vec<String>, bool)> {
    unsafe {
        let d = OleGetClipboard().ok()?;
        let f = files_of(&d);
        let cut = was_cut(&d);
        (!f.is_empty()).then_some((f, cut))
    }
}

/// The names of what a data object holds, also of things that are not files.
pub fn names_of(d: &IDataObject) -> Vec<String> {
    unsafe {
        let Ok(a) = SHCreateShellItemArrayFromDataObject::<_, IShellItemArray>(d) else { return vec![] };
        (0..a.GetCount().unwrap_or(0))
            .filter_map(|i| a.GetItemAt(i).ok()?.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING).ok().map(take))
            .collect()
    }
}
/// The same for the clipboard, and whether they were cut.
pub fn clip_names() -> Option<(Vec<String>, bool)> {
    let d = unsafe { OleGetClipboard() }.ok()?;
    let v = names_of(&d);
    (!v.is_empty()).then(|| (v, was_cut(&d)))
}
fn was_cut(d: &IDataObject) -> bool {
    let fe = FORMATETC {
        cfFormat: cf_drop_effect(),
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let mut cut = false;
    unsafe {
        if let Ok(mut st) = d.GetData(&fe) {
            let p = GlobalLock(st.u.hGlobal) as *const u32;
            if !p.is_null() {
                cut = *p & DROPEFFECT_MOVE.0 != 0;
                let _ = GlobalUnlock(st.u.hGlobal);
            }
            ReleaseStgMedium(&mut st);
        }
    }
    cut
}

/// An item with the look of its type, though there is no such file.
pub fn pretend(ext: &str) -> Result<Pidl> {
    if ext == "\\" {
        return Pidl::parse(&std::env::var("SystemRoot").unwrap_or(r"C:\Windows".into()));
    }
    let p = unsafe { SHSimpleIDListFromPath(PCWSTR(wide(&format!("C:\\file{ext}")).as_ptr())) };
    if p.is_null() { Err(E_FAIL.into()) } else { Ok(Pidl(p)) }
}

pub fn clip_has_files() -> bool {
    unsafe {
        IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok()
            || IsClipboardFormatAvailable(RegisterClipboardFormatW(CFSTR_SHELLIDLIST)).is_ok()
            || IsClipboardFormatAvailable(RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW)).is_ok()
    }
}

// ---------------------------------------------------------------- context menus

const FIRST: u32 = 0x100;
const CMIC_MASK_UNICODE: u32 = 0x4000;

pub fn verb_of(cm: &IContextMenu, id: u32) -> String {
    let mut b = [0u16; 128];
    unsafe {
        let _ = cm.GetCommandString(id as usize, GCS_VERBW, None, windows_core::PSTR(b.as_mut_ptr() as _), 128);
    }
    let n = b.iter().position(|&c| c == 0).unwrap_or(0);
    String::from_utf16_lossy(&b[..n]).to_lowercase()
}

pub fn invoke(cm: &IContextMenu, hwnd: HWND, id: u32, dir: Option<&str>) -> Result<()> {
    let key = |k: i32| unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(k) } < 0;
    let mut mask = CMIC_MASK_UNICODE;
    if key(0x10) {
        mask |= CMIC_MASK_SHIFT_DOWN;
    }
    if key(0x11) {
        mask |= CMIC_MASK_CONTROL_DOWN;
    }
    let dirw = dir.map(wide);
    let ci = CMINVOKECOMMANDINFOEX {
        cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        fMask: mask,
        hwnd,
        lpVerb: PCSTR(id as usize as _),
        lpVerbW: PCWSTR(id as usize as _),
        lpDirectoryW: PCWSTR(dirw.as_ref().map_or(std::ptr::null(), |d| d.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { cm.InvokeCommand(&ci as *const _ as *const CMINVOKECOMMANDINFO) }
}

/// Run a canonical verb ("properties", "runas", ...) on a selection, menu unseen.
pub fn invoke_verb(hwnd: HWND, p: &[Pidl], verb: &str) -> Result<()> {
    unsafe {
        let cm: IContextMenu = array_of(p)?.BindToHandler(None::<&IBindCtx>, &BHID_SFUIObject)?;
        let menu = CreatePopupMenu()?;
        let r = cm.QueryContextMenu(menu, 0, FIRST, 0x7fff, CMF_EXTENDEDVERBS).ok().and_then(|_| {
            let mut a = verb.as_bytes().to_vec();
            a.push(0);
            let w = wide(verb);
            let ci = CMINVOKECOMMANDINFOEX {
                cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                fMask: CMIC_MASK_UNICODE,
                hwnd,
                lpVerb: PCSTR(a.as_ptr()),
                lpVerbW: PCWSTR(w.as_ptr()),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            cm.InvokeCommand(&ci as *const _ as *const CMINVOKECOMMANDINFO)
        });
        let _ = DestroyMenu(menu);
        r
    }
}

/// Take a folder off Home, whether it was pinned or is there from use. Only
/// Home's own entry can do this: a drive found by its path is the one in This
/// PC, which offers no more than to pin it.
pub fn unpin(path: &str) -> Result<()> {
    let mut entry = None;
    each_virtual(&Pidl::parse(crate::model::HOME)?, &[], &mut |_, _, v| {
        if v.folder && v.parse.trim_end_matches('\\').eq_ignore_ascii_case(path.trim_end_matches('\\')) {
            entry = Some(v.pidl);
        }
        entry.is_none()
    })?;
    let e = [entry.ok_or_else(|| windows_core::Error::new(E_FAIL, "This folder is not on Home."))?];
    invoke_verb(HWND::default(), &e, "unpinfromhome").or_else(|_| invoke_verb(HWND::default(), &e, "removefromhome"))
}

pub fn open(hwnd: HWND, p: &Pidl, dir: Option<&str>) -> Result<()> {
    let d = dir.map(wide);
    let mut i = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_IDLIST,
        hwnd,
        lpIDList: p.0 as _,
        lpDirectory: PCWSTR(d.as_ref().map_or(std::ptr::null(), |d| d.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut i) }
}

pub fn run(file: &str, args: &str, dir: &str, verb: &str) {
    let _ = started(file, args, dir, verb);
}
/// The same, and whether it worked.
pub fn started(file: &str, args: &str, dir: &str, verb: &str) -> bool {
    unsafe {
        ShellExecuteW(
            None,
            PCWSTR(wide(verb).as_ptr()),
            PCWSTR(wide(file).as_ptr()),
            PCWSTR(wide(args).as_ptr()),
            PCWSTR(wide(dir).as_ptr()),
            SW_SHOWNORMAL,
        )
    }
    .0 as usize
        > 32
}

// ---------------------------------------------------------------- file operations

pub enum Op {
    Copy {
        items: Vec<Pidl>,
        to: String,
    },
    Move {
        items: Vec<Pidl>,
        to: String,
    },
    Delete {
        items: Vec<Pidl>,
        permanent: bool,
    },
    Rename(Vec<(Pidl, String)>),
    /// Create a folder, or an empty file when `file` is set.
    New {
        dir: String,
        name: String,
        file: bool,
    },
    /// Reverse an earlier operation.
    Undo(Vec<Undo>),
    /// Copy things by name where a zip or a phone is on either side.
    Take {
        items: Vec<String>,
        to: String,
        cut: bool,
    },
    /// Unpack a whole zip into the new folder `to`.
    Unzip {
        zip: String,
        to: String,
    },
    /// Change a zip; `ask` is what will be gone for good.
    Zip {
        zip: String,
        edit: crate::archive::Edit,
        ask: Vec<String>,
        made: Vec<String>,
    },
}

/// How to reverse one completed step.
#[derive(Clone, Debug, PartialEq)]
pub enum Undo {
    /// Move `at` back to folder `dir` as `name` (undoes moves, renames, recycling).
    MoveBack { at: String, dir: String, name: String },
    /// Recycle something that was created (undoes copies and new folders).
    Remove { at: String },
}

pub struct OpDone {
    pub undo: Vec<Undo>,
    /// Paths created, for selecting afterwards.
    pub created: Vec<String>,
    pub error: Option<windows_core::Error>,
}

#[implement(IFileOperationProgressSink)]
struct Sink(Arc<Mutex<(Vec<Undo>, Vec<String>)>>, Option<Arc<Mutex<Guard>>>);

/// Watches a silent recycle: what is done, and what Windows would not recycle.
#[derive(Default)]
struct Guard {
    cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    done: std::collections::HashSet<String>,
    refused: std::collections::HashSet<String>,
    failed: Vec<(String, HRESULT)>,
}

fn path_of(i: &Ref<IShellItem>) -> Option<String> {
    unsafe { i.as_ref()?.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING).ok().map(take) }
}
pub fn split(p: &str) -> Option<(String, String)> {
    let (d, n) = p.rsplit_once('\\')?;
    Some((if d.ends_with(':') { format!("{d}\\") } else { d.to_string() }, n.to_string()))
}

impl Sink_Impl {
    fn moved(&self, hr: HRESULT, from: Option<String>, to: Option<String>) {
        if let (true, Some(from), Some(at)) = (hr.is_ok(), from, to)
            && let Some((dir, name)) = split(&from)
        {
            self.0.lock().unwrap().0.push(Undo::MoveBack { at, dir, name });
        }
    }
    fn created(&self, hr: HRESULT, new: Option<String>) {
        if let (true, Some(at)) = (hr.is_ok(), new) {
            let mut s = self.0.lock().unwrap();
            s.0.push(Undo::Remove { at: at.clone() });
            s.1.push(at);
        }
    }
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostRenameItem(&self, _: u32, i: Ref<IShellItem>, _: &PCWSTR, hr: HRESULT, new: Ref<IShellItem>) -> Result<()> {
        let to = path_of(&new);
        if let (true, Some(t)) = (hr.is_ok(), &to) {
            self.0.lock().unwrap().1.push(t.clone());
        }
        self.moved(hr, path_of(&i), to);
        Ok(())
    }
    fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        i: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        hr: HRESULT,
        new: Ref<IShellItem>,
    ) -> Result<()> {
        let to = path_of(&new);
        if let (true, Some(t)) = (hr.is_ok(), &to) {
            self.0.lock().unwrap().1.push(t.clone());
        }
        self.moved(hr, path_of(&i), to);
        Ok(())
    }
    fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        hr: HRESULT,
        new: Ref<IShellItem>,
    ) -> Result<()> {
        self.created(hr, path_of(&new));
        Ok(())
    }
    fn PreDeleteItem(&self, flags: u32, i: Ref<IShellItem>) -> Result<()> {
        let Some(g) = &self.1 else { return Ok(()) };
        let mut g = g.lock().unwrap();
        if g.cancel.as_ref().is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(E_ABORT.into());
        }
        // Without this flag the item would be destroyed, not recycled.
        const TSF_DELETE_RECYCLE_IF_POSSIBLE: u32 = 0x80;
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE == 0 {
            if let Some(p) = path_of(&i) {
                g.refused.insert(p.to_lowercase());
            }
            return Err(E_ABORT.into());
        }
        Ok(())
    }
    fn PostDeleteItem(&self, _: u32, i: Ref<IShellItem>, hr: HRESULT, new: Ref<IShellItem>) -> Result<()> {
        // `new` is the item inside the recycle bin; absent for permanent deletes.
        if let (Some(g), Some(p)) = (&self.1, path_of(&i)) {
            let mut g = g.lock().unwrap();
            if hr.is_ok() && new.is_some() {
                g.done.insert(p.to_lowercase());
            } else if hr.is_err() && !g.refused.contains(&p.to_lowercase()) {
                g.failed.push((p, hr));
            }
        }
        self.moved(hr, path_of(&i), path_of(&new));
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        hr: HRESULT,
        new: Ref<IShellItem>,
    ) -> Result<()> {
        self.created(hr, path_of(&new));
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}

pub struct Recycled {
    pub undo: Vec<Undo>,
    /// Still there: cannot go to the Recycle Bin.
    pub refused: Vec<String>,
    /// Still there: something went wrong.
    pub failed: Vec<(String, windows_core::Error)>,
}

/// The largest item the Recycle Bin of this drive surely takes. Windows does not
/// say when something is too big; told not to ask, it destroys the item. So
/// this errs on the small side. 0: switched off.
fn bin_room(path: &str) -> u64 {
    use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetVolumeNameForVolumeMountPointW};
    let root = if path.starts_with(r"\\") {
        path.split('\\').take(4).collect::<Vec<_>>().join("\\") + "\\"
    } else {
        format!("{}\\", path.get(..2).unwrap_or(""))
    };
    let mut b = [0u16; 64];
    let id = unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(wide(&root).as_ptr()), &mut b) }.ok().and_then(|_| {
        let v = String::from_utf16_lossy(&b);
        Some(v[v.find('{')?..=v.find('}')?].to_string())
    });
    let key = wide(&format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{}",
        id.unwrap_or_default()
    ));
    let get = |n| reg_dword(PCWSTR(key.as_ptr()), n);
    if get("NukeOnDelete") == Some(1) {
        return 0;
    }
    if let Some(m) = get("MaxCapacity") {
        return ((m as u64) << 20) / 100 * 95;
    }
    // Not set up yet. Windows will take 5% of the drive or more.
    let mut all = 0;
    let _ = unsafe { GetDiskFreeSpaceExW(PCWSTR(wide(&root).as_ptr()), None, Some(&mut all), None) };
    all / 100 * 4
}

/// Send items to the Recycle Bin without any window. Whatever Windows would
/// destroy instead is left alone and reported.
pub fn recycle(paths: &[String], cancel: &Arc<std::sync::atomic::AtomicBool>, step: &dyn Fn(usize)) -> Recycled {
    recycle_if(paths, cancel, step, &bin_room)
}
fn recycle_if(
    paths: &[String],
    cancel: &Arc<std::sync::atomic::AtomicBool>,
    step: &dyn Fn(usize),
    room: &dyn Fn(&str) -> u64,
) -> Recycled {
    paths.iter().for_each(|p| crate::files::fence(p));
    let mut out = Recycled { undo: vec![], refused: vec![], failed: vec![] };
    let mut rooms: std::collections::HashMap<String, u64> = Default::default();
    let mut todo: Vec<String> = vec![];
    for p in paths {
        let room = *rooms.entry(p.get(..2).unwrap_or("").to_lowercase()).or_insert_with(|| room(p));
        // Only the link itself goes, not what it leads to.
        let link = crate::files::meta(p).is_ok_and(|m| m.link);
        let c = if link { Default::default() } else { crate::info::count(std::slice::from_ref(p), cancel, &|_| {}) };
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        if c.denied > 0 {
            // Its size is unknown, so it is not safe to try.
            out.failed.push((
                p.clone(),
                crate::files::err(if std::fs::symlink_metadata(crate::files::long(p)).is_ok() { 5 } else { 2 }),
            ));
        } else if room == 0 || c.bytes > room {
            out.refused.push(p.clone());
        } else {
            todo.push(p.clone());
        }
    }
    let total = todo.len();
    let mut at_once = 100;
    while !todo.is_empty() && !cancel.load(std::sync::atomic::Ordering::Relaxed) {
        step(total - todo.len());
        let log = Arc::new(Mutex::new((Vec::new(), Vec::new())));
        let guard = Arc::new(Mutex::new(Guard { cancel: Some(cancel.clone()), ..Default::default() }));
        let batch: Vec<String> = todo.iter().take(at_once).cloned().collect();
        let r = (|| -> Result<()> {
            unsafe {
                let f: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
                f.SetOperationFlags(
                    FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOF_SILENT | FOF_NOERRORUI | FOF_NOCONFIRMATION,
                )?;
                let sink: IFileOperationProgressSink = Sink(log.clone(), Some(guard.clone())).into();
                let cookie = f.Advise(&sink)?;
                for p in &batch {
                    // A path the shell cannot take cannot be recycled either.
                    match item_from_path(p) {
                        Ok(i) => f.DeleteItem(&i, None::<&IFileOperationProgressSink>)?,
                        Err(e) => {
                            let mut g = guard.lock().unwrap();
                            if std::fs::symlink_metadata(crate::files::long(p)).is_ok() {
                                g.refused.insert(p.to_lowercase());
                            } else {
                                g.failed.push((p.clone(), e.code()));
                            }
                        }
                    }
                }
                let r = f.PerformOperations();
                let _ = f.Unadvise(cookie);
                r
            }
        })();
        out.undo.append(&mut log.lock().unwrap().0);
        let g = std::mem::take(&mut *guard.lock().unwrap());
        let gone = |p: &String| g.done.contains(&p.to_lowercase());
        let refused = |p: &String| g.refused.contains(&p.to_lowercase());
        out.refused.extend(batch.iter().filter(|p| refused(p) && !gone(p)).cloned());
        let mut bad: Vec<(String, windows_core::Error)> = g
            .failed
            .into_iter()
            .filter(|f| batch.iter().any(|b| b.eq_ignore_ascii_case(&f.0)))
            .map(|(p, h)| (p, h.into()))
            .collect();
        let before = todo.len();
        todo.retain(|p| !gone(p) && !refused(p) && !bad.iter().any(|b| b.0.eq_ignore_ascii_case(p)));
        out.failed.append(&mut bad);
        if todo.len() == before && batch.len() > 1 {
            at_once = 1; // find out which one it is
        } else if todo.len() == before && !g.refused.is_empty() {
            // Refused under another name: something deep inside, or a short name.
            out.refused.push(todo.remove(0));
        } else if todo.len() == before {
            // Nothing happened and nobody said why: do not go round for ever.
            let e = r.err().unwrap_or_else(|| E_FAIL.into());
            out.failed.push((todo.remove(0), e));
        }
    }
    out
}

/// Whether Explorer is set to ask before recycling.
pub fn confirm_recycle() -> bool {
    unsafe {
        let mut s = SHELLSTATEA::default();
        SHGetSetSettings(Some(&mut s), SSF_NOCONFIRMRECYCLE, false);
        // fNoConfirmRecycle is the third bit of the first field.
        (&s as *const _ as *const u32).read_unaligned() & 4 == 0
    }
}

/// The folders Windows itself lives in.
pub fn vital(path: &str) -> bool {
    let p = format!("{}\\", path.trim_end_matches('\\').to_lowercase());
    static ALL: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let all = ALL.get_or_init(|| {
        [
            FOLDERID_Windows,
            FOLDERID_System,
            FOLDERID_ProgramFilesX64,
            FOLDERID_ProgramFilesX86,
            FOLDERID_ProgramData,
            FOLDERID_UserProfiles,
            FOLDERID_Profile,
        ]
        .iter()
        .filter_map(known_folder)
        .map(|k| format!("{}\\", k.to_lowercase()))
        .collect()
    });
    all.iter().any(|k| k.starts_with(&p))
}
/// A folder like Documents, whose place Windows keeps a note of.
pub fn is_known(path: &str) -> bool {
    unsafe {
        CoCreateInstance::<_, IKnownFolderManager>(&KnownFolderManager, None, CLSCTX_ALL)
            .and_then(|m| m.FindFolderFromPath(PCWSTR(wide(path).as_ptr()), FFFP_EXACTMATCH))
            .is_ok()
    }
}

/// The shell's own engine, for things that are not files on a disk (phones,
/// drive names) and for moving folders Windows keeps track of.
pub fn perform(hwnd: Option<HWND>, op: Op) -> OpDone {
    let log = Arc::new(Mutex::new((Vec::new(), Vec::new())));
    let run = || -> Result<()> {
        unsafe {
            let f: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            let mut flags = FOF_ALLOWUNDO | FOF_NOCONFIRMMKDIR | FOFX_SHOWELEVATIONPROMPT;
            match hwnd {
                Some(h) => f.SetOwnerWindow(h)?,
                None => flags |= FOF_SILENT | FOF_NOERRORUI | FOF_NOCONFIRMATION, // tests
            }
            let sink: IFileOperationProgressSink = Sink(log.clone(), None).into();
            let cookie = f.Advise(&sink)?;
            match &op {
                Op::Copy { items, to } | Op::Move { items, to } => {
                    // Pasting next to the original makes "name - Copy", as Explorer does.
                    let same = items
                        .first()
                        .and_then(|p| p.name(SIGDN_FILESYSPATH))
                        .and_then(|p| split(&p))
                        .is_some_and(|(d, _)| d.eq_ignore_ascii_case(to.trim_end_matches('\\')));
                    let dest = item_from_path(to)?;
                    let a = array_of(items)?;
                    if matches!(op, Op::Copy { .. }) {
                        if same {
                            flags |= FOF_RENAMEONCOLLISION;
                        }
                        f.CopyItems(&a, &dest)?;
                    } else {
                        if same {
                            return Ok(());
                        }
                        f.MoveItems(&a, &dest)?;
                    }
                }
                Op::Delete { items, permanent } => {
                    if *permanent {
                        flags &= !FOF_ALLOWUNDO;
                    } else {
                        flags |= FOFX_RECYCLEONDELETE | FOF_WANTNUKEWARNING;
                    }
                    f.DeleteItems(&array_of(items)?)?;
                }
                Op::Rename(items) => {
                    for (item, name) in items {
                        f.RenameItem(&item.item()?, PCWSTR(wide(name).as_ptr()), None::<&IFileOperationProgressSink>)?;
                    }
                }
                Op::New { dir, name, file } => {
                    flags |= FOF_RENAMEONCOLLISION;
                    f.NewItem(
                        &item_from_path(dir)?,
                        if *file { 0x80 } else { ATTR_DIR },
                        PCWSTR(wide(name).as_ptr()),
                        PCWSTR::null(),
                        None::<&IFileOperationProgressSink>,
                    )?
                }
                Op::Undo(steps) => {
                    flags |= FOF_NOCONFIRMATION;
                    for s in steps.iter().rev() {
                        match s {
                            Undo::MoveBack { at, dir, name } => f.MoveItem(
                                &item_from_path(at)?,
                                &item_from_path(dir)?,
                                PCWSTR(wide(name).as_ptr()),
                                None::<&IFileOperationProgressSink>,
                            )?,
                            Undo::Remove { at } => {
                                flags |= FOFX_RECYCLEONDELETE;
                                f.DeleteItem(&item_from_path(at)?, None::<&IFileOperationProgressSink>)?
                            }
                        }
                    }
                }
                Op::Take { .. } | Op::Unzip { .. } | Op::Zip { .. } => return Err(E_NOTIMPL.into()),
            }
            f.SetOperationFlags(flags)?;
            let r = f.PerformOperations();
            let _ = f.Unadvise(cookie);
            r
        }
    };
    let error = run().err();
    let (undo, created) = std::mem::take(&mut *log.lock().unwrap());
    OpDone { undo, created, error }
}

/// Paste through the folder's own drop target, so virtual sources (Outlook,
/// remote desktop, zip contents) and virtual targets work like in Explorer.
pub fn paste(hwnd: HWND, folder: &Pidl, link: bool) -> Result<()> {
    unsafe {
        let d = OleGetClipboard()?;
        let mut eff = DROPEFFECT_COPY;
        let fe = FORMATETC {
            cfFormat: cf_drop_effect(),
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        if let Ok(mut st) = d.GetData(&fe) {
            let p = GlobalLock(st.u.hGlobal) as *const u32;
            if !p.is_null() {
                eff = DROPEFFECT(*p);
                let _ = GlobalUnlock(st.u.hGlobal);
            }
            ReleaseStgMedium(&mut st);
        }
        let cut = eff.0 & DROPEFFECT_MOVE.0 != 0;
        let (key, mut e) = if link {
            (MK_CONTROL | MK_SHIFT, DROPEFFECT_LINK)
        } else if cut {
            (MK_SHIFT, DROPEFFECT_MOVE)
        } else {
            (MK_CONTROL, DROPEFFECT_COPY)
        };
        let t: IDropTarget = drop_target(hwnd, folder)?;
        let pt = POINTL::default();
        let mut e2 = e;
        t.DragEnter(&d, key | MK_LBUTTON, pt, &mut e2)?;
        t.Drop(&d, key, pt, &mut e)?;
        if cut {
            let _ = OleSetClipboard(None::<&IDataObject>);
        }
        Ok(())
    }
}

pub fn drop_target(hwnd: HWND, p: &Pidl) -> Result<IDropTarget> {
    unsafe {
        let mut child = std::ptr::null_mut();
        let parent: IShellFolder = SHBindToParent(p.0, Some(&mut child))?;
        parent.GetUIObjectOf(hwnd, &[child as *const _], None)
    }
}

/// Start dragging a selection. Blocks until dropped or cancelled. A `stand_in`,
/// such as a pin, can only be linked to: nobody means to move what it stands for.
/// The same goes for whole drives.
pub fn drag(hwnd: HWND, p: &[Pidl], stand_in: bool) -> Result<DROPEFFECT> {
    let drive = |p: &Pidl| p.name(SIGDN_FILESYSPATH).is_some_and(|n| n.trim_end_matches('\\').ends_with(':'));
    let may = if stand_in || p.iter().any(drive) {
        DROPEFFECT_LINK
    } else {
        DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK
    };
    unsafe { SHDoDragDrop(Some(hwnd), &data_object(p)?, None::<&IDropSource>, may) }
}

// ---------------------------------------------------------------- images

/// Premultiplied BGRA pixels, top row first.
#[derive(Clone)]
pub struct Image {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

/// Most pictures come with their colours already multiplied, but not all: large
/// ones of folders are white where they are clear.
fn premultiply(px: &mut [u8]) {
    if px.chunks_exact(4).any(|p| p[..3].iter().any(|&c| c > p[3])) {
        px.chunks_exact_mut(4).for_each(|p| {
            let a = p[3] as u32;
            p[..3].iter_mut().for_each(|c| *c = ((*c as u32 * a + 127) / 255) as u8);
        });
    }
}

pub fn from_bitmap(b: HBITMAP) -> Option<Image> {
    unsafe {
        let mut bm = BITMAP::default();
        GetObjectW(b.into(), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _));
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        let mut px = vec![0u8; (w * h * 4).max(0) as usize];
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: 40,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = CreateCompatibleDC(None);
        let n = GetDIBits(dc, b, 0, h as u32, Some(px.as_mut_ptr() as _), &mut bi, DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        if n == 0 {
            return None;
        }
        if px.chunks_exact(4).all(|p| p[3] == 0) {
            px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        }
        premultiply(&mut px);
        Some(Image { w: w as u32, h: h as u32, px })
    }
}

/// Icon or thumbnail. `cached_only` stops online-only files being downloaded.
pub fn image(item: &IShellItem, size: i32, thumb: bool, cached_only: bool) -> Option<Image> {
    unsafe {
        let f: IShellItemImageFactory = item.cast().ok()?;
        let flags = if !thumb {
            SIIGBF_ICONONLY
        } else if cached_only {
            SIIGBF_THUMBNAILONLY | SIIGBF_INCACHEONLY
        } else {
            SIIGBF_THUMBNAILONLY
        };
        let b = f.GetImage(SIZE { cx: size, cy: size }, flags).ok()?;
        let i = from_bitmap(b);
        let _ = DeleteObject(b.into());
        i
    }
}

pub fn type_name(ext: &str, dir: bool) -> String {
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    let mut i = SHFILEINFOW::default();
    let name = wide(if dir {
        "folder"
    } else if ext.is_empty() {
        "file"
    } else {
        ext
    });
    unsafe {
        SHGetFileInfoW(
            PCWSTR(name.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(if dir { 0x10 } else { 0x80 }),
            Some(&mut i),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES,
        );
    }
    let n = i.szTypeName.iter().position(|&c| c == 0).unwrap_or(0);
    String::from_utf16_lossy(&i.szTypeName[..n])
}

// ---------------------------------------------------------------- settings

const ADV: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced");

fn reg_dword(key: PCWSTR, name: &str) -> Option<u32> {
    let mut v = 0u32;
    let mut n = 4u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            PCWSTR(wide(name).as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut _ as _),
            Some(&mut n),
        )
        .is_ok()
        .then_some(v)
    }
}
const TYPED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\TypedPaths";
/// Addresses typed before, newest first, in the list Explorer has too.
pub fn typed() -> Vec<String> {
    (1..=25).map_while(|n| reg_text(TYPED, &format!("url{n}"))).collect()
}
pub fn set_typed(new: Option<&str>) {
    let mut v = if new.is_some() { typed() } else { vec![] };
    if let Some(n) = new {
        v.retain(|o| !o.eq_ignore_ascii_case(n));
        v.insert(0, n.into());
        v.truncate(25);
    }
    for i in 1..=25 {
        let (k, name) = (wide(TYPED), wide(&format!("url{i}")));
        let _ = match v.get(i - 1) {
            Some(s) => {
                let w = wide(s);
                unsafe {
                    RegSetKeyValueW(
                        HKEY_CURRENT_USER,
                        PCWSTR(k.as_ptr()),
                        PCWSTR(name.as_ptr()),
                        REG_SZ.0,
                        Some(w.as_ptr() as _),
                        size_of_val(&w[..]) as u32,
                    )
                }
            }
            None => unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(name.as_ptr())) },
        };
    }
}
/// Titles show the whole path.
pub fn full_path() -> bool {
    reg_dword(w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\CabinetState"), "FullPath") == Some(1)
}
/// A value from Explorer's own settings, so both apps agree.
pub fn explorer_setting(name: &str) -> Option<u32> {
    reg_dword(ADV, name)
}
pub fn dark_mode() -> bool {
    reg_dword(w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"), "AppsUseLightTheme") == Some(0)
}

pub fn accent() -> u32 {
    // Stored as 0xAABBGGRR.
    let c = reg_dword(w!(r"Software\Microsoft\Windows\DWM"), "AccentColor").unwrap_or(0xffc06700);
    0xff000000 | (c & 0xff) << 16 | c & 0xff00 | (c >> 16) & 0xff
}

/// Preview handler class registered for an extension.
pub fn preview_clsid(ext: &str) -> Option<GUID> {
    let mut b = [0u16; 64];
    let mut n = 64u32;
    unsafe {
        AssocQueryStringW(
            ASSOCF_NONE,
            ASSOCSTR_SHELLEXTENSION,
            PCWSTR(wide(ext).as_ptr()),
            w!("{8895b1c6-b41f-4c1c-a562-0d564250836f}"),
            Some(PWSTR(b.as_mut_ptr())),
            &mut n,
        )
        .ok()
        .ok()?;
        CLSIDFromString(PCWSTR(b.as_ptr())).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synced_folders_of_one_name() {
        let mut v = [("Swift", r"C:\U\OneDrive"), ("Drop", r"C:\U\Drop"), ("Swift", r"D:\Old\")]
            .map(|(a, b)| (a.to_string(), b.to_string()));
        tell_apart(&mut v);
        assert_eq!(v.map(|x| x.0), ["Swift (OneDrive)", "Drop", "Swift (Old)"]);
    }

    fn dir(tag: &str) -> String {
        let d = std::env::temp_dir().join(format!("swx_sh_{tag}_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap().to_str().unwrap().trim_start_matches(r"\\?\").to_string()
    }
    fn ok(d: OpDone) -> OpDone {
        assert!(d.error.is_none(), "{:?}", d.error);
        d
    }

    #[test]
    fn rename_copy_move_and_undo() {
        com_init();
        let d = dir("ops");
        let (a, b) = (join(&d, "a.txt"), join(&d, "b.txt"));
        std::fs::write(&a, b"hello").unwrap();
        let r = ok(perform(None, Op::Rename(vec![(Pidl::parse(&a).unwrap(), "b.txt".into())])));
        assert!(std::fs::exists(&b).unwrap() && !std::fs::exists(&a).unwrap());
        ok(perform(None, Op::Undo(r.undo)));
        assert!(std::fs::exists(&a).unwrap());

        let sub = ok(perform(None, Op::New { dir: d.clone(), name: "sub".into(), file: false })).created.remove(0);
        ok(perform(None, Op::Copy { items: vec![Pidl::parse(&a).unwrap()], to: sub.clone() }));
        assert_eq!(std::fs::read(join(&sub, "a.txt")).unwrap(), b"hello");
        // Copy beside itself must not touch the original.
        let c = ok(perform(None, Op::Copy { items: vec![Pidl::parse(&a).unwrap()], to: d.clone() }));
        assert_ne!(c.created[0], a);
        std::fs::remove_file(join(&sub, "a.txt")).unwrap();
        let m = ok(perform(None, Op::Move { items: vec![Pidl::parse(&a).unwrap()], to: sub.clone() }));
        assert!(!std::fs::exists(&a).unwrap());
        ok(perform(None, Op::Undo(m.undo)));
        assert!(std::fs::exists(&a).unwrap());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn recycle_and_restore() {
        com_init();
        let d = dir("bin");
        let a = join(&d, "gone.txt");
        std::fs::write(&a, b"keep me").unwrap();
        let r = ok(perform(None, Op::Delete { items: vec![Pidl::parse(&a).unwrap()], permanent: false }));
        assert!(!std::fs::exists(&a).unwrap());
        assert_eq!(r.undo.len(), 1);
        ok(perform(None, Op::Undo(r.undo)));
        assert_eq!(std::fs::read(&a).unwrap(), b"keep me");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A link goes to the bin as a link, whatever became of its target.
    #[test]
    fn recycling_links() {
        com_init();
        let d = dir("binlink");
        let (t, l) = (join(&d, "target"), join(&d, "link"));
        std::fs::create_dir(&t).unwrap();
        assert!(
            std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J", &l, &t])
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        );
        std::fs::remove_dir(&t).unwrap();
        let r = recycle(std::slice::from_ref(&l), &Default::default(), &|_| {});
        assert!(r.failed.is_empty() && r.refused.is_empty(), "{:?} {:?}", r.failed, r.refused);
        assert!(std::fs::symlink_metadata(&l).is_err());
        assert!(perform(None, Op::Undo(r.undo)).error.is_none());
        std::fs::remove_dir(&l).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A file far larger than the bin (sparse, so it takes no space) must be
    /// refused, not destroyed; also when only Windows itself notices.
    #[test]
    fn recycling_never_destroys() {
        com_init();
        let d = dir("huge");
        let (big, small) = (join(&d, "huge.bin"), join(&d, "small.txt"));
        std::fs::write(&small, b"s").unwrap();
        std::fs::write(&big, b"").unwrap();
        assert!(std::process::Command::new("fsutil").args(["sparse", "setflag", &big]).status().unwrap().success());
        std::fs::File::options().write(true).open(&big).unwrap().set_len(2 << 40).unwrap();
        let no = Arc::new(std::sync::atomic::AtomicBool::new(false));
        println!("room {:?} asks {}", bin_room(&big), confirm_recycle());
        let r = recycle(&[big.clone(), small.clone()], &no, &|_| {});
        println!(
            "undo {:?} refused {:?} failed {:?} big there {}",
            r.undo,
            r.refused,
            r.failed,
            std::fs::exists(&big).unwrap()
        );
        assert!(std::fs::exists(&big).unwrap() && !std::fs::exists(&small).unwrap());
        assert_eq!(r.refused, std::slice::from_ref(&big));
        assert_eq!(r.undo.len(), 1);
        // Put the small one back, so that nothing is left in the user's bin.
        assert!(perform(None, Op::Undo(r.undo)).error.is_none());
        assert!(vital(r"C:\") && vital(&known_folder(&FOLDERID_Profile).unwrap()) && !vital(&d));
        assert!(is_known(&known_folder(&FOLDERID_Documents).unwrap()) && !is_known(&d));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Things whose paths are too long for the shell must survive as well.
    #[test]
    fn recycling_long_paths() {
        com_init();
        let d = dir("long");
        let no = Arc::new(std::sync::atomic::AtomicBool::new(false));
        for n in [100, 180, 230] {
            let top = join(&d, &format!("t{n}"));
            let deep = format!(r"{top}\{}\{}", "x".repeat(n), "y".repeat(n));
            std::fs::create_dir_all(crate::files::long(&deep)).unwrap();
            let f = format!(r"{deep}\f.txt");
            std::fs::write(crate::files::long(&f), b"deep").unwrap();
            for item in [f.clone(), deep.clone(), top.clone()] {
                let r = recycle(std::slice::from_ref(&item), &no, &|_| {});
                let there = std::fs::symlink_metadata(crate::files::long(&item)).is_ok();
                println!(
                    "{n} {} there {there} undo {} refused {} failed {:?}",
                    item.len(),
                    r.undo.len(),
                    r.refused.len(),
                    r.failed.iter().map(|f| f.1.code()).collect::<Vec<_>>()
                );
                assert!(there || r.undo.len() == 1, "destroyed");
                assert_eq!(r.failed.len(), 0);
                if !r.undo.is_empty() {
                    assert!(crate::files::perform(None, Op::Undo(r.undo)).error.is_none());
                }
                assert_eq!(std::fs::read(crate::files::long(&f)).unwrap(), b"deep");
            }
        }
        std::fs::remove_dir_all(crate::files::long(&d)).unwrap();
    }

    #[test]
    fn this_pc_lists_drives() {
        com_init();
        let p = Pidl::parse("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}").unwrap();
        let (l, v) = list_virtual(&p).unwrap();
        assert_eq!(l.len(), v.len());
        let c = v.iter().find(|v| v.parse == "C:\\").expect("C: drive");
        assert!(c.space.unwrap().1 > 0 && c.is_fs);
    }

    #[test]
    fn selection_pidls_and_icons() {
        com_init();
        let d = dir("sel");
        std::fs::write(join(&d, "x y.txt"), b"1").unwrap();
        let p = pidls_in(&d, &[("x y.txt".into(), 0)]);
        assert_eq!(p[0].name(SIGDN_FILESYSPATH).unwrap(), join(&d, "x y.txt"));
        assert!(data_object(&p).is_ok());
        let i = image(&p[0].item().unwrap(), 32, false, false).unwrap();
        assert!(i.w > 0 && i.px.iter().any(|&b| b != 0));
        assert!(!type_name(".txt", false).is_empty());
        std::fs::remove_dir_all(&d).unwrap();
    }
}

#[cfg(test)]
mod picture_tests {
    #[test]
    fn clear_pixels_carry_no_colour() {
        let mut p = [255, 255, 255, 0, 200, 100, 50, 128, 9, 9, 9, 255];
        super::premultiply(&mut p);
        assert_eq!(p, [0, 0, 0, 0, 100, 50, 25, 128, 9, 9, 9, 255]);
        let q = p;
        super::premultiply(&mut p);
        assert_eq!(p, q, "already multiplied: left alone");
    }
}
