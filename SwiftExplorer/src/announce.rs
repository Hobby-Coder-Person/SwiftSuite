//! Windows keeps a list of open folder windows. "Show in folder" in any program,
//! scripts and other tools use it to find a window, ask what it shows and select
//! things in it. While we take Explorer's place, ours are in that list too and
//! answer as Explorer's do.
//!
//! The objects live on the window's thread. Entering them in the list, and
//! turning paths into Windows' own form, can take time and happens elsewhere.
use crate::app;
use crate::handover::{S_TOP_BROWSER, variant};
use crate::shell::{self, Pidl};
use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::Marshal::CoMarshalInterThreadInterfaceInStream;
use windows::Win32::System::Com::StructuredStorage::CoGetInterfaceAndReleaseStream;
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::Variant::*;
use windows::Win32::UI::Controls::{LPFNSVADDPROPSHEETPAGE, TBBUTTON};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{
    BOOL, BSTR, Error, GUID, HRESULT, IUnknown, IUnknownImpl, Interface, PCWSTR, Ref, Result, implement,
};

enum Say {
    /// Now at this place.
    At(String),
    Gone,
}
struct On {
    tx: Sender<Say>,
    done: Receiver<()>,
    path: String,
}
thread_local! {
    static ON: RefCell<Option<On>> = const { RefCell::new(None) };
}

/// Windows has a long and a short form for Downloads and the like. "Show in folder"
/// finds a window only by the one that it asked for, which we are not told.
/// Explorer uses the long one for a path.
fn long(path: &str) -> Result<Pidl> {
    Pidl::parse_long(path).or_else(|_| Pidl::parse(path))
}
/// The other form, where there is one.
fn short(path: &str) -> Option<Pidl> {
    let (l, s) = (long(path).ok()?, Pidl::parse(path).ok()?);
    (!unsafe { ILIsEqual(l.0, s.0) }.as_bool()).then_some(s)
}
/// Nobody looks for a new window for longer than 20 seconds.
const LOOKED_FOR: Duration = Duration::from_secs(21);

struct Parcel(*mut core::ffi::c_void);
unsafe impl Send for Parcel {}

pub fn start(hwnd: HWND) {
    if ON.with_borrow(|o| o.is_some()) {
        return;
    }
    let me: IDispatch = IWebBrowser2::from(Browser { h: hwnd.0 as isize }).into();
    let Ok(s) = (unsafe { CoMarshalInterThreadInterfaceInStream(&IDispatch::IID, &me) }) else { return };
    let (parcel, h) = (Parcel(s.into_raw()), hwnd.0 as isize);
    let ((tx, rx), (end, done)) = (channel(), channel());
    std::thread::spawn(move || {
        let parcel = parcel;
        shell::com_init();
        unsafe {
            let me: Result<IDispatch> = CoGetInterfaceAndReleaseStream(&IStream::from_raw(parcel.0));
            // Explorer keeps the list, and may just be starting again.
            let mut list: Result<IShellWindows> = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL);
            for _ in 0..10 {
                if list.is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
                list = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL);
            }
            let mut cookie = None;
            // Entered once it is known where the window is, so that nobody finds it before.
            // For a while a new window is there under both forms of its place.
            let mut second = None;
            loop {
                let said = match second {
                    Some(_) => rx.recv_timeout(LOOKED_FOR),
                    None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                };
                if let (Some(c), Ok(l)) = (second.take(), &list) {
                    let _ = l.Revoke(c);
                }
                let p = match said {
                    Ok(Say::At(p)) => p,
                    Err(RecvTimeoutError::Timeout) => continue,
                    _ => break,
                };
                let (Ok(me), Ok(list)) = (&me, &list) else { continue };
                let Ok(v) = long(&p).and_then(|p| variant(&p)) else { continue };
                let enter = |v: &VARIANT| {
                    // The kind that Explorer's own folder windows have, whatever the names say.
                    // "Show in folder" looks at the list again only when a window is
                    // registered, so the place has to be there by then.
                    let _ = list.RegisterPending(
                        GetWindowThreadProcessId(win(h), None) as i32,
                        v,
                        &VARIANT::default(),
                        SWC_BROWSER,
                    );
                    let c = list.Register(me, h as i32, SWC_BROWSER).ok()?;
                    let _ = list.OnNavigate(c, v);
                    Some(c)
                };
                if let Some(c) = cookie {
                    let _ = list.OnNavigate(c, &v);
                } else {
                    cookie = enter(&v);
                    second = short(&p).and_then(|s| variant(&s).ok()).and_then(|v| enter(&v));
                }
            }
            if let (Some(c), Ok(l)) = (cookie, &list) {
                let _ = l.Revoke(c);
            }
        }
        let _ = end.send(());
    });
    ON.set(Some(On { tx, done, path: String::new() }));
}

