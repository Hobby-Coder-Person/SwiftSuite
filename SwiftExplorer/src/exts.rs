//! Menu entries that other programs add (7-Zip, Defender, editors, ...).
//!
//! Loading them takes far longer than drawing a menu, so it happens on a
//! thread of its own and the entries are sent over as they become known. The
//! same thread runs the chosen one, since the objects belong to it.
use crate::menu::{Kind, Row};
use crate::shell::{self, OpDone, Pidl};
use crate::work::{Msg, OpKind, Tx};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{Interface, PCWSTR, PWSTR, Result};

const FIRST: u32 = 1;

/// Entries the app has itself, or that only open a stock Explorer window.
const OURS: &[&str] = &[
    "open",
    "opennewwindow",
    "opennewtab",
    "opennewprocess",
    "explore",
    "cut",
    "copy",
    "paste",
    "pastelink",
    "delete",
    "rename",
    "link",
    "properties",
    "copyaspath",
    "openas",
    "openwith",
    "runas",
    "windows.modernshare",
    "windows.share",
    "pintohome",
    "unpinfromhome",
    "pintohomefile",
    "refresh",
    "undo",
    "redo",
    "previousversions",
    "find",
    "opencontaining",
    "windows.cliptoarchive",
    "extract",
    "wiki",
    "windows.compressto",
    "setdesktopwallpaper",
    "connectnetworkdrive",
    "disconnectnetworkdrive",
];

pub enum Target {
    Items(Vec<Pidl>),
    Folder(Pidl),
}
pub enum Req {
    Run(u32),
    App(usize),
}
pub enum Reply {
    /// Top-level entries; sub-menus are still empty.
    Rows(Vec<Row>),
    /// The contents of sub-menu `n` of those.
    Fill(usize, Vec<Row>),
    /// Remove entry `n`: it duplicates one of ours.
    Hide(usize),
    /// Templates for "New".
    New(Vec<Row>),
    /// Programs for "Open with": recommended, then the rest.
    Apps(Vec<Row>, Vec<Row>),
    Done,
}

pub struct Host {
    pub rx: Receiver<Reply>,
    tx: Sender<Req>,
}

impl Host {
    /// `file` is the path of a single selected file, for "Open with".
    pub fn start(tx: Tx, target: Target, extended: bool, file: Option<String>, dir: String) -> Host {
        let (send, rx) = channel();
        let (req, reqs) = channel();
        std::thread::spawn(move || {
            shell::com_init();
            let owner = tx.hwnd();
            let say = |r| {
                let ok = send.send(r).is_ok();
                unsafe {
                    let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
                }
                ok
            };
            let handlers = file.as_deref().map(apps).unwrap_or_default();
            if file.is_some() {
                let row = |(i, h): (usize, &(IAssocHandler, bool))| (app_row(i, &h.0), h.1);
                let (a, b): (Vec<_>, Vec<_>) = handlers.iter().enumerate().map(row).partition(|x| x.1);
                say(Reply::Apps(a.into_iter().map(|x| x.0).collect(), b.into_iter().map(|x| x.0).collect()));
            }
            let mut templates: Vec<u32> = vec![];
            let m = Loaded::new(owner, &target, extended);
            // Our own "Unpin from Home" does this for a folder. For a recent file it is theirs.
            let folder = matches!(&target, Target::Items(v) if v.len() == 1 && shell::is_folder(&v[0]));
            if let Ok(m) = &m {
                let (rows, subs) = m.top(folder);
                say(Reply::Rows(rows));
                for (n, sub) in subs {
                    let (rows, kind) = m.sub(sub);
                    let r = match kind {
                        Dup::New => {
                            templates = rows
                                .iter()
                                .filter_map(|r| if let Kind::Ext(id) = r.kind { Some(id) } else { None })
                                .collect();
                            say(Reply::New(rows));
                            Reply::Hide(n)
                        }
                        Dup::Yes => Reply::Hide(n),
                        Dup::No if rows.is_empty() => Reply::Hide(n),
                        Dup::No => Reply::Fill(n, rows),
                    };
                    if !say(r) {
                        break;
                    }
                }
            }
            say(Reply::Done);
            loop {
                pump();
                match reqs.try_recv() {
                    Ok(Req::Run(id)) => {
                        let new = templates.contains(&id);
                        let before = if new { names(&dir) } else { Default::default() };
                        let r = m
                            .as_ref()
                            .map_err(|e| e.clone())
                            .and_then(|m| shell::invoke(&m.cm, owner, id - FIRST, (!dir.is_empty()).then_some(&dir)));
                        // A new file is selected with its name ready to edit.
                        let made: Vec<String> = if new {
                            names(&dir).difference(&before).map(|n| shell::join(&dir, n)).collect()
                        } else {
                            vec![]
                        };
                        let undo = made.iter().map(|at| shell::Undo::Remove { at: at.clone() }).collect();
                        tx.send(Msg::OpDone {
                            rename: made.len() == 1,
                            done: OpDone { undo, created: made, error: r.err() },
                            kind: OpKind::Do,
                            dir: dir.clone(),
                        });
                    }
                    Ok(Req::App(i)) => {
                        let Target::Items(p) = &target else { break };
                        let r = shell::data_object(p).and_then(|d| unsafe { handlers[i].0.Invoke(&d) });
                        finish(&tx, r, &dir);
                    }
                    Err(TryRecvError::Disconnected) => break,
                    Err(TryRecvError::Empty) => {
                        unsafe { MsgWaitForMultipleObjects(None, false, 30, QS_ALLINPUT) };
                        continue;
                    }
                }
                linger();
                break;
            }
        });
        Host { rx, tx: req }
    }
    pub fn run(self, r: Req) {
        let _ = self.tx.send(r);
    }
}

