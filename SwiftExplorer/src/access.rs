//! What screen readers and other assistive tools see. Our windows draw all
//! their contents, so to Windows they are empty; this describes them.
//!
//! Each window publishes a list of what it has drawn, but only once a tool has
//! asked, so nothing is spent otherwise. An action is passed on as the click a
//! person would make. The answers are given from any thread, out of that list.
#![allow(non_upper_case_globals)]
use crate::gfx::R;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4, VT_UNKNOWN};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{BOOL, Error, IUnknown, IUnknownImpl, Interface, Result, implement, s, w};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Role {
    Button,
    Text,
    Tab,
    TabBar,
    Tree,
    Node,
    List,
    Item,
    Heading,
    Check,
    MenuItem,
}
#[derive(Clone, Debug)]
pub struct Item {
    /// Stays the same for the same thing from one frame to the next; 0 is the window.
    pub id: i32,
    pub parent: i32,
    pub role: Role,
    pub name: String,
    pub help: String,
    /// In the units everything is drawn in.
    pub at: R,
    pub on: bool,
    pub focus: bool,
    pub selected: Option<bool>,
    pub open: Option<bool>,
    /// Position and number, for lists that continue off the screen.
    pub place: Option<(i32, i32)>,
    /// A window command instead of a click.
    pub sys: u32,
}
impl Item {
    pub fn new(key: &str, parent: i32, role: Role, name: &str, at: R) -> Item {
        Item {
            id: id(key),
            parent,
            role,
            name: name.into(),
            help: String::new(),
            at,
            on: true,
            focus: false,
            selected: None,
            open: None,
            place: None,
            sys: 0,
        }
    }
}
pub fn id(key: &str) -> i32 {
    let h = key.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193));
    (h & 0x7fff_ffff).max(16) as i32
}

#[derive(Default)]
struct Window {
    name: String,
    scale: f32,
    items: Vec<Item>,
}
static ON: AtomicBool = AtomicBool::new(false);
fn all() -> &'static Mutex<HashMap<isize, Arc<Window>>> {
    static A: OnceLock<Mutex<HashMap<isize, Arc<Window>>>> = OnceLock::new();
    A.get_or_init(Default::default)
}

/// Whether anything is listening.
pub fn on() -> bool {
    ON.load(Relaxed)
}

// Loaded when first needed: with the program, it would slow every start.
type Return = extern "system" fn(HWND, WPARAM, LPARAM, *mut core::ffi::c_void) -> LRESULT;
type HostOf = extern "system" fn(HWND, *mut *mut core::ffi::c_void) -> windows_core::HRESULT;
type Raise = extern "system" fn(*mut core::ffi::c_void, UIA_EVENT_ID) -> windows_core::HRESULT;
fn calls() -> Option<(Return, HostOf, Raise)> {
    static C: OnceLock<Option<(Return, HostOf, Raise)>> = OnceLock::new();
    *C.get_or_init(|| unsafe {
        let m = LoadLibraryW(w!("uiautomationcore.dll")).ok()?;
        Some((
            std::mem::transmute::<unsafe extern "system" fn() -> isize, Return>(GetProcAddress(
                m,
                s!("UiaReturnRawElementProvider"),
            )?),
            std::mem::transmute::<unsafe extern "system" fn() -> isize, HostOf>(GetProcAddress(
                m,
                s!("UiaHostProviderFromHwnd"),
            )?),
            std::mem::transmute::<unsafe extern "system" fn() -> isize, Raise>(GetProcAddress(
                m,
                s!("UiaRaiseAutomationEvent"),
            )?),
        ))
    })
}

/// For every window procedure of ours.
pub fn message(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if m == WM_NCDESTROY && on() {
        all().lock().unwrap().remove(&(h.0 as isize));
    }
    if m != WM_GETOBJECT || lp.0 as i32 != UiaRootObjectId {
        return None;
    }
    if !ON.swap(true, Relaxed) || !all().lock().unwrap().contains_key(&(h.0 as isize)) {
        // Draw once more, now taking note of what is where.
        unsafe {
            let _ = InvalidateRect(Some(h), None, false);
            let _ = UpdateWindow(h);
        }
    }
    let p: IRawElementProviderSimple = El { h: h.0 as isize, id: 0 }.into();
    Some(calls()?.0(h, wp, lp, p.as_raw()))
}