/// After every message: tell the list if the window shows another place.
pub fn follow() {
    ON.with_borrow_mut(|o| {
        if let Some(o) = o
            && let Some(p) = app::moved_from(&o.path)
        {
            let _ = o.tx.send(Say::At(p.clone()));
            o.path = p;
        }
    });
}
/// Explorer was restarted: its list of windows is a new, empty one.
pub fn again(hwnd: HWND) {
    if ON.with_borrow(|o| o.is_some()) {
        stop();
        start(hwnd);
    }
}
pub fn stop() {
    if let Some(o) = ON.take() {
        let _ = o.tx.send(Say::Gone);
        // Calls to our objects must get through while we wait.
        let t = std::time::Instant::now();
        while o
            .done
            .recv_timeout(Duration::from_millis(5))
            .is_err_and(|e| e == std::sync::mpsc::RecvTimeoutError::Timeout)
            && t.elapsed() < Duration::from_millis(700)
        {
            let mut m = MSG::default();
            while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&m) };
            }
        }
    }
}

fn win(h: isize) -> HWND {
    HWND(h as _)
}
fn no<T>() -> Result<T> {
    Err(E_NOTIMPL.into())
}
fn fail() -> Error {
    E_FAIL.into()
}
const FALSE: VARIANT_BOOL = VARIANT_FALSE;
const TRUE: VARIANT_BOOL = VARIANT_TRUE;

/// The description of an interface that lets scripts call it by name.
fn described(lib: GUID, major: u16, minor: u16, iid: &GUID) -> Result<ITypeInfo> {
    unsafe { LoadRegTypeLib(&lib, major, minor, 0)?.GetTypeInfoOfGuid(iid) }
}
macro_rules! dispatch {
    ($t:ty, $i:ty, $lib:expr, $major:expr, $minor:expr) => {
        impl IDispatch_Impl for $t {
            fn GetTypeInfoCount(&self) -> Result<u32> {
                Ok(1)
            }
            fn GetTypeInfo(&self, _: u32, _: u32) -> Result<ITypeInfo> {
                described(GUID::from_u128($lib), $major, $minor, &<$i>::IID)
            }
            fn GetIDsOfNames(&self, _: *const GUID, names: *const PCWSTR, n: u32, _: u32, ids: *mut i32) -> Result<()> {
                unsafe { self.GetTypeInfo(0, 0)?.GetIDsOfNames(names, n, ids) }
            }
            fn Invoke(
                &self,
                id: i32,
                _: *const GUID,
                _: u32,
                flags: DISPATCH_FLAGS,
                p: *const DISPPARAMS,
                r: *mut VARIANT,
                x: *mut EXCEPINFO,
                e: *mut u32,
            ) -> Result<()> {
                let me: $i = self.to_interface();
                unsafe { self.GetTypeInfo(0, 0)?.Invoke(me.as_raw(), id, flags, p as *mut _, r, x, e) }
            }
        }
    };
}
const SHDOCVW: u128 = 0xEAB22AC0_30C1_11CF_A7EB_0000C05BAE0B;
const SHELL32: u128 = 0x50A7E9B0_70EF_11D1_B75A_00A0C90564FE;

fn shell_app() -> Result<IDispatch> {
    unsafe { CoCreateInstance(&Shell, None, CLSCTX_INPROC_SERVER) }
}

// ------------------------------------------------------------------ the window