fn finish(tx: &Tx, r: Result<()>, dir: &str) {
    tx.send(Msg::OpDone {
        done: OpDone { undo: vec![], created: vec![], error: r.err() },
        kind: OpKind::Do,
        rename: false,
        dir: dir.into(),
    });
}

fn names(dir: &str) -> std::collections::HashSet<String> {
    crate::engine::list_dir(dir, &Default::default(), |_| true)
        .map(|l| (0..l.len()).map(|i| l.name(i)).collect())
        .unwrap_or_default()
}

fn pump() {
    unsafe {
        let mut m = MSG::default();
        while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}

/// Some extensions carry on after the call returns, or leave a window open on
/// this thread. Keep it alive for a while, and for as long as a window shows.
fn linger() {
    unsafe extern "system" fn seen(h: HWND, l: LPARAM) -> windows_core::BOOL {
        unsafe {
            if IsWindowVisible(h).as_bool() {
                *(l.0 as *mut bool) = true;
            }
        }
        true.into()
    }
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        pump();
        let mut open = false;
        unsafe {
            let _ = EnumThreadWindows(GetCurrentThreadId(), Some(seen), LPARAM(&mut open as *mut _ as isize));
            if !open && Instant::now() > end {
                return;
            }
            MsgWaitForMultipleObjects(None, false, 250, QS_ALLINPUT);
        }
    }
}

#[derive(PartialEq)]
enum Dup {
    No,
    Yes,
    New,
}

struct Loaded {
    cm: IContextMenu,
    menu: HMENU,
}
impl Drop for Loaded {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyMenu(self.menu);
        }
    }
}
impl Loaded {
    fn new(owner: HWND, t: &Target, extended: bool) -> Result<Loaded> {
        unsafe {
            let (cm, flags): (IContextMenu, u32) = match t {
                Target::Items(p) => (
                    shell::array_of(p)?.BindToHandler(None::<&IBindCtx>, &BHID_SFUIObject)?,
                    CMF_EXPLORE | CMF_CANRENAME | CMF_ITEMMENU,
                ),
                Target::Folder(p) => {
                    let sf: IShellFolder = p.item()?.BindToHandler(None::<&IBindCtx>, &BHID_SFObject)?;
                    (sf.CreateViewObject(owner)?, CMF_EXPLORE | CMF_NODEFAULT)
                }
            };
            let m = Loaded { cm, menu: CreatePopupMenu()? };
            m.cm.QueryContextMenu(m.menu, 0, FIRST, 0x7fff, flags | if extended { CMF_EXTENDEDVERBS } else { 0 })
                .ok()?;
            Ok(m)
        }
    }

    /// Entries of a menu with their raw ids and sub-menus.
    fn read(&self, menu: HMENU) -> Vec<(Row, u32, Option<HMENU>)> {
        let mut out = Vec::new();
        unsafe {
            for i in 0..GetMenuItemCount(Some(menu)).max(0) as u32 {
                let mut b = [0u16; 512];
                let mut mi = MENUITEMINFOW {
                    cbSize: size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_FTYPE | MIIM_STRING | MIIM_ID | MIIM_STATE | MIIM_SUBMENU | MIIM_BITMAP,
                    dwTypeData: PWSTR(b.as_mut_ptr()),
                    cch: 511,
                    ..Default::default()
                };
                if GetMenuItemInfoW(menu, i, true, &mut mi).is_err() {
                    continue;
                }
                let text = String::from_utf16_lossy(&b[..mi.cch.min(511) as usize]);
                if mi.fType.contains(MFT_SEPARATOR) {
                    out.push((Row::sep(), 0, None));
                    continue;
                }
                if text.is_empty() {
                    continue; // drawn by its owner, with nothing to show here
                }
                let sub = (!mi.hSubMenu.is_invalid()).then_some(mi.hSubMenu);
                let mut r = Row::new(&text, if sub.is_some() { Kind::Sub(vec![]) } else { Kind::Ext(mi.wID) });
                r.enabled = !mi.fState.contains(MFS_DISABLED);
                r.checked = mi.fState.contains(MFS_CHECKED);
                // Values up to 11 are system glyph numbers, not bitmaps.
                if mi.hbmpItem.0 as usize > 11 && mi.hbmpItem.0 as isize != -1 {
                    r.image = shell::from_bitmap(mi.hbmpItem);
                }
                out.push((r, mi.wID, sub));
            }
        }
        out
    }