/// Give a text box its name, once a tool looks at it.
pub fn name_box(h: HWND, name: &str) {
    use windows::Win32::UI::Accessibility::{CAccPropServices, IAccPropServices, Name_Property_GUID};
    const NAMED: windows_core::PCWSTR = windows_core::w!("SwiftNamed");
    unsafe {
        if !GetPropW(h, NAMED).is_invalid() {
            return;
        }
        let _ = SetPropW(h, NAMED, Some(HANDLE(1 as _)));
        if let Ok(s) = windows::Win32::System::Com::CoCreateInstance::<_, IAccPropServices>(
            &CAccPropServices,
            None,
            windows::Win32::System::Com::CLSCTX_INPROC_SERVER,
        ) {
            let n = crate::engine::wide(name);
            let _ = s.SetHwndPropStr(
                h,
                OBJID_CLIENT.0 as u32,
                CHILDID_SELF,
                Name_Property_GUID,
                windows_core::PCWSTR(n.as_ptr()),
            );
        }
    }
}

/// Say what the window shows now.
pub fn publish(h: HWND, name: &str, scale: f32, items: Vec<Item>) {
    let focus = |w: &Window| w.items.iter().find(|i| i.focus).map(|i| (i.id, i.name.clone()));
    let new = Arc::new(Window { name: name.into(), scale, items });
    let now = focus(&new);
    let old = all().lock().unwrap().insert(h.0 as isize, new);
    if now.is_some()
        && old.is_none_or(|o| focus(&o) != now)
        && let (Some((id, _)), Some(c)) = (now, calls())
    {
        let h = h.0 as isize;
        // Listeners may ask questions back before this returns.
        let p: IRawElementProviderSimple = El { h, id }.into();
        let _ = c.2(p.as_raw(), UIA_AutomationFocusChangedEventId);
    }
}

/// For windows where the drawn text says it all: each clickable area gets the
/// text inside it, and the rest is plain text. `hits`: area, focused.
pub fn from_text(texts: &[(R, String)], hits: &[(R, bool)], role: Role) -> Vec<Item> {
    let mut used = vec![false; texts.len()];
    let mut out: Vec<Item> = hits
        .iter()
        .enumerate()
        .map(|(n, (q, focus))| {
            let mut name = vec![];
            for (i, (t, s)) in texts.iter().enumerate() {
                if q.has(t.x + (t.w / 2.0).min(20.0), t.y + t.h / 2.0) {
                    used[i] = true;
                    name.push(s.as_str());
                }
            }
            Item { focus: *focus, ..Item::new(&format!("h{n}"), 0, role, &name.join(" "), *q) }
        })
        .filter(|i| !i.name.is_empty())
        .collect();
    out.extend(
        texts
            .iter()
            .enumerate()
            .filter(|(i, _)| !used[*i])
            .map(|(i, (q, s))| Item::new(&format!("t{i}"), 0, Role::Text, s, *q)),
    );
    out.sort_by(|a, b| (a.at.y, a.at.x).partial_cmp(&(b.at.y, b.at.x)).unwrap_or(std::cmp::Ordering::Equal));
    out
}

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot,
    IInvokeProvider,
    ISelectionItemProvider,
    ISelectionProvider,
    IExpandCollapseProvider,
    IToggleProvider
)]
struct El {
    h: isize,
    id: i32,
}
fn gone() -> Error {
    Error::from_hresult(windows_core::HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32))
}
/// "No such thing", which is success with a null result.
fn none<T>() -> Result<T> {
    Err(Error::empty())
}
impl El {
    fn window(&self) -> Result<Arc<Window>> {
        all().lock().unwrap().get(&self.h).cloned().ok_or_else(gone)
    }
    fn item(&self) -> Result<Item> {
        self.window()?.items.iter().find(|i| i.id == self.id).cloned().ok_or_else(gone)
    }
    fn hwnd(&self) -> HWND {
        HWND(self.h as _)
    }
    fn other(&self, id: i32) -> El {
        El { h: self.h, id }
    }
    fn click(&self, twice: bool, ctrl: bool) -> Result<()> {
        let (w, i) = (self.window()?, self.item()?);
        if !i.on {
            return Err(Error::from_hresult(windows_core::HRESULT(UIA_E_ELEMENTNOTENABLED as i32)));
        }
        let (x, y) =
            (((i.at.x + (i.at.w / 2.0).min(60.0)) * w.scale) as i32, ((i.at.y + i.at.h / 2.0) * w.scale) as i32);
        let at = LPARAM(((y as isize & 0xffff) << 16) | (x as isize & 0xffff));
        let keys = WPARAM(1 | if ctrl { 8 } else { 0 });
        unsafe {
            if i.sys != 0 {
                return PostMessageW(Some(self.hwnd()), WM_SYSCOMMAND, WPARAM(i.sys as usize), LPARAM(0));
            }
            for m in [WM_LBUTTONDOWN, WM_LBUTTONUP].into_iter().chain(if twice {
                vec![WM_LBUTTONDBLCLK, WM_LBUTTONUP]
            } else {
                vec![]
            }) {
                PostMessageW(Some(self.hwnd()), m, keys, at)?;
            }
        }
        Ok(())
    }
}