#[implement(IWebBrowser2, IServiceProvider, IShellBrowser, Agile = false)]
struct Browser {
    h: isize,
}
dispatch!(Browser_Impl, IWebBrowser2, SHDOCVW, 1, 1);

impl Browser_Impl {
    fn rect(&self) -> RECT {
        let mut r = RECT::default();
        let _ = unsafe { GetWindowRect(win(self.h), &mut r) };
        r
    }
    fn set(&self, f: impl FnOnce(&mut RECT)) -> Result<()> {
        let mut r = self.rect();
        f(&mut r);
        unsafe {
            SetWindowPos(
                win(self.h),
                None,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        }
    }
    fn go(&self, v: *const VARIANT) -> Result<()> {
        let v = unsafe { v.as_ref() }.ok_or_else(fail)?;
        let path = match BSTR::try_from(v) {
            Ok(s) => String::from_utf16_lossy(&s),
            // A place in Windows' own form, as an array of bytes.
            Err(_) => unsafe {
                let n = VariantGetElementCount(v);
                let mut b = vec![0u8; n as usize + 2];
                VariantToBuffer(v, b.as_mut_ptr() as _, n)?;
                name(b.as_ptr() as _).ok_or_else(fail)?
            },
        };
        app::browse(&path);
        Ok(())
    }
}
fn name(p: *const ITEMIDLIST) -> Option<String> {
    unsafe { SHGetNameFromIDList(p, SIGDN_DESKTOPABSOLUTEPARSING).ok().map(shell::take) }
}

impl IServiceProvider_Impl for Browser_Impl {
    fn QueryService(&self, service: *const GUID, riid: *const GUID, out: *mut *mut core::ffi::c_void) -> Result<()> {
        const VIEW: GUID = GUID::from_u128(0xCDE725B0_CCC9_4519_917E_325D72FAB4CE);
        const BROWSER: GUID = GUID::from_u128(0x000214E2_0000_0000_C000_000000000046);
        unsafe {
            *out = std::ptr::null_mut();
            let (service, riid) = (*service, &*riid);
            if service == S_TOP_BROWSER || service == BROWSER || service == IWebBrowserApp::IID {
                let me: IUnknown = self.to_interface();
                if me.query(riid, out).is_ok() {
                    return Ok(());
                }
            }
            if service == VIEW || service == S_TOP_BROWSER || service == BROWSER {
                let v: IUnknown = View { h: self.h }.into();
                return v.query(riid, out).ok();
            }
        }
        Err(E_NOINTERFACE.into())
    }
}
impl IOleWindow_Impl for Browser_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        Ok(win(self.h))
    }
    fn ContextSensitiveHelp(&self, _: BOOL) -> Result<()> {
        no()
    }
}
impl IShellBrowser_Impl for Browser_Impl {
    fn InsertMenusSB(&self, _: HMENU, _: *mut OLEMENUGROUPWIDTHS) -> Result<()> {
        no()
    }
    fn SetMenuSB(&self, _: HMENU, _: isize, _: HWND) -> Result<()> {
        no()
    }
    fn RemoveMenusSB(&self, _: HMENU) -> Result<()> {
        no()
    }
    fn SetStatusTextSB(&self, _: &PCWSTR) -> Result<()> {
        no()
    }
    fn EnableModelessSB(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
    fn TranslateAcceleratorSB(&self, _: *const MSG, _: u16) -> Result<()> {
        no()
    }
    fn BrowseObject(&self, p: *const ITEMIDLIST, flags: u32) -> Result<()> {
        if flags & (SBSP_RELATIVE | SBSP_PARENT | SBSP_NAVIGATEBACK | SBSP_NAVIGATEFORWARD) != 0 {
            return no();
        }
        app::browse(&name(p).ok_or_else(fail)?);
        Ok(())
    }
    fn GetViewStateStream(&self, _: u32) -> Result<IStream> {
        no()
    }
    fn GetControlWindow(&self, _: u32) -> Result<HWND> {
        no()
    }
    fn SendControlMsg(&self, _: u32, _: u32, _: WPARAM, _: LPARAM, _: *mut LRESULT) -> Result<()> {
        no()
    }
    fn QueryActiveShellView(&self) -> Result<IShellView> {
        Ok(View { h: self.h }.into())
    }
    fn OnViewWindowActive(&self, _: Ref<IShellView>) -> Result<()> {
        Ok(())
    }
    fn SetToolbarItems(&self, _: *const TBBUTTON, _: u32, _: u32) -> Result<()> {
        no()
    }
}
impl IWebBrowser_Impl for Browser_Impl {
    fn GoBack(&self) -> Result<()> {
        app::history(-1);
        Ok(())
    }
    fn GoForward(&self) -> Result<()> {
        app::history(1);
        Ok(())
    }
    fn GoHome(&self) -> Result<()> {
        app::browse(crate::model::HOME);
        Ok(())
    }
    fn GoSearch(&self) -> Result<()> {
        no()
    }
    fn Navigate(
        &self,
        url: &BSTR,
        _: *const VARIANT,
        _: *const VARIANT,
        _: *const VARIANT,
        _: *const VARIANT,
    ) -> Result<()> {
        self.go(&VARIANT::from(url.clone()))
    }
    fn Refresh(&self) -> Result<()> {
        app::history(0);
        Ok(())
    }
    fn Refresh2(&self, _: *const VARIANT) -> Result<()> {
        app::history(0);
        Ok(())
    }
    fn Stop(&self) -> Result<()> {
        Ok(())
    }
    fn Application(&self) -> Result<IDispatch> {
        Ok(self.to_interface::<IWebBrowser2>().into())
    }
    fn Parent(&self) -> Result<IDispatch> {
        self.Application()
    }
    fn Container(&self) -> Result<IDispatch> {
        Err(S_FALSE.into())
    }
    fn Document(&self) -> Result<IDispatch> {
        Interface::cast(&IShellFolderViewDual::from(View { h: self.h }))
    }
    fn TopLevelContainer(&self) -> Result<VARIANT_BOOL> {
        Ok(TRUE)
    }
    fn Type(&self) -> Result<BSTR> {
        no()
    }
    fn Left(&self) -> Result<i32> {
        Ok(self.rect().left)
    }
    fn SetLeft(&self, v: i32) -> Result<()> {
        self.set(|r| (r.left, r.right) = (v, r.right - r.left + v))
    }
    fn Top(&self) -> Result<i32> {
        Ok(self.rect().top)
    }
    fn SetTop(&self, v: i32) -> Result<()> {
        self.set(|r| (r.top, r.bottom) = (v, r.bottom - r.top + v))
    }
    fn Width(&self) -> Result<i32> {
        let r = self.rect();
        Ok(r.right - r.left)
    }
    fn SetWidth(&self, v: i32) -> Result<()> {
        self.set(|r| r.right = r.left + v)
    }
    fn Height(&self) -> Result<i32> {
        let r = self.rect();
        Ok(r.bottom - r.top)
    }
    fn SetHeight(&self, v: i32) -> Result<()> {
        self.set(|r| r.bottom = r.top + v)
    }
    fn LocationName(&self) -> Result<BSTR> {
        Ok(app::seen().ok_or_else(fail)?.title.into())
    }
    fn LocationURL(&self) -> Result<BSTR> {
        let p = app::seen().ok_or_else(fail)?.path;
        if p.starts_with("::") {
            return Ok(BSTR::new());
        }
        let mut b = [0u16; 2084];
        let mut n = b.len() as u32;
        unsafe {
            UrlCreateFromPathW(PCWSTR(crate::engine::wide(&p).as_ptr()), windows_core::PWSTR(b.as_mut_ptr()), &mut n, 0)
        }?;
        Ok(BSTR::from_wide(&b[..n as usize]))
    }
    fn Busy(&self) -> Result<VARIANT_BOOL> {
        Ok(app::seen().is_none_or(|s| s.loading).into())
    }
}
impl IWebBrowserApp_Impl for Browser_Impl {
    fn Quit(&self) -> Result<()> {
        unsafe { PostMessageW(Some(win(self.h)), WM_CLOSE, WPARAM(0), LPARAM(0)) }
    }
    fn ClientToWindow(&self, _: *mut i32, _: *mut i32) -> Result<()> {
        no()
    }
    fn PutProperty(&self, _: &BSTR, _: &VARIANT) -> Result<()> {
        no()
    }
    fn GetProperty(&self, _: &BSTR) -> Result<VARIANT> {
        Ok(VARIANT::default())
    }
    fn Name(&self) -> Result<BSTR> {
        Ok("SwiftExplorer".into())
    }
    fn HWND(&self) -> Result<SHANDLE_PTR> {
        Ok(SHANDLE_PTR(win(self.h).0 as isize))
    }
    fn FullName(&self) -> Result<BSTR> {
        Ok(std::env::current_exe().unwrap_or_default().to_string_lossy().as_ref().into())
    }
    fn Path(&self) -> Result<BSTR> {
        Ok(std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|p| p.to_string_lossy().into_owned()))
            .unwrap_or_default()
            .into())
    }
    fn Visible(&self) -> Result<VARIANT_BOOL> {
        Ok(unsafe { IsWindowVisible(win(self.h)) }.as_bool().into())
    }
    fn SetVisible(&self, v: VARIANT_BOOL) -> Result<()> {
        let _ = unsafe { ShowWindow(win(self.h), if v.as_bool() { SW_SHOW } else { SW_HIDE }) };
        Ok(())
    }
    fn StatusBar(&self) -> Result<VARIANT_BOOL> {
        Ok(TRUE)
    }
    fn SetStatusBar(&self, _: VARIANT_BOOL) -> Result<()> {
        Ok(())
    }
    fn StatusText(&self) -> Result<BSTR> {
        Ok(BSTR::new())
    }
    fn SetStatusText(&self, _: &BSTR) -> Result<()> {
        Ok(())
    }
    fn ToolBar(&self) -> Result<i32> {
        Ok(1)
    }
    fn SetToolBar(&self, _: i32) -> Result<()> {
        Ok(())
    }
    fn MenuBar(&self) -> Result<VARIANT_BOOL> {
        Ok(FALSE)
    }
    fn SetMenuBar(&self, _: VARIANT_BOOL) -> Result<()> {
        Ok(())
    }
    fn FullScreen(&self) -> Result<VARIANT_BOOL> {
        Ok(FALSE)
    }
    fn SetFullScreen(&self, _: VARIANT_BOOL) -> Result<()> {
        Ok(())
    }
}
impl IWebBrowser2_Impl for Browser_Impl {
    fn Navigate2(
        &self,
        url: *const VARIANT,
        _: *const VARIANT,
        _: *const VARIANT,
        _: *const VARIANT,
        _: *const VARIANT,
    ) -> Result<()> {
        self.go(url)
    }
    fn QueryStatusWB(&self, _: OLECMDID) -> Result<OLECMDF> {
        no()
    }
    fn ExecWB(&self, _: OLECMDID, _: OLECMDEXECOPT, _: *const VARIANT, _: *mut VARIANT) -> Result<()> {
        no()
    }
    fn ShowBrowserBar(&self, _: *const VARIANT, _: *const VARIANT, _: *const VARIANT) -> Result<()> {
        no()
    }
    fn ReadyState(&self) -> Result<READYSTATE> {
        Ok(if app::seen().is_some_and(|s| !s.loading) { READYSTATE_COMPLETE } else { READYSTATE_LOADING })
    }
    fn Offline(&self) -> Result<VARIANT_BOOL> {
        Ok(FALSE)
    }
    fn SetOffline(&self, _: VARIANT_BOOL) -> Result<()> {
        Ok(())
    }
    fn Silent(&self) -> Result<VARIANT_BOOL> {
        Ok(FALSE)
    }
    fn SetSilent(&self, _: VARIANT_BOOL) -> Result<()> {
        Ok(())
    }
    fn RegisterAsBrowser(&self) -> Result<VARIANT_BOOL> {
        Ok(FALSE)
    }
    fn SetRegisterAsBrowser(&self, _: VARIANT_BOOL) -> Result<()> {
        Ok(())
    }
    fn RegisterAsDropTarget(&self) -> Result<VARIANT_BOOL> {
        Ok(TRUE)
    }
    fn SetRegisterAsDropTarget(&self, _: VARIANT_BOOL) -> Result<()> {
        Ok(())
    }
    fn TheaterMode(&self) -> Result<VARIANT_BOOL> {
        Ok(FALSE)
    }
    fn SetTheaterMode(&self, _: VARIANT_BOOL) -> Result<()> {
        Ok(())
    }
    fn AddressBar(&self) -> Result<VARIANT_BOOL> {
        Ok(TRUE)
    }
    fn SetAddressBar(&self, _: VARIANT_BOOL) -> Result<()> {
        Ok(())
    }
    fn Resizable(&self) -> Result<VARIANT_BOOL> {
        Ok(TRUE)
    }
    fn SetResizable(&self, _: VARIANT_BOOL) -> Result<()> {
        Ok(())
    }
}