    fn verb(&self, id: u32) -> String {
        if (FIRST..0x7fff).contains(&id) { shell::verb_of(&self.cm, id - FIRST) } else { String::new() }
    }

    fn top(&self, folder: bool) -> (Vec<Row>, Vec<(usize, HMENU)>) {
        let (mut rows, mut subs) = (Vec::<Row>::new(), vec![]);
        for (r, id, sub) in self.read(self.menu) {
            let sep = matches!(r.kind, Kind::Sep);
            if sep && rows.last().is_none_or(|l| matches!(l.kind, Kind::Sep))
                || !sep && sub.is_none() && {
                    let v = self.verb(id);
                    OURS.contains(&v.as_str()) || folder && v == "removefromhome"
                }
            {
                continue;
            }
            if let Some(s) = sub {
                subs.push((rows.len(), s));
            }
            rows.push(r);
        }
        while rows.last().is_some_and(|l| matches!(l.kind, Kind::Sep)) {
            rows.pop();
        }
        (rows, subs)
    }

    fn sub(&self, menu: HMENU) -> (Vec<Row>, Dup) {
        self.init(menu);
        let mut dup = Dup::No;
        let mut out = vec![];
        for (mut r, id, sub) in self.read(menu) {
            match self.verb(id).as_str() {
                "newfolder" => {
                    dup = Dup::New;
                    continue; // ours, with the name ready to edit
                }
                "openas" => dup = Dup::Yes,
                _ => {}
            }
            if let Some(s) = sub {
                self.init(s);
                r.kind = Kind::Sub(self.read(s).into_iter().filter(|x| x.2.is_none()).map(|x| x.0).collect());
            }
            out.push(r);
        }
        (out, dup)
    }
    /// Many sub-menus are only filled when told they are about to open.
    fn init(&self, menu: HMENU) {
        unsafe {
            if let Ok(m) = self.cm.cast::<IContextMenu3>() {
                let _ = m.HandleMenuMsg2(WM_INITMENUPOPUP, WPARAM(menu.0 as usize), LPARAM(0), None);
            } else if let Ok(m) = self.cm.cast::<IContextMenu2>() {
                let _ = m.HandleMenuMsg(WM_INITMENUPOPUP, WPARAM(menu.0 as usize), LPARAM(0));
            }
        }
    }
}

/// Programs that can open a file, and whether Windows recommends them for it.
pub fn apps(file: &str) -> Vec<(IAssocHandler, bool)> {
    let name = file.rsplit('\\').next().unwrap_or(file);
    let Some(ext) = name.rfind('.').map(|p| crate::engine::wide(&name[p..])) else { return vec![] };
    let mut out = Vec::new();
    unsafe {
        let Ok(e) = SHAssocEnumHandlers(PCWSTR(ext.as_ptr()), ASSOC_FILTER_NONE) else { return out };
        loop {
            let mut got = [None];
            let mut n = 0;
            if e.Next(&mut got, Some(&mut n)).is_err() || n == 0 {
                break;
            }
            let Some(h) = got[0].take() else { break };
            let rec = h.IsRecommended() == S_OK;
            out.push((h, rec));
        }
    }
    out
}

fn app_row(i: usize, h: &IAssocHandler) -> Row {
    unsafe {
        let mut r = Row::new(&h.GetUIName().map(shell::take).unwrap_or_default().replace('&', "&&"), Kind::App(i));
        // For desktop programs the name is the program file, which has the icon.
        r.image = h
            .GetName()
            .ok()
            .map(shell::take)
            .filter(|p| p.contains('\\'))
            .and_then(|p| shell::item_from_path(&p).ok())
            .and_then(|i| shell::image(&i, 32, false, false));
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{NETWORK, THIS_PC};

    /// Network drives have windows of our own.
    #[test]
    fn network_drive_entries_are_ours() {
        shell::com_init();
        for place in [THIS_PC, NETWORK] {
            for whole in [false, true] {
                let p = Pidl::parse(place).unwrap();
                let t = if whole { Target::Folder(p) } else { Target::Items(vec![p]) };
                let m = Loaded::new(HWND::default(), &t, true).unwrap();
                let left = m.top(false).0;
                assert!(!left.iter().any(|r| r.label.contains("etwork drive")), "{place} {whole}");
            }
        }
    }
}