impl IRawElementProviderSimple_Impl for El_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }
    fn GetPatternProvider(&self, p: UIA_PATTERN_ID) -> Result<IUnknown> {
        if self.id == 0 {
            return none();
        }
        let i = self.item()?;
        let ok = match p {
            UIA_InvokePatternId => {
                matches!(i.role, Role::Button | Role::Item | Role::Heading | Role::MenuItem | Role::Node)
            }
            UIA_SelectionItemPatternId => i.selected.is_some(),
            UIA_SelectionPatternId => matches!(i.role, Role::List | Role::Tree | Role::TabBar),
            UIA_ExpandCollapsePatternId => i.open.is_some(),
            UIA_TogglePatternId => i.role == Role::Check,
            _ => false,
        };
        if ok { self.to_interface::<IRawElementProviderSimple>().cast() } else { none() }
    }
    fn GetPropertyValue(&self, p: UIA_PROPERTY_ID) -> Result<VARIANT> {
        if self.id == 0 {
            return match p {
                UIA_NamePropertyId => Ok(self.window()?.name.as_str().into()),
                UIA_ControlTypePropertyId => Ok(UIA_WindowControlTypeId.0.into()),
                _ => none(),
            };
        }
        let i = self.item()?;
        Ok(match p {
            UIA_NamePropertyId => i.name.as_str().into(),
            UIA_HelpTextPropertyId | UIA_FullDescriptionPropertyId if !i.help.is_empty() => i.help.as_str().into(),
            UIA_ControlTypePropertyId => match i.role {
                Role::Button => UIA_ButtonControlTypeId,
                Role::Text => UIA_TextControlTypeId,
                Role::Tab => UIA_TabItemControlTypeId,
                Role::TabBar => UIA_TabControlTypeId,
                Role::Tree => UIA_TreeControlTypeId,
                Role::Node => UIA_TreeItemControlTypeId,
                Role::List => UIA_ListControlTypeId,
                Role::Item => UIA_ListItemControlTypeId,
                Role::Heading => UIA_HeaderItemControlTypeId,
                Role::Check => UIA_CheckBoxControlTypeId,
                Role::MenuItem => UIA_MenuItemControlTypeId,
            }
            .0
            .into(),
            UIA_IsEnabledPropertyId => i.on.into(),
            UIA_IsKeyboardFocusablePropertyId => matches!(i.role, Role::Item | Role::List | Role::MenuItem).into(),
            UIA_HasKeyboardFocusPropertyId => i.focus.into(),
            UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId => true.into(),
            UIA_PositionInSetPropertyId if i.place.is_some() => i.place.unwrap().0.into(),
            UIA_SizeOfSetPropertyId if i.place.is_some() => i.place.unwrap().1.into(),
            _ => return none(),
        })
    }
    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        if self.id != 0 {
            return none();
        }
        let mut p = std::ptr::null_mut();
        calls().ok_or_else(gone)?.1(self.hwnd(), &mut p).ok()?;
        Ok(unsafe { IRawElementProviderSimple::from_raw(p) })
    }
}

impl IRawElementProviderFragment_Impl for El_Impl {
    fn Navigate(&self, d: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let w = self.window()?;
        let of = |p: i32| w.items.iter().filter(move |i| i.parent == p).map(|i| i.id);
        let to = match d {
            NavigateDirection_FirstChild => of(self.id).next(),
            NavigateDirection_LastChild => of(self.id).next_back(),
            _ if self.id == 0 => None,
            _ => {
                let up = self.item()?.parent;
                match d {
                    NavigateDirection_Parent => Some(up),
                    NavigateDirection_NextSibling => of(up).skip_while(|i| *i != self.id).nth(1),
                    _ => of(up).take_while(|i| *i != self.id).last(),
                }
            }
        };
        to.map_or_else(none, |id| Ok(self.other(id).into()))
    }
    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        if self.id == 0 {
            return none(); // the window's own does
        }
        unsafe {
            let a = SafeArrayCreateVector(VT_I4, 0, 2);
            for (n, v) in [UiaAppendRuntimeId as i32, self.id].iter().enumerate() {
                SafeArrayPutElement(a, &(n as i32), v as *const i32 as _)?;
            }
            Ok(a)
        }
    }
    fn BoundingRectangle(&self) -> Result<UiaRect> {
        if self.id == 0 {
            return Ok(UiaRect::default()); // likewise
        }
        let (w, q) = (self.window()?, self.item()?.at);
        let mut p = POINT::default();
        unsafe {
            let _ = ClientToScreen(self.hwnd(), &mut p);
        }
        let k = |v: f32| (v * w.scale) as f64;
        Ok(UiaRect { left: p.x as f64 + k(q.x), top: p.y as f64 + k(q.y), width: k(q.w), height: k(q.h) })
    }
    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        none()
    }
    fn SetFocus(&self) -> Result<()> {
        if self.id != 0 && self.item()?.role == Role::Item { self.click(false, false) } else { Ok(()) }
    }
    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(self.other(0).into())
    }
}