// ------------------------------------------------------------------ what it shows

#[implement(IShellFolderViewDual, IShellView, IFolderView, IServiceProvider, Agile = false)]
struct View {
    h: isize,
}
dispatch!(View_Impl, IShellFolderViewDual, SHELL32, 1, 0);

const SELECTED: u32 = 1;
const EVERYTHING: u32 = 2;
fn kind(u: &_SVGIO) -> u32 {
    u.0 as u32 & 0xf
}
fn here() -> Result<Pidl> {
    long(&app::seen().ok_or_else(fail)?.path)
}
/// Several items as one object of whatever kind is asked for.
fn bundle(paths: &[String], riid: *const GUID, out: *mut *mut core::ffi::c_void) -> Result<()> {
    let ids: Vec<Pidl> = paths.iter().filter_map(|p| Pidl::parse(p).ok()).collect();
    if ids.is_empty() {
        return Err(ERROR_NOT_FOUND.into());
    }
    unsafe {
        let v: Vec<*const ITEMIDLIST> = ids.iter().map(|p| p.0 as _).collect();
        let a = SHCreateShellItemArrayFromIDLists(&v)?;
        if a.query(riid, out).is_ok() {
            return Ok(());
        }
        a.BindToHandler::<_, IDataObject>(None, &BHID_DataObject)?.query(riid, out).ok()
    }
}
/// `SVSI_…` flags, as Explorer takes them.
fn choose(names: Vec<String>, flags: u32) -> Result<()> {
    const DESELECT_OTHERS: u32 = 4;
    let on = flags & 1 != 0;
    app::choose(names, on, flags & DESELECT_OTHERS != 0).then_some(()).ok_or_else(fail)
}

impl IServiceProvider_Impl for View_Impl {
    fn QueryService(&self, service: *const GUID, riid: *const GUID, out: *mut *mut core::ffi::c_void) -> Result<()> {
        // The same places answer, whether the window or its contents are asked.
        let b: IServiceProvider = Browser { h: self.h }.into();
        unsafe { (windows::core::Interface::vtable(&b).QueryService)(b.as_raw(), service, riid, out).ok() }
    }
}
impl IOleWindow_Impl for View_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        Ok(win(self.h))
    }
    fn ContextSensitiveHelp(&self, _: BOOL) -> Result<()> {
        no()
    }
}
impl IShellView_Impl for View_Impl {
    fn TranslateAccelerator(&self, _: *const MSG) -> HRESULT {
        S_FALSE
    }
    fn EnableModeless(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
    fn UIActivate(&self, _: u32) -> Result<()> {
        Ok(())
    }
    fn Refresh(&self) -> Result<()> {
        app::history(0);
        Ok(())
    }
    fn CreateViewWindow(
        &self,
        _: Ref<IShellView>,
        _: *const FOLDERSETTINGS,
        _: Ref<IShellBrowser>,
        _: *const RECT,
    ) -> Result<HWND> {
        no()
    }
    fn DestroyViewWindow(&self) -> Result<()> {
        no()
    }
    fn GetCurrentInfo(&self) -> Result<FOLDERSETTINGS> {
        Ok(FOLDERSETTINGS { ViewMode: FVM_DETAILS.0 as u32, fFlags: 0 })
    }
    fn AddPropertySheetPages(&self, _: u32, _: LPFNSVADDPROPSHEETPAGE, _: LPARAM) -> Result<()> {
        no()
    }
    fn SaveViewState(&self) -> Result<()> {
        Ok(())
    }
    fn SelectItem(&self, p: *const ITEMIDLIST, flags: u32) -> Result<()> {
        choose(child(p).into_iter().collect(), flags)
    }
    fn GetItemObject(&self, u: &_SVGIO, riid: *const GUID, out: *mut *mut core::ffi::c_void) -> Result<()> {
        IFolderView_Impl::Items(self, u, riid, out)
    }
}
/// The name of something in this folder, given relative to it.
fn child(p: *const ITEMIDLIST) -> Option<String> {
    if p.is_null() {
        return None;
    }
    unsafe {
        let last = ILFindLastID(p);
        let full = Pidl(ILCombine(Some(here().ok()?.0), Some(last)));
        full.name(SIGDN_PARENTRELATIVEPARSING)
    }
}
impl IFolderView_Impl for View_Impl {
    fn GetCurrentViewMode(&self) -> Result<u32> {
        Ok(FVM_DETAILS.0 as u32)
    }
    fn SetCurrentViewMode(&self, _: u32) -> Result<()> {
        Ok(())
    }
    fn GetFolder(&self, riid: *const GUID, out: *mut *mut core::ffi::c_void) -> Result<()> {
        let p = here()?;
        unsafe {
            if SHCreateItemFromIDList::<IShellItem>(p.0)?.query(riid, out).is_ok() {
                return Ok(());
            }
            SHBindToObject::<_, _, IShellFolder>(None, p.0, None)?.query(riid, out).ok()
        }
    }
    fn Item(&self, i: i32) -> Result<*mut ITEMIDLIST> {
        let p = app::items(false).into_iter().nth(i as usize).ok_or(Error::from(E_INVALIDARG))?;
        let p = Pidl::parse(&p)?;
        Ok(unsafe { ILClone(ILFindLastID(p.0)) })
    }
    fn ItemCount(&self, u: &_SVGIO) -> Result<i32> {
        Ok(app::items(kind(u) == SELECTED).len() as i32)
    }
    fn Items(&self, u: &_SVGIO, riid: *const GUID, out: *mut *mut core::ffi::c_void) -> Result<()> {
        unsafe { *out = std::ptr::null_mut() };
        match kind(u) {
            SELECTED => bundle(&app::items(true), riid, out),
            EVERYTHING => bundle(&app::items(false), riid, out),
            _ => no(),
        }
    }
    fn GetSelectionMarkedItem(&self) -> Result<i32> {
        self.GetFocusedItem()
    }
    fn GetFocusedItem(&self) -> Result<i32> {
        app::seen().and_then(|s| s.focus).ok_or(Error::from(S_FALSE))
    }
    fn GetItemPosition(&self, _: *const ITEMIDLIST) -> Result<POINT> {
        no()
    }
    fn GetSpacing(&self, _: *mut POINT) -> Result<()> {
        no()
    }
    fn GetDefaultSpacing(&self) -> Result<POINT> {
        no()
    }
    fn GetAutoArrange(&self) -> Result<()> {
        Ok(())
    }
    fn SelectItem(&self, i: i32, flags: u32) -> Result<()> {
        let p = app::items(false).into_iter().nth(i as usize).ok_or(Error::from(E_INVALIDARG))?;
        choose(shell::split(&p).map(|x| x.1).into_iter().collect(), flags)
    }
    fn SelectAndPositionItems(&self, n: u32, p: *const *const ITEMIDLIST, _: *const POINT, flags: u32) -> Result<()> {
        if p.is_null() {
            return Err(E_POINTER.into());
        }
        choose(unsafe { std::slice::from_raw_parts(p, n as usize) }.iter().filter_map(|p| child(*p)).collect(), flags)
    }
}

fn folder(path: &str) -> Result<Folder> {
    unsafe { shell_app()?.cast::<IShellDispatch>()?.NameSpace(&VARIANT::from(BSTR::from(path))) }
}
fn thing(path: &str) -> Result<FolderItem> {
    let p = Pidl::parse(path)?;
    let up = unsafe {
        let q = p.clone();
        ILRemoveLastID(Some(q.0)).ok()?;
        q
    };
    let (dir, n) = (
        up.name(SIGDN_DESKTOPABSOLUTEPARSING).ok_or_else(fail)?,
        p.name(SIGDN_PARENTRELATIVEPARSING).ok_or_else(fail)?,
    );
    unsafe { folder(&dir)?.ParseName(&BSTR::from(n)) }
}
impl IShellFolderViewDual_Impl for View_Impl {
    fn Application(&self) -> Result<IDispatch> {
        shell_app()
    }
    fn Parent(&self) -> Result<IDispatch> {
        Interface::cast(&IWebBrowser2::from(Browser { h: self.h }))
    }
    fn Folder(&self) -> Result<Folder> {
        folder(&app::seen().ok_or_else(fail)?.path)
    }
    fn SelectedItems(&self) -> Result<FolderItems> {
        Ok(Several { v: app::items(true), at: Default::default() }.into())
    }
    fn FocusedItem(&self) -> Result<FolderItem> {
        let i = self.GetFocusedItem()?;
        thing(app::items(false).get(i as usize).ok_or_else(fail)?)
    }
    fn SelectItem(&self, v: *const VARIANT, flags: i32) -> Result<()> {
        let v = unsafe { v.as_ref() }.ok_or_else(fail)?;
        let n = match BSTR::try_from(v) {
            Ok(s) => String::from_utf16_lossy(&s),
            Err(_) => unsafe {
                IDispatch::try_from(v)?.cast::<FolderItem>()?.Path().map(|p| String::from_utf16_lossy(&p))?
            },
        };
        choose(vec![shell::split(&n).map_or(n.clone(), |x| x.1)], flags as u32)
    }
    fn PopupItemMenu(&self, _: Ref<FolderItem>, _: &VARIANT, _: &VARIANT) -> Result<BSTR> {
        no()
    }
    fn Script(&self) -> Result<IDispatch> {
        no()
    }
    fn ViewOptions(&self) -> Result<i32> {
        Ok(0)
    }
}

/// Selected items, as scripts go through them.
#[implement(FolderItems, IEnumVARIANT, Agile = false)]
struct Several {
    v: Vec<String>,
    at: AtomicUsize,
}
dispatch!(Several_Impl, FolderItems, SHELL32, 1, 0);
impl FolderItems_Impl for Several_Impl {
    fn Count(&self) -> Result<i32> {
        Ok(self.v.len() as i32)
    }
    fn Application(&self) -> Result<IDispatch> {
        shell_app()
    }
    fn Parent(&self) -> Result<IDispatch> {
        no()
    }
    fn Item(&self, i: &VARIANT) -> Result<FolderItem> {
        let i = i32::try_from(i).unwrap_or(0);
        thing(self.v.get(i as usize).ok_or(Error::from(E_INVALIDARG))?)
    }
    fn _NewEnum(&self) -> Result<IUnknown> {
        Interface::cast(&IEnumVARIANT::from(Several { v: self.v.clone(), at: Default::default() }))
    }
}
impl IEnumVARIANT_Impl for Several_Impl {
    fn Next(&self, n: u32, out: *mut VARIANT, got: *mut u32) -> HRESULT {
        let mut k = 0;
        while k < n && self.at.load(Relaxed) < self.v.len() {
            let i = self.at.fetch_add(1, Relaxed);
            if let Ok(x) = thing(&self.v[i]).and_then(|t| t.cast::<IDispatch>()) {
                unsafe { out.add(k as usize).write(VARIANT::from(x)) };
                k += 1;
            }
        }
        if !got.is_null() {
            unsafe { *got = k };
        }
        if k == n { S_OK } else { S_FALSE }
    }
    fn Skip(&self, n: u32) -> HRESULT {
        self.at.fetch_add(n as usize, Relaxed);
        S_OK
    }
    fn Reset(&self) -> Result<()> {
        self.at.store(0, Relaxed);
        Ok(())
    }
    fn Clone(&self) -> Result<IEnumVARIANT> {
        Ok(Several { v: self.v.clone(), at: self.at.load(Relaxed).into() }.into())
    }
}