impl IRawElementProviderFragmentRoot_Impl for El_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        let w = self.window()?;
        let mut p = POINT { x: x as i32, y: y as i32 };
        unsafe {
            let _ = ScreenToClient(self.hwnd(), &mut p);
        }
        let (x, y) = (p.x as f32 / w.scale, p.y as f32 / w.scale);
        // The smallest thing there is the most exact answer.
        let hit =
            w.items.iter().filter(|i| i.at.has(x, y)).min_by(|a, b| (a.at.w * a.at.h).total_cmp(&(b.at.w * b.at.h)));
        Ok(self.other(hit.map_or(0, |i| i.id)).into())
    }
    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        self.window()?.items.iter().find(|i| i.focus).map_or_else(none, |i| Ok(self.other(i.id).into()))
    }
}

impl IInvokeProvider_Impl for El_Impl {
    fn Invoke(&self) -> Result<()> {
        self.click(self.item()?.role == Role::Item, false)
    }
}
impl ISelectionItemProvider_Impl for El_Impl {
    fn Select(&self) -> Result<()> {
        self.click(false, false)
    }
    fn AddToSelection(&self) -> Result<()> {
        if self.IsSelected()?.as_bool() { Ok(()) } else { self.click(false, true) }
    }
    fn RemoveFromSelection(&self) -> Result<()> {
        if self.IsSelected()?.as_bool() { self.click(false, true) } else { Ok(()) }
    }
    fn IsSelected(&self) -> Result<BOOL> {
        Ok((self.item()?.selected == Some(true)).into())
    }
    fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> {
        Ok(self.other(self.item()?.parent).into())
    }
}
impl ISelectionProvider_Impl for El_Impl {
    fn GetSelection(&self) -> Result<*mut SAFEARRAY> {
        let w = self.window()?;
        let v: Vec<i32> =
            w.items.iter().filter(|i| i.parent == self.id && i.selected == Some(true)).map(|i| i.id).collect();
        unsafe {
            let a = SafeArrayCreateVector(VT_UNKNOWN, 0, v.len() as u32);
            for (n, id) in v.into_iter().enumerate() {
                let p: IRawElementProviderSimple = self.other(id).into();
                SafeArrayPutElement(a, &(n as i32), p.as_raw())?;
            }
            Ok(a)
        }
    }
    fn CanSelectMultiple(&self) -> Result<BOOL> {
        Ok((self.item()?.role == Role::List).into())
    }
    fn IsSelectionRequired(&self) -> Result<BOOL> {
        Ok((self.item()?.role == Role::TabBar).into())
    }
}
impl IExpandCollapseProvider_Impl for El_Impl {
    fn Expand(&self) -> Result<()> {
        if self.item()?.open == Some(false) { self.toggle() } else { Ok(()) }
    }
    fn Collapse(&self) -> Result<()> {
        if self.item()?.open == Some(true) { self.toggle() } else { Ok(()) }
    }
    fn ExpandCollapseState(&self) -> Result<ExpandCollapseState> {
        Ok(if self.item()?.open == Some(true) { ExpandCollapseState_Expanded } else { ExpandCollapseState_Collapsed })
    }
}
impl El {
    /// The arrow in front of a folder in the tree; it has an entry of its own.
    fn toggle(&self) -> Result<()> {
        let w = self.window()?;
        let me = self.item()?;
        let a = w.items.iter().find(|i| i.parent == self.id && i.role == Role::Button).ok_or_else(gone)?;
        if me.role == Role::Node { self.other(a.id).click(false, false) } else { self.click(false, false) }
    }
}
impl IToggleProvider_Impl for El_Impl {
    fn Toggle(&self) -> Result<()> {
        self.click(false, false)
    }
    fn ToggleState(&self) -> Result<ToggleState> {
        Ok(if self.item()?.selected == Some(true) { ToggleState_On } else { ToggleState_Off })
    }
}
