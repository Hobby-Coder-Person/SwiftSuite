//! Application state, commands and input.
//!
//! The window procedure borrows the app only while changing state. Anything that
//! can run a nested message loop (menus, drags, shell verbs) is queued as an
//! `Act` and run after the borrow ends.
use crate::archive;
use crate::cloud::{self, CloudState};
use crate::columns;
use crate::engine::{self, DIR_SIZED, SortBy, wide};
use crate::gfx::{Gfx, R, Theme, r};
use crate::exts::{Host, Req, Target};
use crate::jobs;
use crate::menu::{self, Kind, Menu, Row, Slot, Tool};
use crate::model::{self, *};
use crate::preview::Preview;
use crate::props;
use crate::shell::{self, Op, OpDone, Pidl, Undo};
use crate::work::{self, Job, Msg, OpKind, Pool, Tx, WM_WORK};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::Receiver;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{Interface, PCSTR, PCWSTR, Ref, Result, implement, w};

pub mod tabs;

const WM_EDIT: u32 = WM_APP + 2;
/// Windows says that drives are no longer what they were.
const WM_DRIVES: u32 = WM_APP + 30;
const T_SEARCH: usize = 1;
const T_PREVIEW: usize = 2;
const T_TYPE: usize = 3;
const T_TIP: usize = 4;
const T_LISTEN: usize = 5;
const T_DRIVES: usize = 6;
const T_RENAME: usize = 7;
const E_ADDR: usize = 1;
const E_FIND: usize = 2;
const E_NAME: usize = 3;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cmd {
    NewTab, CloseTab, NewWindow, Back, Forward, Up, Refresh, EndSearch,
    MenuNew, MenuSort, MenuView, MenuMore, MenuCloud, MenuColumns,
    NewFolder, NewText, Cut, Copy, CopyPath, Paste, PasteLink, Rename, Share, Delete, DeleteForever,
    Undo, Redo, SelectAll, SelectNone, Invert, Properties, OpenSel, OpenTab, EmptyBin,
    View(View), Sort(SortBy), SortThen(SortBy), Asc, Desc, Group(GroupBy),
    DetailsPane, PreviewPane, NavPane, Compact, Hidden, Extensions, FastIndex, Sizes,
    KeepLocal, FreeSpace, CloudLink, CloudWeb, CloudBin, Drive(crate::drive::Ask), Terminal, PinHome, Unpin, FullScreen,
    OpenWindow, OpenPlace, RunAs, MakeLink, Zip, Extract, PasteInto, CopyHere, MoveHere, LinkHere,
    /// Show or hide a column; make it, or all of them, as wide as needed.
    Column(Col), Fit(Col), FitAll, UsualColumns,
    /// An entry of `filter_menu`.
    Filter(u16), NoFilter,
    CloseOne(usize), CloseOthers(usize), CloseRight(usize), Duplicate(usize), Reopen,
    CheckBoxes, SingleClick, StartPc, Protected, NavLibraries, NavNetwork, NavPc, NavFollow,
    MapDrive, UnmapDrive, AddPlace, NetSettings, NetCentre, RemoteDesktop, Printers, DefaultApp,
    /// Make the selection the background of one screen or of all.
    /// What Windows' own menu of the selection has under this name.
    Verb(&'static str), RestoreAll, Pack(&'static str), Versions,
    /// So many steps through the places seen in this tab.
    Jump(i16), LeftOut, Typed, ForgetTyped, CopyAddress, EditAddress,
    Fold(usize), FoldAll(bool),
    MenuSearch, Narrow(&'static str, &'static str), InFiles, Flat(bool), Recent(u8), ForgetSearches,
    Favourite, Unfavourite, ClearHistory,
    Backdrop(Option<u8>), LockScreen, Fit6(u8), BackStop, BackPause, Backgrounds, BackSettings, LockSettings, WallpaperEngine,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Hit {
    Tab(usize), TabClose(usize), Min, Max, Close, Address, Crumb(String), CrumbMenu(String), Cmd(Cmd),
    Tree, Node(usize), NodeArrow(usize), TreeEdge, Body, Item(usize), Group(usize), GroupArrow(usize), Header, Column(Col), ColumnEdge(Col), ColumnFilter(Col), Check(usize),
    ScrollBar, PanBar, Side, SideEdge,
    /// An entry of the folder shown in the preview pane.
    Child(usize),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Side {
    None,
    Details,
    Preview,
}

pub struct Settings {
    pub nav_pane: bool,
    pub nav_w: f32,
    pub side: Side,
    pub side_w: f32,
    pub compact: bool,
    pub hidden: bool,
    pub superhidden: bool,
    pub ext: bool,
    pub fast_index: bool,
    /// Tick boxes on items, open with one click, start at This PC.
    pub checks: bool,
    pub one_click: bool,
    /// Explorer's: pictures are shown as icons, tips on items.
    pub icons_only: bool,
    pub tips: bool,
    pub status: bool,
    pub full_path: bool,
    /// Letters typed in the list go into the search box.
    pub type_search: bool,
    pub start_pc: bool,
    pub nav_libraries: bool,
    pub nav_network: bool,
    pub nav_pc: bool,
    /// Open the tree to wherever the list is.
    pub nav_follow: bool,
    /// Settings file only: force dark or light instead of following Windows.
    pub dark: Option<bool>,
    pub col_w: Vec<f32>,
    /// The name column was given a width, so it no longer shrinks to fit the window.
    pub name_set: bool,
    pub looks: HashMap<String, Look>,
}

pub enum Img {
    Waiting,
    Missing,
    Ready(ID2D1Bitmap),
}
pub struct Bar {
    pub start: f32,
    pub len: f32,
    pub thumb: f32,
    pub max: f32,
    pub sideways: bool,
}
#[derive(PartialEq)]
pub enum Drag {
    None,
    /// Pressed on an item; becomes a drag once the mouse moves.
    Item { x: f32, y: f32, path: String, single: bool },
    Band { x: f32, y: f32, base: Vec<bool> },
    Scroll { grab: f32 },
    Pan { grab: f32 },
    Tree,
    Side,
    Column(Col, f32),
    /// A heading on its way to another place, and where the pointer is.
    MoveColumn(Col, f32),
    Tab(tabs::Held),
    Press(Hit),
}

#[derive(Clone, Debug)]
pub struct Node {
    pub label: String,
    pub path: String,
    pub depth: usize,
    pub open: bool,
    pub can_open: bool,
    /// Starts a new block, with a divider above.
    pub gap: bool,
    pub pin: bool,
}

enum M {
    Item(&'static str, Cmd, bool, bool),
    Sep,
    Sub(&'static str, Vec<M>),
}
enum Act {
    Menu(Vec<M>, POINT),
    Rows(Vec<Row>, POINT),
    MapDrive(bool),
    PathMenu(String, POINT),
    /// A right-click menu. Commands act on `at` when given, else on the selection.
    Context { menu: Menu, target: Target, file: Option<String>, pt: POINT, ext: bool, dir: String, at: Option<String> },
    /// Files dropped with the right button: ask what to do with them.
    Dropped { files: Vec<String>, to: String, pt: POINT },
    Props(Vec<String>),
    Versions(String),
    RestoreAll,
    /// Before so many files are opened.
    AskOpen(usize),
    /// Places to go to.
    Places(Vec<Row>, POINT),
    New(Pidl, String, POINT),
    Type(char),
    Drag(Vec<Pidl>, bool),
    Open(Vec<Pidl>, String),
    Verb(Vec<Pidl>, &'static str),
    Clip(Vec<Pidl>, bool),
    Paste(Pidl, bool),
    Focus(HWND),
    Preview(Option<String>),
    EmptyBin,
    Message(String),
    Full,
    Close,
    /// Show the dragged tab's picture here, or put it away.
    Ghost(Option<POINT>),
    HandTab(isize, POINT),
    TearTab(POINT, f32),
    MoveWindow,
}

pub struct App {
    pub hwnd: HWND,
    pub gfx: Option<Gfx>,
    pub theme: Theme,
    pub scale: f32,
    pub client: (u32, u32),
    pub maximized: bool,
    pub tabs: Vec<Tab>,
    pub cur: usize,
    pub tree: Vec<Node>,
    pub tree_scroll: f32,
    pub tree_h: f32,
    pub set: Settings,
    pub hits: Vec<(R, Hit)>,
    pub hover: Option<Hit>,
    pub images: HashMap<String, Img>,
    pub images_wanted: u32,
    pub pool: Pool,
    pub content: R,
    pub items: R,
    pub bar: Option<Bar>,
    pub pan_bar: Option<Bar>,
    pub band: Option<R>,
    pub drag: Drag,
    pub keys: bool,
    pub can_paste: bool,
    pub cut: HashSet<String>,
    pub drop_on: Option<String>,
    /// Where a tab dragged from another window would go.
    pub drop_tab: Option<usize>,
    pub addr_open: bool,
    pub addr_rect: R,
    /// Entry index of the item being named; its place on screen can change.
    pub renaming: Option<usize>,
    /// How many folders at the start of the address had no room.
    pub left_out: usize,
    /// Buttons that had no room.
    pub spilled: Vec<(&'static str, Cmd, bool)>,
    /// More about the file in the details pane, and which file that is.
    pub facts: (String, Vec<(String, String)>),
    /// Where the mouse button went down.
    press: (f32, f32),
    /// Searches made before, as numbered in the menu.
    recent: Vec<String>,
    /// The keyboard is in the tree, at this folder.
    pub tree_on: Option<(usize, String)>,
    /// The tree is being opened down to here.
    expand_to: Option<String>,
    open_all: Option<bool>,
    /// A folder of the tree whose name is being changed.
    pub renaming_node: Option<String>,
    /// From where to where, for tabs that show it.
    moved: Option<(String, String)>,
    /// The name of the one selected item, on screen.
    pub name_rect: Option<(usize, R)>,
    /// A press on an item that alone was selected already; its path once the
    /// button is up, until it is clear that no second click follows.
    again: bool,
    rename_soon: Option<String>,
    woke: std::time::Instant,
    tree_watch: (Vec<String>, Arc<AtomicBool>),
    /// The settings as they were read, to tell what this window changed.
    pub was: String,
    pub side_rect: R,
    pub preview: Preview,
    pub preview_path: String,
    pub preview_bmp: Option<ID2D1Bitmap>,
    /// Pages of a PDF by number: the width asked for, and the picture once there.
    pub pages: HashMap<usize, (u32, Option<ID2D1Bitmap>)>,
    pub side_scroll: f32,
    preview_token: u64,
    pub drive: Option<Box<crate::drive::Drive>>,
    /// Set while a synced folder is on screen; None until SwiftDrive is followed.
    drive_near: Option<Arc<AtomicBool>>,
    tx: Tx,
    rx: Receiver<Msg>,
    acts: Vec<Act>,
    edits: [HWND; 4],
    /// Selection to apply once the box has its real size, or it opens scrolled.
    edit_sel: Option<(usize, isize)>,
    font: HFONT,
    brush: HBRUSH,
    next_id: u64,
    typed: String,
    undo: Vec<Vec<Undo>>,
    redo: Vec<Vec<Undo>>,
    wheel: i32,
    states_asked: HashSet<String>,
    started: std::time::Instant,
    /// `--time`: print how long the start and each folder took.
    timing: bool,
    /// Operations still running, when the last one began, and whether Undo was
    /// pressed before it had finished.
    running: u32,
    last_op: std::time::Instant,
    undo_later: bool,
    timed: bool,
    /// Files on screen whose extra columns are still to be read, and whether a
    /// batch is on its way.
    pub props_want: Vec<(String, bool)>,
    props_busy: bool,
    filter_menu: Option<(GroupBy, Vec<String>)>,
    /// Open this column's filter once its values are known.
    filter_after: Option<Col>,
    closed: Vec<String>,
    /// Windows keeps this computer from seeing others.
    pub hidden_net: bool,
    /// What the pointer rests on, in words, and where to say it.
    pub tip: Option<(String, f32, f32)>,
    pub status: String,
    letters: u32,
    at: (f32, f32),
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static PREVIEW: RefCell<Option<IPreviewHandler>> = const { RefCell::new(None) };
}
fn with<T>(f: impl FnOnce(&mut App) -> T) -> Option<T> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

fn down(k: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(k.0 as i32) < 0 }
}

impl App {
    pub fn redraw(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }
    pub fn tab(&mut self) -> &mut Tab {
        &mut self.tabs[self.cur]
    }

    pub fn display_name(&self, i: usize) -> String {
        let t = &self.tabs[self.cur];
        let n = t.list.leaf(i);
        let l = n.to_lowercase();
        // Explorer always hides shortcut extensions.
        if t.virt.is_empty() && !t.list.entries[i].is_dir() && (!self.set.ext || l.ends_with(".lnk") || l.ends_with(".url"))
            && let Some(p) = n.rfind('.')
            && p > 0
        {
            return n[..p].to_string();
        }
        n
    }

    // ---------------------------------------------------------- navigation

    fn look_for(&self, path: &str) -> Look {
        if let Some(l) = self.set.looks.get(&path.to_lowercase()) {
            return l.clone();
        }
        let is = |id: &windows_core::GUID| shell::known_folder(id).is_some_and(|k| k.eq_ignore_ascii_case(path));
        let low = path.to_lowercase();
        let under = |id: &windows_core::GUID| shell::known_folder(id).is_some_and(|k| {
            let k = k.to_lowercase();
            low == k || low.starts_with(&format!("{k}\\"))
        });
        let mut l = Look::new(View::Details);
        // Defaults from Explorer's own FolderTypes table.
        if path == HOME {
            l = Look { sort: SortBy::Modified, desc: true, ..l }; // recent files, newest first
        } else if path == THIS_PC {
            l.view = View::Tiles;
        } else if path == NETWORK {
            l = Look { view: View::Tiles, group: GroupBy::Prop(columns::at("System.Category")), ..l };
        } else if path == BACKGROUNDS {
            l = Look { view: View::Large, group: GroupBy::Type, ..l };
        } else if path == GALLERY {
            l = Look { view: View::Large, sort: SortBy::Modified, desc: true, group: GroupBy::Month, ..l };
        } else if path == LIBRARIES {
            l.view = View::Large;
        } else if is(&FOLDERID_Downloads) {
            l = Look { sort: SortBy::Modified, desc: true, group: GroupBy::Modified, ..l };
        } else if under(&FOLDERID_Pictures) || under(&FOLDERID_Videos) {
            l.view = View::Large;
        } else if under(&FOLDERID_Music) {
            let p = |k| Col::Prop(columns::at(k));
            l.cols = Some(vec![Col::Name, p("System.Music.TrackNumber"), p("System.Title"), p("System.Music.Artist"), p("System.Music.AlbumTitle")]);
        }
        l
    }

    pub fn open_tab(&mut self, path: &str, front: bool) {
        let loc = Loc::new(&resolve(path));
        self.next_id += 1;
        let look = self.look_for(&loc.path);
        self.tabs.push(Tab::new(self.next_id, loc, look));
        let i = self.tabs.len() - 1;
        self.load(i);
        if front {
            self.switch(i);
        }
        self.redraw();
    }

    fn switch(&mut self, i: usize) {
        self.end_edits();
        self.cur = i.min(self.tabs.len() - 1);
        let (q, t) = (self.tabs[self.cur].query.clone(), self.tabs[self.cur].title.clone());
        self.set_text(E_FIND, &q);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_SEARCH);
            let l = &self.tabs[self.cur].loc.path;
            let t = if self.set.full_path && !l.starts_with("::") { l.clone() } else { t };
            let _ = SetWindowTextW(self.hwnd, PCWSTR(wide(&t).as_ptr()));
        }
        self.sel_changed();
        self.redraw();
    }

    fn close_tab(&mut self, i: usize) {
        self.tabs[i].cancel.store(true, Relaxed);
        self.tabs[i].watch.store(true, Relaxed);
        self.closed.push(self.tabs[i].loc.path.clone());
        if self.tabs.len() == 1 {
            self.acts.push(Act::Close);
            return;
        }
        self.tabs.remove(i);
        let c = if self.cur > i || self.cur == self.tabs.len() { self.cur - 1 } else { self.cur };
        self.switch(c);
    }

    pub fn go(&mut self, path: &str) {
        let path = &resolve(path);
        if path.starts_with("::") && !crate::handover::ours(path) {
            return crate::handover::to_explorer(path); // the Control Panel and other pages
        }
        let loc = Loc::new(path);
        let look = self.look_for(&loc.path);
        let t = self.tab();
        if t.loc.path.eq_ignore_ascii_case(&loc.path) && !t.searching {
            let c = self.cur;
            return self.load(c);
        }
        t.keep_place();
        let from = std::mem::replace(&mut t.loc, loc);
        // Going up selects the folder we came out of.
        if t.loc.path.len() < from.path.len() && from.path.to_lowercase().starts_with(&t.loc.path.to_lowercase()) {
            let rest = from.path[t.loc.path.len()..].trim_start_matches('\\');
            t.pending = rest.split('\\').next().map(|n| (vec![n.to_string()], false));
        }
        t.back.push(from);
        t.fwd.clear();
        t.look = look;
        t.filter = None;
        self.arrive();
    }

    /// Take tabs away from drives that are about to be disconnected.
    fn leave(&mut self, drives: &[String]) {
        let keep = self.cur;
        for i in 0..self.tabs.len() {
            let p = self.tabs[i].loc.path.to_uppercase();
            if drives.iter().any(|d| d.len() == 2 && p.starts_with(d.as_str())) {
                self.cur = i;
                self.go(THIS_PC);
            }
        }
        self.cur = keep;
    }

    fn arrive(&mut self) {
        (self.started, self.timed) = (std::time::Instant::now(), true);
        if self.renaming.is_some() {
            self.end_edits(); // the item being named is no longer on screen
        }
        let t = self.tab();
        t.query.clear();
        (t.searching, t.flat) = (false, false);
        t.title = t.loc.title();
        (t.scroll, t.pan) = (0.0, 0.0);
        t.note.clear();
        t.error = None;
        t.sizes = false;
        t.folder_states.clear();
        t.props.clear();
        t.asked.clear();
        t.folded.clear();
        t.list = Default::default();
        t.virt = Default::default();
        t.order.clear();
        t.groups.clear();
        t.sel.clear();
        t.sel_count = 0;
        t.in_sync = false;
        self.states_asked.clear();
        let c = self.cur;
        self.load(c);
        self.switch(c);
        if self.set.nav_follow {
            self.expand_here();
        }
    }

    /// Several steps back or forward at once.
    fn jump(&mut self, n: i16) {
        let t = self.tab();
        t.keep_place();
        for _ in 1..n.unsigned_abs() {
            let (from, to) = if n < 0 { (&mut t.back, &mut t.fwd) } else { (&mut t.fwd, &mut t.back) };
            let Some(l) = from.pop() else { break };
            to.push(std::mem::replace(&mut t.loc, l));
        }
        self.travel(n < 0);
    }
    fn travel(&mut self, back: bool) {
        let t = self.tab();
        let Some(l) = (if back { t.back.pop() } else { t.fwd.pop() }) else { return };
        t.keep_place();
        if let Some((scroll, name)) = t.places.get(&l.path.to_lowercase()).cloned() {
            t.restore = Some(scroll);
            t.pending = name.map(|n| (vec![n], false));
        }
        let from = std::mem::replace(&mut t.loc, l);
        if back { t.fwd.push(from) } else { t.back.push(from) }
        let p = self.tab().loc.path.clone();
        self.tab().look = self.look_for(&p);
        self.arrive();
    }

    pub fn load(&mut self, i: usize) {
        let tx = self.tx.clone();
        let t = &mut self.tabs[i];
        t.cancel.store(true, Relaxed);
        t.cancel = Arc::new(AtomicBool::new(false));
        t.generation += 1;
        t.again = !t.list.is_empty();
        t.loading = true;
        if t.searching {
            return self.start_search(i);
        }
        if t.loc.path == NETWORK {
            work::net_visible(self.tx.clone());
        }
        work::load(tx, t.id, t.generation, t.loc.clone(), t.wanted(), t.cancel.clone());
    }

    fn start_search(&mut self, i: usize) {
        let (hidden, fast) = (self.set.hidden, self.set.fast_index);
        let tx = self.tx.clone();
        let t = &mut self.tabs[i];
        t.cancel.store(true, Relaxed);
        t.cancel = Arc::new(AtomicBool::new(false));
        t.generation += 1;
        t.searching = true;
        t.loading = true;
        t.note.clear();
        t.error = None;
        t.watch.store(true, Relaxed);
        t.list = Default::default();
        t.virt = Default::default();
        (t.scroll, t.pan) = (0.0, 0.0);
        t.arrange(hidden, false);
        t.sel.clear();
        t.sel_count = 0;
        // From a place that is not a folder, the whole computer.
        let root = if t.loc.fs { t.loc.path.clone() } else { String::new() };
        work::search(tx, t.id, t.generation, root, t.query.clone(), hidden, fast, t.flat, t.cancel.clone());
        self.redraw();
    }

    // ---------------------------------------------------------- messages from workers

    fn pump(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            self.message(m);
        }
        self.redraw();
        if self.timing && self.timed && !self.tabs[self.cur].loading {
            self.timed = false;
            self.paint();
            println!("{} items ready {:.1} ms", self.tabs[self.cur].order.len(), self.started.elapsed().as_secs_f64() * 1000.0);
        }
    }

    fn message(&mut self, m: Msg) {
        let (hidden, superhidden) = (self.set.hidden, self.set.superhidden);
        match m {
            Msg::Loaded { tab, generation, result } => {
                let Some(i) = self.tabs.iter().position(|t| t.id == tab && t.generation == generation) else { return };
                if i == self.cur && self.renaming.is_some() {
                    // Do not pull the list out from under the name editor.
                    self.tabs[i].loading = false;
                    return;
                }
                let t = &mut self.tabs[i];
                if t.again && matches!(&result, Ok(l) if l.partial) {
                    return; // half a list would lose the selection of the other half
                }
                t.loading = false;
                match result {
                    Ok(l) => {
                        t.error = None;
                        t.loading = l.partial;
                        t.in_sync = l.sync;
                        t.loc.fs = l.fs;
                        t.zip = l.zip;
                        t.adopt(l.list, l.virt, hidden, superhidden);
                        t.asked.clear();
                        if !l.partial {
                            if t.loc.path == NETWORK && t.order.is_empty() {
                                t.note = "No computers or devices found.".into();
                            }
                            let start = t.pending.take();
                            let bin = t.loc.path == RECYCLE;
                            if bin {
                                t.watch.store(true, Relaxed);
                                t.watch = Arc::new(AtomicBool::new(false));
                                work::watch_bin(self.tx.clone(), t.id, t.watch.clone());
                            }
                            if l.fs {
                                t.watch.store(true, Relaxed);
                                t.watch = Arc::new(AtomicBool::new(false));
                                work::watch(self.tx.clone(), t.id, t.loc.path.clone(), t.watch.clone());
                            }
                            if !l.fs && !bin {
                                t.watch.store(true, Relaxed);
                                if let Some(z) = &t.zip {
                                    t.watch = Arc::new(AtomicBool::new(false));
                                    work::watch_zip(self.tx.clone(), t.id, z, t.loc.path.clone(), t.watch.clone());
                                }
                            }
                            if t.sizes {
                                work::sizes(self.tx.clone(), t.id, t.loc.path.clone());
                            }
                            if i == self.cur {
                                if let Some((_, rename)) = start {
                                    self.reveal();
                                    if rename {
                                        self.start_rename();
                                    }
                                }
                                if let Some(s) = self.tab().restore.take() {
                                    self.tab().scroll = s;
                                }
                                self.sel_changed();
                                if self.tip.is_some() {
                                    self.tip = self.tip_for(); // what it was about may be gone
                                    self.more_tip();
                                }
                            }
                            self.need_props(i);
                        }
                    }
                    Err(e) => {
                        t.error = Some(e);
                        t.adopt(Default::default(), vec![], hidden, superhidden);
                    }
                }
            }
            Msg::IsFile { tab, generation, path } => {
                let Some(i) = self.tabs.iter().position(|t| t.id == tab && t.generation == generation) else { return };
                self.open_file(&path, String::new());
                if let Some(b) = self.tabs[i].back.pop() {
                    self.tabs[i].loc = b;
                } else if let Some((d, _)) = shell::split(&path) {
                    self.tabs[i].loc = Loc::new(&d);
                }
                if i == self.cur { self.arrive() } else { self.load(i) }
            }
            Msg::Unpinned(error) => {
                if let Some(e) = error {
                    self.tab().note = e;
                }
                (0..self.tabs.len()).filter(|&i| self.tabs[i].loc.path == HOME).collect::<Vec<_>>().into_iter().for_each(|i| self.load(i));
            }
            Msg::Unpacked { path, result } => {
                self.tab().note.clear();
                match result {
                    Ok(Some(p)) if p.to_lowercase().ends_with(".zip") => self.go(&p),
                    Ok(Some(p)) => if let Ok(p) = Pidl::parse(&p) {
                        self.acts.push(Act::Open(vec![p], String::new()));
                    },
                    Ok(None) => if let Ok(p) = Pidl::parse(&path) {
                        self.acts.push(Act::Open(vec![p], String::new()));
                    },
                    Err(e) => self.tab().note = e,
                }
            }
            Msg::Hits { tab, generation, hits, done } => {
                let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab && t.generation == generation) else { return };
                Arc::make_mut(&mut t.list).append(&hits);
                t.sel.resize(t.list.len(), false);
                // Re-sorting huge partial results over and over would waste time.
                if t.list.len() < 20000 || done.is_some() {
                    let sel = std::mem::take(&mut t.sel);
                    t.arrange(hidden, superhidden);
                    t.sel = sel;
                }
                if let Some(n) = done {
                    t.loading = false;
                    t.note = n;
                }
            }
            Msg::Props { tab, dir, items, last } => {
                self.props_busy &= !last;
                let Some(i) = self.tabs.iter().position(|t| t.id == tab && t.loc.path == dir) else { return };
                let t = &mut self.tabs[i];
                for (n, v) in items {
                    let old = t.props.entry(n).or_default();
                    old.retain(|x| !v.iter().any(|y| y.0 == x.0));
                    old.extend(v);
                }
                if last && self.sorts_by_props(i) {
                    self.tabs[i].note.clear();
                    self.rearrange(i);
                }
                if last && i == self.cur
                    && let Some(c) = self.filter_after.take()
                {
                    self.filter_rows(c);
                }
            }
            Msg::Device { path, page } => {
                self.tab().note.clear();
                match page {
                    Some(u) => shell::run(&u, "", "", "open"),
                    None => self.acts.push(Act::Props(vec![path])),
                }
            }
            Msg::NetVisible(v) => self.hidden_net = !v,
            Msg::Changed { tab, path } => {
                if let Some(i) = self.tabs.iter().position(|t| t.id == tab && t.loc.path == path && !t.searching && !t.loading) {
                    self.states_asked.clear();
                    self.load(i);
                }
            }
            Msg::Image { key, image } => {
                let v = image.and_then(|i| self.gfx.as_ref()?.bitmap(&i)).map_or(Img::Missing, Img::Ready);
                self.images.insert(key, v);
            }
            Msg::FolderState { dir, name, state } => {
                self.tabs.iter_mut().filter(|t| t.loc.path == dir).for_each(|t| {
                    t.folder_states.insert(name.clone(), state);
                });
            }
            Msg::Sizes { tab, dir, result } => {
                let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab && t.loc.path == dir) else { return };
                match result {
                    Ok(m) => {
                        let l = Arc::make_mut(&mut t.list);
                        for i in 0..l.len() {
                            if l.entries[i].is_dir()
                                && let Some(&s) = m.get(&l.name(i).to_lowercase())
                            {
                                l.entries[i].size = s;
                                l.entries[i].tag = if cloud::is_cloud_tag(l.entries[i].tag) { l.entries[i].tag } else { DIR_SIZED };
                            }
                        }
                        t.arrange(hidden, superhidden);
                        // Indices are unchanged, so the selection still applies.
                        t.note = String::new();
                    }
                    Err(e) => {
                        t.sizes = false;
                        t.note = format!("Folder sizes unavailable: {e}");
                    }
                }
            }
            Msg::Note(n) => self.tab().note = n,
            Msg::Drive(d) => self.drive = d,
            Msg::Address { web, result } => match result {
                Ok(u) if web => shell::run(&u, "", "", "open"),
                Ok(u) => {
                    shell::clip_text(&u);
                    self.tab().note = "Link copied. Anyone who has it can view the item.".into();
                }
                Err(e) => self.tab().note = e,
            },
            Msg::Preview { token, path, what } => if token == self.preview_token {
                if path != self.preview_path {
                    self.side_scroll = 0.0;
                }
                let host = matches!(what, Preview::Handler);
                self.preview_bmp = None;
                self.pages.clear();
                self.preview = what;
                self.preview_path = path.clone();
                self.acts.push(Act::Preview(host.then_some(path)));
            },
            Msg::Page { token, page, image } => if token == self.preview_token
                && let Some(b) = image.and_then(|i| self.g().bitmap(&i))
                && let Some(p) = self.pages.get_mut(&page)
            {
                p.1 = Some(b);
            },
            Msg::Facts(p, v) => if self.facts.0 == p {
                self.facts.1 = v;
            },
            Msg::Drives => {
                self.reload_all(THIS_PC);
                self.refresh_drives();
            }
            Msg::OpenAll(tab) => {
                self.open_all = Some(tab);
                self.open_items(tab);
                self.open_all = None;
            }
            Msg::TreeChanged(p) => if self.tree.iter().any(|n| n.open && n.path == p) {
                work::nav(self.tx.clone(), p, (self.set.hidden, self.set.superhidden));
            },
            Msg::Tip { path, text } => {
                let on = match &self.hover {
                    Some(Hit::Item(p)) => self.tabs[self.cur].at(*p).map(|i| self.tabs[self.cur].path(i)),
                    Some(Hit::Node(i)) => self.tree.get(*i).map(|n| n.path.clone()),
                    _ => None,
                };
                if on.as_deref() == Some(path.as_str())
                    && let Some((s, _, _)) = &mut self.tip
                {
                    // Under the name, with where files in the cloud are as we say it.
                    let ours: Vec<&str> = s.lines().collect();
                    let extra = if ours.len() > 1 && !ours[ours.len() - 1].contains(':') { format!("\n{}", ours[ours.len() - 1]) } else { String::new() };
                    *s = format!("{}\n{text}{extra}", ours.first().unwrap_or(&""));
                    self.redraw();
                }
            }
            Msg::Nav { under, items, more } => {
                let keep = self.tree_on.clone();
                self.nav_loaded(&under, items, more);
                // The keyboard stays on its folder, or on nothing if that is gone.
                self.tree_on = keep.and_then(|(i, p)| {
                    let is = |k: usize| self.tree.get(k).is_some_and(|n| n.path == p);
                    if is(i) { Some((i, p)) } else { self.tree.iter().position(|n| n.path == p).map(|k| (k, p)) }
                });
                if !more {
                    self.expand_more(&under);
                }
            }
            Msg::OpDone { done, kind, rename, dir } => {
                self.running = self.running.saturating_sub(1);
                let undo_now = self.running == 0 && std::mem::take(&mut self.undo_later) && !done.undo.is_empty();
                if !done.undo.is_empty() {
                    if kind == OpKind::Undo {
                        self.redo.push(done.undo);
                    } else {
                        self.undo.push(done.undo);
                        if kind == OpKind::Do {
                            self.redo.clear();
                        }
                    }
                }
                if let Some(e) = &done.error {
                    // The copy engine has already shown its own dialogs for these.
                    let quiet = [0x800704C7u32, 0x80270000, 0x8000000A].contains(&(e.code().0 as u32));
                    if !quiet {
                        self.tab().note = e.message().trim().to_string();
                    }
                }
                let names: Vec<String> = done.created.iter().filter_map(|p| shell::split(p)).filter(|(d, _)| d.eq_ignore_ascii_case(&dir)).map(|x| x.1).collect();
                if let Some((old, new)) = self.moved.take().filter(|_| done.error.is_none()) {
                    let low = old.to_lowercase();
                    for t in &mut self.tabs {
                        let p = t.loc.path.to_lowercase();
                        if p == low || p.starts_with(&format!("{low}\\")) {
                            t.loc.path = format!("{new}{}", &t.loc.path[old.len()..]);
                            t.title = t.loc.title();
                        }
                    }
                }
                for i in 0..self.tabs.len() {
                    if self.tabs[i].loc.path.eq_ignore_ascii_case(&dir) && !names.is_empty() {
                        // Never take the selection away from under someone who has
                        // since picked something else, perhaps to delete it.
                        if rename || !self.tabs[i].chosen || self.tabs[i].sel_count == 0 {
                            self.tabs[i].pending = Some((names.clone(), rename && i == self.cur));
                        }
                    }
                    if !self.tabs[i].searching {
                        self.load(i);
                    }
                }
                if undo_now {
                    self.cmd(Cmd::Undo);
                }
            }
        }
    }

    pub fn want_folder_state(&mut self, i: usize) {
        let t = &self.tabs[self.cur];
        let (dir, name) = (t.loc.path.clone(), t.list.name(i));
        if self.states_asked.insert(format!("{dir}|{name}")) {
            self.pool.push(Job::FolderState { dir, name });
        }
    }

    // ---------------------------------------------------------- tree

    fn build_tree(&mut self) {
        let mut v = vec![];
        let mut add = |label: &str, path: &str, gap: bool, can_open: bool| v.push(Node { label: label.into(), path: path.into(), depth: 0, open: false, can_open, gap, pin: false });
        add("Home", HOME, false, false);
        add("Gallery", GALLERY, false, false);
        shell::cloud_roots().iter().for_each(|(l, p)| add(l, p, false, true));
        let mut gap = true;
        let s = &self.set;
        for (l, p, on, open) in [("This PC", THIS_PC, s.nav_pc, true), ("Libraries", LIBRARIES, s.nav_libraries, true), ("Network", NETWORK, s.nav_network, true), ("Linux", LINUX, shell::has_linux(), true), ("Recycle Bin", RECYCLE, true, false)] {
            if on {
                add(l, p, std::mem::take(&mut gap), open);
            }
        }
        let mut seen = HashSet::new();
        v.retain(|n| seen.insert(n.path.to_lowercase()));
        self.tree = v;
        self.watch_tree();
        work::nav(self.tx.clone(), "pins".into(), (false, false));
        if let Some(i) = self.tree.iter().position(|n| n.path == THIS_PC) {
            self.toggle_node(i);
        }
    }
    /// Where the pinned folders end and the places start.
    fn places(&self) -> usize {
        self.tree.iter().position(|n| n.path.starts_with("::") && n.path != HOME && n.path != GALLERY).unwrap_or(self.tree.len())
    }

    fn toggle_node(&mut self, i: usize) {
        let d = self.tree[i].depth;
        if self.tree[i].open {
            let n = self.tree[i + 1..].iter().take_while(|n| n.depth > d).count();
            self.tree.drain(i + 1..i + 1 + n);
            self.tree[i].open = false;
        } else {
            self.tree[i].open = true;
            work::nav(self.tx.clone(), self.tree[i].path.clone(), (self.set.hidden, self.set.superhidden));
        }
        self.watch_tree();
        self.redraw();
    }
    /// Follow what happens in the folders that are open in the tree. Drives that
    /// can be pulled out are left alone: Windows would call them in use.
    fn watch_tree(&mut self) {
        let fixed = |p: &str| unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(PCWSTR(wide(&p[..3]).as_ptr())) } == 3;
        let v: Vec<String> = self.tree.iter().filter(|n| n.open && n.path.as_bytes().get(1) == Some(&b':') && n.path.len() >= 3 && fixed(&n.path)).map(|n| n.path.clone()).collect();
        if v != self.tree_watch.0 {
            self.tree_watch.1.store(true, Relaxed);
            self.tree_watch = (v.clone(), Default::default());
            if !v.is_empty() {
                work::watch_tree(self.tx.clone(), v, self.tree_watch.1.clone());
            }
        }
    }
    fn refresh_drives(&mut self) {
        if self.tree.iter().any(|n| n.path == THIS_PC && n.open) {
            work::nav(self.tx.clone(), THIS_PC.into(), (self.set.hidden, self.set.superhidden));
        }
    }
    fn refresh_tree(&mut self) {
        for p in self.tree.iter().filter(|n| n.open && !n.path.starts_with("::")).map(|n| n.path.clone()).collect::<Vec<_>>() {
            work::nav(self.tx.clone(), p, (self.set.hidden, self.set.superhidden));
        }
    }

    fn nav_loaded(&mut self, under: &str, items: Vec<work::NavItem>, more: bool) {
        let node = |i: work::NavItem, depth, can_open| Node { label: i.label, path: i.path, depth, open: false, can_open, gap: false, pin: depth == 0 };
        if under == "pins" {
            let mut v: Vec<Node> = items.into_iter().map(|i| node(i, 0, false)).collect();
            if let Some(f) = v.first_mut() {
                f.gap = true;
            }
            self.tree.retain(|n| !n.pin);
            let at = self.places();
            self.tree.splice(at..at, v);
            return;
        }
        let Some(i) = self.tree.iter().position(|n| n.open && n.path == under) else { return };
        let d = self.tree[i].depth;
        let had = self.tree[i + 1..].iter().take_while(|n| n.depth > d).count();
        if had > 0 {
            // The network's list only grows while it is open.
            let kids = self.tree[i + 1..i + 1 + had].iter().filter(|n| n.depth == d + 1).count();
            if under == NETWORK && kids >= items.len() {
                return;
            }
            // Folders that were open stay so.
            let mut was: HashMap<String, Vec<Node>> = HashMap::new();
            let mut at = String::new();
            for n in self.tree.drain(i + 1..i + 1 + had) {
                if n.depth == d + 1 {
                    at = n.path.to_lowercase();
                }
                was.entry(at.clone()).or_default().push(n);
            }
            self.tree[i].can_open = !items.is_empty() || more;
            let v: Vec<Node> = items.into_iter().flat_map(|x| match was.remove(&x.path.to_lowercase()) {
                Some(mut v) => {
                    v[0].label = x.label;
                    v
                }
                None => vec![node(x, d + 1, true)],
            }).collect();
            self.tree.splice(i + 1..i + 1, v);
            return self.watch_tree();
        }
        if items.is_empty() && !more {
            self.tree[i].can_open = false;
        }
        self.tree.splice(i + 1..i + 1, items.into_iter().map(|x| node(x, d + 1, true)));
    }

    // ---------------------------------------------------------- selection helpers

    fn layout(&self) -> Layout {
        layout(&self.tabs[self.cur], self.items.w, self.items.h, self.set.compact)
    }

    fn reveal(&mut self) {
        let mut l = self.layout();
        if let Some(g) = l.folded(self.tabs[self.cur].focus).filter(|_| self.tabs[self.cur].sel_count > 0) {
            let t = self.tab();
            let n = t.groups[g].0.clone();
            t.folded.remove(&n);
            l = self.layout();
        }
        let a = self.items;
        let t = self.tab();
        if t.order.is_empty() {
            return;
        }
        let c = l.cell(t.focus.min(t.order.len() - 1));
        let (lo, hi, page) = if l.sideways { (c.x, c.right(), a.w) } else { (c.y, c.bottom(), a.h) };
        if lo < t.scroll {
            t.scroll = lo;
        } else if hi > t.scroll + page {
            t.scroll = hi - page;
        }
    }

    fn sel_changed(&mut self) {
        if self.set.side != Side::None {
            unsafe {
                SetTimer(Some(self.hwnd), T_PREVIEW, 180, None);
            }
        }
    }

    fn want_facts(&mut self) {
        let t = &self.tabs[self.cur];
        let [i] = t.selected()[..] else { return };
        let p = t.path(i);
        // Nothing to ask of what is inside an archive or not a file.
        if self.facts.0 == p || t.is_folder(i) || t.zip_here().is_some() || p.starts_with("::") || t.virt.get(i).is_some_and(|v| !v.is_fs) {
            return;
        }
        self.facts = (p.clone(), vec![]);
        work::facts(self.tx.clone(), p, t.list.entries[i].attrs & cloud::ATTR_RECALL_ON_DATA != 0);
    }
    fn want_preview(&mut self) {
        self.preview_token += 1;
        if self.set.side == Side::Details {
            return self.want_facts();
        }
        if self.set.side != Side::Preview {
            return;
        }
        let t = &self.tabs[self.cur];
        let sel = t.selected();
        let note = |a: &mut App, s: &str| {
            a.preview = if s.is_empty() { Preview::None } else { Preview::Note(s.into()) };
            a.preview_path.clear();
            a.acts.push(Act::Preview(None));
        };
        let [i] = sel[..] else {
            return note(self, if sel.is_empty() { "Select a file or folder to preview." } else { "Select one item to preview." });
        };
        let (p, dir) = (t.path(i), t.is_folder(i) || t.virt.get(i).is_some_and(|v| v.folder && v.is_fs));
        // Previewing would download an online-only file.
        if !dir && (t.cloud(i) == CloudState::OnlineOnly || t.list.entries[i].attrs & cloud::ATTR_RECALL_ON_DATA != 0) {
            if !self.in_drive(&p) {
                return note(self, work::ONLINE_ONLY);
            }
            let (k, q) = (self.scale, self.side_rect);
            let px = |v: f32| (v * k).max(64.0) as u32;
            return work::online_preview(self.tx.clone(), self.preview_token, p, (px(q.w - 32.0), px(q.h - 90.0)));
        }
        if p.starts_with("::") {
            return note(self, "No preview available.");
        }
        let px = |v: f32| (v * self.scale).max(64.0) as u32;
        let q = self.side_rect;
        work::preview(self.tx.clone(), self.preview_token, p, dir, self.set.hidden, (px(q.w - 32.0), px(q.h - 90.0)));
    }

    /// Whether SwiftDrive is running and syncs this item.
    pub fn in_drive(&self, p: &str) -> bool {
        self.drive.as_ref().is_some_and(|d| d.running && d.covers(p))
    }
    /// SwiftDrive, running or not, when the folder on screen is its.
    pub fn drive_here(&self) -> Option<&crate::drive::Drive> {
        self.drive.as_deref().filter(|d| d.covers(&self.tabs[self.cur].loc.path))
    }
    /// An item's sync state and what to say about it. What SwiftDrive knows
    /// goes before what the file's attributes tell.
    pub fn cloud_of(&self, i: usize) -> (CloudState, String) {
        let t = &self.tabs[self.cur];
        let s = t.cloud(i);
        if (t.in_sync || s != CloudState::None) && let Some((s, text)) = self.drive.as_ref().filter(|d| !d.marks.is_empty()).and_then(|d| d.mark(&t.path(i))) {
            return (*s, text.clone());
        }
        (s, s.label().into())
    }

    fn reload_all(&mut self, path: &str) {
        for i in 0..self.tabs.len() {
            if self.tabs[i].loc.path == path && !self.tabs[i].loading {
                self.load(i);
            }
        }
    }
    /// Ask Windows to say when drives change.
    fn listen(&mut self) {
        self.letters = unsafe { windows::Win32::Storage::FileSystem::GetLogicalDrives() };
        let how = SHCNRF_ShellLevel | SHCNRF_InterruptLevel | SHCNRF_NewDelivery;
        let drives = SHCNE_DRIVEADD | SHCNE_DRIVEREMOVED | SHCNE_MEDIAINSERTED | SHCNE_MEDIAREMOVED | SHCNE_NETSHARE | SHCNE_NETUNSHARE | SHCNE_RENAMEFOLDER;
        if let Ok(p) = Pidl::parse(THIS_PC) {
            let e = SHChangeNotifyEntry { pidl: p.0, fRecursive: false.into() };
            unsafe { SHChangeNotifyRegister(self.hwnd, how, drives.0 as i32, WM_DRIVES, 1, &e) };
        }
    }

    /// Follow SwiftDrive, closely while a synced folder is on screen.
    pub fn watch_drive(&mut self) {
        let on = self.tabs[self.cur].in_sync;
        if let Some(near) = &self.drive_near {
            return near.store(on, Relaxed);
        }
        let near = Arc::new(AtomicBool::new(on));
        work::follow_drive(self.tx.clone(), near.clone());
        self.drive_near = Some(near);
    }

    fn sel_paths(&self) -> Vec<String> {
        let t = &self.tabs[self.cur];
        t.selected().into_iter().map(|i| t.path(i)).collect()
    }

    fn sel_pidls(&self) -> Vec<Pidl> {
        let t = &self.tabs[self.cur];
        let s = t.selected();
        if !t.virt.is_empty() {
            return s.into_iter().filter_map(|i| t.virt.get(i).and_then(|v| if v.pidl.0.is_null() { Pidl::parse(&v.parse).ok() } else { Some(v.pidl.clone()) })).collect();
        }
        let v: Vec<(String, u32)> = s.into_iter().map(|i| (t.list.name(i), t.list.entries[i].attrs)).collect();
        shell::pidls_in(&t.loc.path, &v)
    }

    fn move_to(&mut self, pos: usize) {
        let (c, s) = (down(VK_CONTROL), down(VK_SHIFT));
        let t = self.tab();
        if c && !s {
            t.focus = pos;
        } else {
            t.select(pos, false, s);
        }
        self.keys = true;
        self.reveal();
        self.sel_changed();
        self.redraw();
    }

    fn unzip(&mut self, zip: String) {
        let to = zip[..zip.len() - 4].to_string();
        if let Some((dir, _)) = shell::split(&zip) {
            self.begin(Op::Unzip { zip, to }, OpKind::Do, false, dir);
        }
    }
    /// Open a file, which may be inside a zip.
    fn open_file(&mut self, p: &str, dir: String) {
        if shell::split(p).is_some_and(|(d, _)| archive::looks(&d)) {
            self.tab().note = "Unpacking…".into();
            work::unpack(self.tx.clone(), p.into());
        } else if let Ok(p) = Pidl::parse(p) {
            self.acts.push(Act::Open(vec![p], dir));
        }
    }
    /// The names of the selected items inside the zip shown.
    fn sel_members(&self) -> Option<(String, Vec<String>)> {
        let t = &self.tabs[self.cur];
        let (z, at) = t.zip_here()?;
        let base = if at.is_empty() { at } else { at + "/" };
        Some((z.into(), t.selected().into_iter().map(|i| format!("{base}{}", t.list.name(i))).collect()))
    }
    /// Paste into a folder or a zip. Copied files run through our own engine.
    fn paste_to(&mut self, to: String, zip: bool) {
        if !zip && !shell::is_fonts(&to) && let Some((f, cut)) = shell::clip_files() {
            let items: Vec<Pidl> = f.iter().filter_map(|p| Pidl::parse(p).ok()).collect();
            self.cut.clear();
            self.operate(if cut { Op::Move { items, to } } else { Op::Copy { items, to } }, false);
            if cut {
                clear_clip();
            }
        } else if let Some((items, cut)) = shell::clip_names()
            && archive::mine(&items, zip, cut)
        {
            self.cut.clear();
            self.operate(Op::Take { items, to, cut }, false);
            if cut {
                clear_clip();
            }
        } else if let Ok(p) = Pidl::parse(&to) {
            self.acts.push(Act::Paste(p, false));
        }
    }

    fn open_items(&mut self, new_tab: bool) {
        let t = &self.tabs[self.cur];
        let sel = t.selected();
        match t.loc.path.as_str() {
            _ if sel.is_empty() => return,
            BACKGROUNDS => return self.cmd(Cmd::Backdrop(None)),
            // Nothing opens from the bin; Explorer shows what it is instead.
            RECYCLE => return self.cmd(Cmd::Properties),
            _ if sel.len() > 15 && self.open_all.is_none() => return self.acts.push(Act::AskOpen(sel.len())),
            _ => {}
        }
        let folder = |i: usize| t.is_folder(i) && !t.path(i).to_lowercase().ends_with(".zip");
        if let [i] = sel[..]
            && (folder(i) || t.virt.get(i).is_some_and(|v| v.folder))
        {
            let p = t.path(i);
            return if new_tab { self.open_tab(&p, false) } else { self.go(&p) };
        }
        // A device: its web page if it has one, or else what it is.
        if let [i] = sel[..]
            && t.loc.path == NETWORK
        {
            let p = t.path(i);
            self.tab().note = "Asking the device…".into();
            return work::device_page(self.tx.clone(), p);
        }
        if let [i] = sel[..]
            && t.list.ext(i) == ".zip"
        {
            let p = t.path(i);
            return self.go(&p);
        }
        let folders: Vec<String> = sel.iter().filter(|&&i| folder(i)).map(|&i| t.path(i)).collect();
        folders.iter().for_each(|p| self.open_tab(p, false));
        if folders.len() < sel.len() {
            let dir = self.tabs[self.cur].loc.path.clone();
            let t = &self.tabs[self.cur];
            // A shortcut to a folder should navigate here, not open a new window.
            if let [i] = sel[..]
                && t.list.ext(i) == ".lnk"
                && let Some(target) = { let p = t.path(i); work::within(1500, move || shortcut_folder(&p)).flatten() }
            {
                return self.go(&target);
            }
            if self.tabs[self.cur].zip_here().is_some() {
                let files: Vec<String> = sel.iter().filter(|&&i| !self.tabs[self.cur].is_folder(i)).map(|&i| self.tabs[self.cur].path(i)).collect();
                return files.iter().for_each(|p| self.open_file(p, String::new()));
            }
            let p = self.sel_pidls();
            self.acts.push(Act::Open(p, if self.tabs[self.cur].loc.fs { dir } else { String::new() }));
        }
    }

    // ---------------------------------------------------------- commands

    fn relook(&mut self, f: impl FnOnce(&mut Look)) {
        let (h, s) = (self.set.hidden, self.set.superhidden);
        let t = &mut self.tabs[self.cur];
        f(&mut t.look);
        let keep = if t.sel_count > 0 { t.at(t.focus) } else { None };
        t.arrange(h, s);
        t.focus = keep.and_then(|k| t.order.iter().position(|&i| i as usize == k)).unwrap_or(0);
        t.anchor = t.focus;
        let (k, l) = (t.loc.path.to_lowercase(), t.look.clone());
        self.set.looks.insert(k, l);
        let c = self.cur;
        self.need_props(c);
        self.reveal();
        self.redraw();
    }

    fn sorts_by_props(&self, i: usize) -> bool {
        let t = &self.tabs[i];
        matches!(t.look.sort, SortBy::Prop(_)) || matches!(t.look.then, Some((SortBy::Prop(_), _))) || matches!(t.look.group, GroupBy::Prop(_)) || matches!(t.filter, Some((GroupBy::Prop(_), _)))
    }
    /// Sort again without losing the selection or the place.
    fn rearrange(&mut self, i: usize) {
        let (h, s) = (self.set.hidden, self.set.superhidden);
        let t = &mut self.tabs[i];
        let keep = t.at(t.focus);
        t.arrange(h, s);
        t.focus = keep.and_then(|k| t.order.iter().position(|&i| i as usize == k)).unwrap_or(0);
        t.anchor = t.focus;
        self.redraw();
    }
    /// Sorting by a property needs it for every file, not only those on screen.
    fn need_props(&mut self, i: usize) {
        if self.sorts_by_props(i) || self.filter_after.is_some() {
            let t = &self.tabs[i];
            if t.virt.is_empty() && !t.loading {
                let all = (0..t.list.len()).map(|k| (t.list.name(k), t.list.entries[k].attrs & cloud::ATTR_RECALL_ON_DATA != 0)).filter(|n| !t.asked.contains(&n.0)).collect::<Vec<_>>();
                if !all.is_empty() {
                    self.tabs[i].note = "Reading file details…".into();
                    self.ask_props(i, all);
                }
            }
        }
    }
    fn ask_props(&mut self, i: usize, names: Vec<(String, bool)>) {
        let mut cols = self.tabs[i].wanted();
        if let Some(Col::Prop(k)) = self.filter_after {
            cols.push(k);
        }
        self.props_busy = true;
        let t = &mut self.tabs[i];
        t.asked.extend(names.iter().map(|n| n.0.clone()));
        work::props(self.tx.clone(), t.id, t.loc.path.clone(), names, cols, t.cancel.clone());
    }
    /// After drawing: read what was missing on screen.
    pub fn fetch_props(&mut self) {
        let mut v = std::mem::take(&mut self.props_want);
        if !self.props_busy && !v.is_empty() {
            let c = self.cur;
            v.retain(|n| !self.tabs[c].asked.contains(&n.0));
            if !v.is_empty() {
                self.ask_props(c, v);
            }
        }
    }

    fn set_columns(&mut self, f: impl FnOnce(&mut Vec<Col>)) {
        let searching = self.tabs[self.cur].searching;
        let mut c = self.tabs[self.cur].columns();
        f(&mut c);
        if searching {
            c.retain(|c| *c != Col::Folder); // always there while searching
        }
        self.relook(|l| l.cols = Some(c));
        self.columns_changed();
    }
    fn columns_changed(&mut self) {
        let c = self.cur;
        let t = self.tab();
        t.props.clear();
        t.asked.clear();
        if !t.virt.is_empty() {
            self.load(c);
        }
        self.need_props(c);
        self.redraw();
    }

    fn column_rows(&self) -> Vec<Row> {
        let have = self.tabs[self.cur].columns();
        let row = |c: Col| Row::new(&c.title().replace('&', "&&"), Kind::Cmd(Cmd::Column(c))).check(have.contains(&c));
        let mut v: Vec<Col> = have.iter().copied().filter(|c| *c != Col::Name).collect();
        for c in [Col::Modified, Col::Type, Col::Size, Col::Created].into_iter().chain(["System.Author", "System.Keywords", "System.Title"].map(|k| Col::Prop(columns::at(k)))) {
            if !v.contains(&c) {
                v.push(c);
            }
        }
        let mut all: Vec<Col> = (0..columns::PROPS.len() as u8).map(Col::Prop).filter(|c| !v.contains(c)).collect();
        all.sort_by_key(|c| c.title().to_lowercase());
        let mut rows: Vec<Row> = v.into_iter().map(row).collect();
        rows.extend([Row::sep(), Row::new("&More", Kind::Sub(all.into_iter().map(row).collect())), Row::new("&Usual columns", Kind::Cmd(Cmd::UsualColumns)).on(self.tabs[self.cur].look.cols.is_some())]);
        rows
    }

    /// The groups a column has, to pick which ones to show.
    fn filter_rows(&mut self, c: Col) {
        let Some(by) = c.group() else { return };
        let t = &self.tabs[self.cur];
        if let Col::Prop(k) = c
            && t.virt.is_empty() && (0..t.list.len()).any(|i| t.prop(i, k).is_none())
        {
            self.filter_after = Some(c);
            let i = self.cur;
            self.tab().asked.clear();
            return self.need_props(i);
        }
        let now = model::now_filetime();
        let mut v: Vec<(u32, String)> = (0..t.list.len() as u32).filter(|&i| self.set.hidden || t.list.entries[i as usize].attrs & engine::ATTR_HIDDEN == 0).map(|i| t.bucket(by, &t.list, i, now)).collect::<HashSet<_>>().into_iter().collect();
        v.sort();
        v.truncate(60);
        let on = |s: &String| matches!(&t.filter, Some((b, w)) if *b == by && w.contains(s));
        let mut rows: Vec<Row> = v.iter().enumerate().map(|(i, (_, s))| Row::new(&if s.is_empty() { "(None)".into() } else { s.replace('&', "&&") }, Kind::Cmd(Cmd::Filter(i as u16))).check(on(s))).collect();
        rows.extend([Row::sep(), Row::new("Show &all", Kind::Cmd(Cmd::NoFilter)).on(t.filter.is_some())]);
        self.filter_menu = Some((by, v.into_iter().map(|x| x.1).collect()));
        let q = self.hits.iter().find(|h| h.1 == Hit::Column(c)).map_or(self.content, |h| h.0);
        let pt = self.to_screen(q.x, q.bottom());
        self.acts.push(Act::Rows(rows, pt));
    }

    fn fit(&mut self, c: Col) {
        let t = &self.tabs[self.cur];
        let g = self.gfx.as_ref().unwrap();
        let extra = if c == Col::Name { 58.0 } else { 22.0 };
        let most = t.order.iter().take(5000).map(|&i| g.measure(&self.cell_text(i as usize, c), crate::gfx::F::Left)).fold(g.measure(c.title(), crate::gfx::F::SmallLeft) + 10.0, f32::max);
        self.size_column(c, (most + extra).min(900.0));
    }

    fn size_column(&mut self, c: Col, w: f32) {
        self.set.col_w[c.index()] = w.clamp(48.0, 1200.0);
        self.set.name_set |= c == Col::Name;
    }

    fn below(&self, c: Cmd) -> POINT {
        let q = self.hits.iter().find(|(_, h)| *h == Hit::Cmd(c)).map_or(r(self.content.x + 8.0, self.content.y, 0.0, 0.0), |h| h.0);
        self.to_screen(q.x, q.bottom() + 2.0)
    }
    fn to_screen(&self, x: f32, y: f32) -> POINT {
        let mut p = POINT { x: (x * self.scale) as i32, y: (y * self.scale) as i32 };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut p);
        }
        p
    }

    fn operate(&mut self, op: Op, rename: bool) {
        let dir = match &op {
            Op::Copy { to, .. } | Op::Move { to, .. } | Op::Take { to, .. } => to.clone(),
            _ => self.tabs[self.cur].loc.path.clone(),
        };
        self.begin(op, OpKind::Do, rename, dir);
    }
    fn begin(&mut self, op: Op, kind: OpKind, rename: bool, dir: String) {
        self.running += 1;
        self.last_op = std::time::Instant::now();
        self.tabs.iter_mut().filter(|t| t.loc.path.eq_ignore_ascii_case(&dir)).for_each(|t| t.chosen = false);
        work::operate(self.tx.clone(), self.theme, op, kind, rename, dir);
    }

    fn look(&self) -> jobs::Look {
        jobs::Look { owner: self.hwnd.0 as isize, theme: self.theme }
    }

    fn sort_items(&self) -> Vec<M> {
        let look = &self.tabs[self.cur].look;
        let s = |l, k| M::Item(l, Cmd::Sort(k), look.sort == k, true);
        let g = |l, k| M::Item(l, Cmd::Group(k), look.group == k, true);
        let mut v = vec![s("Name", SortBy::Name), s("Date modified", SortBy::Modified), s("Type", SortBy::Type), s("Size", SortBy::Size), s("Date created", SortBy::Created)];
        if self.tabs[self.cur].in_sync {
            v.push(s("Status", SortBy::Status));
        }
        // Extra columns in use can be sorted and grouped by as well.
        let more: Vec<Col> = self.tabs[self.cur].columns().into_iter().filter(|c| matches!(c, Col::Prop(_))).collect();
        v.extend(more.iter().map(|c| s(c.title(), c.sort().unwrap())));
        let mut groups = vec![g("(None)", GroupBy::None), g("Name", GroupBy::Name), g("Date modified", GroupBy::Modified), g("Month", GroupBy::Month), g("Type", GroupBy::Type), g("Size", GroupBy::Size), g("Date created", GroupBy::Created)];
        if self.tabs[self.cur].in_sync {
            groups.push(g("Status", GroupBy::Status));
        }
        groups.extend(more.iter().map(|c| g(c.title(), c.group().unwrap())));
        v.extend([
            M::Sep, M::Item("Ascending", Cmd::Asc, !look.desc, true), M::Item("Descending", Cmd::Desc, look.desc, true), M::Sep,
            M::Sub("Group by", groups),
        ]);
        v
    }
    fn view_items(&self) -> Vec<M> {
        let look = &self.tabs[self.cur].look;
        let labels = ["Extra large icons\tCtrl+Shift+1", "Large icons\tCtrl+Shift+2", "Medium icons\tCtrl+Shift+3", "Small icons\tCtrl+Shift+4", "List\tCtrl+Shift+5", "Details\tCtrl+Shift+6", "Tiles\tCtrl+Shift+7", "Content\tCtrl+Shift+8"];
        let mut v: Vec<M> = VIEWS.iter().zip(labels).map(|((k, _), l)| M::Item(l, Cmd::View(*k), look.view == *k, true)).collect();
        let s = &self.set;
        v.extend([
            M::Sep, M::Item("Details pane\tAlt+Shift+P", Cmd::DetailsPane, s.side == Side::Details, true), M::Item("Preview pane\tAlt+P", Cmd::PreviewPane, s.side == Side::Preview, true), M::Sep,
            M::Sub("Show", vec![
                M::Item("Navigation pane", Cmd::NavPane, s.nav_pane, true), M::Item("Compact view", Cmd::Compact, s.compact, true),
                M::Item("File name extensions", Cmd::Extensions, s.ext, true), M::Item("Hidden items", Cmd::Hidden, s.hidden, true),
                M::Item("Protected system files", Cmd::Protected, s.superhidden, s.hidden), M::Item("Item check boxes", Cmd::CheckBoxes, s.checks, true),
            ]),
        ]);
        v
    }

    pub fn cmd(&mut self, c: Cmd) {
        let t = &self.tabs[self.cur];
        let (fs, dir, has) = (t.loc.fs && !t.searching, t.loc.path.clone(), t.sel_count > 0);
        let real = t.loc.fs;
        match c {
            Cmd::NewTab => self.open_tab(if self.set.start_pc { THIS_PC } else { HOME }, true),
            Cmd::CloseTab => self.close_tab(self.cur),
            Cmd::NewWindow => new_window(&dir),
            Cmd::Back => self.travel(true),
            Cmd::Forward => self.travel(false),
            Cmd::Up => {
                if let Some(p) = self.tabs[self.cur].loc.parent() {
                    self.go(&p.path);
                }
            }
            Cmd::Refresh => {
                self.states_asked.clear();
                self.images.retain(|_, v| matches!(v, Img::Waiting));
                self.load(self.cur);
            }
            Cmd::EndSearch => {
                self.set_text(E_FIND, "");
                if self.tabs[self.cur].searching {
                    self.arrive();
                }
            }
            Cmd::MenuNew => {
                let p = self.below(c);
                match Pidl::parse(&dir) {
                    Ok(d) if fs => self.acts.push(Act::New(d, dir, p)),
                    _ => self.acts.push(Act::Menu(vec![M::Item("Folder\tCtrl+Shift+N", Cmd::NewFolder, false, self.tabs[self.cur].writable()), M::Item("Text document", Cmd::NewText, false, self.tabs[self.cur].writable())], p)),
                }
            }
            Cmd::MenuSort => {
                let v = self.sort_items();
                let p = self.below(c);
                self.acts.push(Act::Menu(v, p));
            }
            Cmd::MenuView => {
                let v = self.view_items();
                let p = self.below(c);
                self.acts.push(Act::Menu(v, p));
            }
            Cmd::MenuCloud => {
                let p = self.below(c);
                let v = self.drive_rows(has);
                self.acts.push(Act::Rows(v, p));
            }
            Cmd::MenuMore => {
                let p = self.below(c);
                let local = real && dir.as_bytes().get(1) == Some(&b':');
                let mut v: Vec<M> = self.spilled.iter().map(|&(l, c, on)| M::Item(l, c, false, on)).collect();
                if !v.is_empty() {
                    v.push(M::Sep);
                }
                v.extend(vec![
                    M::Item("Undo\tCtrl+Z", Cmd::Undo, false, !self.undo.is_empty()), M::Item("Redo\tCtrl+Y", Cmd::Redo, false, !self.redo.is_empty()), M::Sep,
                    M::Item("Copy as path\tCtrl+Shift+C", Cmd::CopyPath, false, true), M::Item("Paste shortcut", Cmd::PasteLink, false, self.can_paste && fs), M::Item("Open in Terminal", Cmd::Terminal, false, real),
                    M::Item("Pin to Quick access", Cmd::PinHome, false, real), M::Sep,
                    M::Item("Select all\tCtrl+A", Cmd::SelectAll, false, true), M::Item("Select none", Cmd::SelectNone, false, has), M::Item("Invert selection", Cmd::Invert, false, true), M::Sep,
                    M::Item("Show folder sizes (administrator)", Cmd::Sizes, self.tabs[self.cur].sizes, local && fs), M::Item("Fast index search (administrator)", Cmd::FastIndex, self.set.fast_index, true), M::Sep,
                    M::Item("Map network drive…", Cmd::MapDrive, false, true), M::Item("Disconnect network drive…", Cmd::UnmapDrive, false, true), M::Item("Add a network location…", Cmd::AddPlace, false, true),
                    M::Sub("Network and devices", vec![M::Item("Network and Sharing Centre", Cmd::NetCentre, false, true), M::Item("Advanced sharing settings", Cmd::NetSettings, false, true), M::Item("Printers and scanners", Cmd::Printers, false, true), M::Item("Remote Desktop Connection", Cmd::RemoteDesktop, false, true)]), M::Sep,
                    M::Item("Backgrounds", Cmd::Backgrounds, false, true),
                    M::Sub("Options", vec![
                        M::Item("Start at This PC", Cmd::StartPc, self.set.start_pc, true), M::Item("Open items with a single click", Cmd::SingleClick, self.set.one_click, true), M::Sep,
                        M::Item("Clear history of files, addresses and searches", Cmd::ClearHistory, false, true), M::Sep,
                        M::Item("Use SwiftExplorer in place of File Explorer", Cmd::DefaultApp, crate::replace::is_on(), true),
                    ]),
                    M::Item("Reopen closed tab\tCtrl+Shift+T", Cmd::Reopen, false, !self.closed.is_empty()),
                    M::Item("New window\tCtrl+N", Cmd::NewWindow, false, true), M::Item("Properties\tAlt+Enter", Cmd::Properties, false, true),
                ]);
                self.acts.push(Act::Menu(v, p));
            }
            Cmd::MenuColumns => {}
            Cmd::Column(k) => self.set_columns(|c| if c.contains(&k) { c.retain(|x| *x != k) } else { c.push(k) }),
            Cmd::UsualColumns => {
                self.relook(|l| l.cols = None);
                self.columns_changed();
            }
            Cmd::Fit(k) => self.fit(k),
            Cmd::FitAll => self.tabs[self.cur].columns().into_iter().for_each(|k| self.fit(k)),
            Cmd::Filter(n) => if let Some((by, names)) = self.filter_menu.take()
                && let Some(s) = names.get(n as usize).cloned()
            {
                let t = self.tab();
                let mut w = t.filter.take().filter(|f| f.0 == by).map_or(HashSet::new(), |f| f.1);
                if !w.remove(&s) {
                    w.insert(s);
                }
                t.filter = (!w.is_empty()).then_some((by, w));
                t.clear_sel();
                t.scroll = 0.0;
                self.rearrange(self.cur);
            },
            Cmd::NoFilter => {
                self.tab().filter = None;
                self.rearrange(self.cur);
            }
            Cmd::CloseOne(i) => self.close_tab(i),
            Cmd::CloseOthers(i) => for k in (0..self.tabs.len()).rev().filter(|k| *k != i).collect::<Vec<_>>() {
                self.close_tab(k);
            },
            Cmd::CloseRight(i) => for k in (i + 1..self.tabs.len()).rev() {
                self.close_tab(k);
            },
            Cmd::Duplicate(i) => {
                let p = self.tabs[i].loc.path.clone();
                self.open_tab(&p, true);
            }
            Cmd::Reopen => if let Some(p) = self.closed.pop() {
                self.open_tab(&p, true);
            },
            Cmd::CheckBoxes => self.set.checks = !self.set.checks,
            Cmd::SingleClick => self.set.one_click = !self.set.one_click,
            Cmd::StartPc => self.set.start_pc = !self.set.start_pc,
            Cmd::Protected => {
                self.set.superhidden = !self.set.superhidden;
                self.refresh_tree();
                self.relook(|_| {});
            }
            Cmd::NavLibraries | Cmd::NavNetwork | Cmd::NavPc => {
                let s = &mut self.set;
                let v = match c { Cmd::NavLibraries => &mut s.nav_libraries, Cmd::NavNetwork => &mut s.nav_network, _ => &mut s.nav_pc };
                *v = !*v;
                self.build_tree();
            }
            Cmd::NavFollow => {
                self.set.nav_follow = !self.set.nav_follow;
                if self.set.nav_follow {
                    self.expand_here();
                }
            }
            Cmd::MapDrive | Cmd::UnmapDrive => self.acts.push(Act::MapDrive(c == Cmd::MapDrive)),
            Cmd::AddPlace => shell::run("rundll32.exe", "shwebsvc.dll,AddNetPlaceRunDll", "", "open"),
            Cmd::NetSettings => shell::run("control.exe", "/name Microsoft.NetworkAndSharingCenter /page Advanced", "", "open"),
            Cmd::NetCentre => shell::run("control.exe", "/name Microsoft.NetworkAndSharingCenter", "", "open"),
            Cmd::Printers => shell::run("ms-settings:printers", "", "", "open"),
            Cmd::RemoteDesktop => shell::run("mstsc.exe", "", "", "open"),
            Cmd::DefaultApp => {
                let on = !crate::replace::is_on();
                let h = self.hwnd;
                if on { crate::announce::start(h) } else { crate::announce::stop() }
                self.tab().note = match crate::replace::set(on) {
                    Ok(()) if on => "Windows now opens folders, archives and searches with SwiftExplorer. The same entry turns this off.".into(),
                    Ok(()) => "Windows opens folders with File Explorer again.".into(),
                    Err(e) => e.message().trim().to_string(),
                };
            }
            Cmd::NewFolder | Cmd::NewText if self.tabs[self.cur].zip_here().is_some() => {
                let t = &self.tabs[self.cur];
                let (zip, at) = t.zip_here().map(|(z, a)| (z.to_string(), a)).unwrap();
                let have: HashSet<String> = (0..t.list.len()).map(|i| t.list.name(i).to_lowercase()).collect();
                let (stem, ext) = if c == Cmd::NewFolder { ("New folder", "") } else { ("New Text Document", ".txt") };
                let name = (1..).map(|n| if n == 1 { format!("{stem}{ext}") } else { format!("{stem} ({n}){ext}") }).find(|n| !have.contains(&n.to_lowercase())).unwrap();
                let member = Some(if at.is_empty() { name.clone() } else { format!("{at}/{name}") });
                let edit = if c == Cmd::NewFolder { archive::Edit { folder: member, ..Default::default() } } else { archive::Edit { file: member, ..Default::default() } };
                self.operate(Op::Zip { zip, edit, ask: vec![], made: vec![shell::join(&dir, &name)] }, true);
            }
            Cmd::NewFolder if fs => self.operate(Op::New { dir, name: "New folder".into(), file: false }, true),
            Cmd::NewText if fs => self.operate(Op::New { dir, name: "New Text Document.txt".into(), file: true }, true),
            Cmd::Cut | Cmd::Copy if has => {
                let p = self.sel_pidls();
                self.cut = if c == Cmd::Cut { self.sel_paths().into_iter().collect() } else { HashSet::new() };
                self.acts.push(Act::Clip(p, c == Cmd::Cut));
            }
            Cmd::CopyPath => {
                let p = if has { self.sel_paths() } else { vec![dir] };
                shell::clip_text(&p.iter().map(|p| format!("\"{p}\"")).collect::<Vec<_>>().join("\r\n"));
            }
            Cmd::Paste if self.tabs[self.cur].writable() => self.paste_to(dir, !real),
            Cmd::PasteLink if fs => if let Ok(p) = Pidl::parse(&dir) {
                self.acts.push(Act::Paste(p, true));
            },
            Cmd::Cut | Cmd::Delete | Cmd::DeleteForever if dir == BACKGROUNDS => {}
            Cmd::Rename if has => self.start_rename(),
            Cmd::Backdrop(s) if has => {
                let p = self.sel_paths();
                self.tab().note = "Setting the background…".into();
                self.backdrop("The desktop background is set.", move || crate::backdrop::apply(&p, s.map(usize::from)));
            }
            Cmd::LockScreen if has => if let [p] = &self.sel_paths()[..] {
                let p = p.clone();
                self.tab().note = "Setting the lock screen…".into();
                self.backdrop("The lock screen picture is set.", move || crate::backdrop::set_lock(&p));
            },
            Cmd::Fit6(i) => self.backdrop("", move || crate::backdrop::set_fit(i as usize)),
            Cmd::BackStop => self.backdrop("The desktop shows Windows\u{2019} own background again.", || {
                crate::wallengine::close(None);
                crate::backdrop::forget(None)
            }),
            Cmd::BackPause => self.backdrop("", || {
                crate::backdrop::pause();
                Ok(())
            }),
            Cmd::Backgrounds => self.go(BACKGROUNDS),
            Cmd::BackSettings => shell::run("ms-settings:personalization-background", "", "", "open"),
            Cmd::LockSettings => shell::run("ms-settings:lockscreen", "", "", "open"),
            Cmd::WallpaperEngine => self.backdrop("", crate::wallengine::window),
            Cmd::Share if has => self.verb("Windows.ModernShare"),
            Cmd::Delete | Cmd::DeleteForever if has && self.tabs[self.cur].zip_here().is_some() => {
                let (ask, (zip, drop)) = (self.sel_paths(), self.sel_members().unwrap());
                self.operate(Op::Zip { zip, edit: archive::Edit { drop, ..Default::default() }, ask, made: vec![] }, false);
            }
            Cmd::Delete | Cmd::DeleteForever if has => {
                let permanent = c == Cmd::DeleteForever || self.tabs[self.cur].loc.path == RECYCLE;
                let items = self.sel_pidls();
                self.operate(Op::Delete { items, permanent }, false);
            }
            // Meant for what is just being done, not for the step before it.
            Cmd::Undo if self.running > 0 && self.last_op.elapsed().as_secs() < 5 => self.undo_later = true,
            Cmd::MenuSearch => {
                self.recent = crate::find::recent();
                let v = self.search_rows();
                let p = self.below(c);
                self.acts.push(Act::Rows(v, p));
            }
            Cmd::Narrow(k, v) => {
                let q = crate::query::with(&self.get_text(E_FIND), k, v);
                self.set_query(&q);
            }
            Cmd::InFiles => {
                let q = crate::query::inside_out(&self.get_text(E_FIND));
                self.set_query(&q);
            }
            Cmd::Flat(on) => {
                if self.tabs[self.cur].flat != on {
                    self.tab().flat = on;
                    let c = self.cur;
                    self.start_search(c);
                }
            }
            Cmd::Recent(n) => if let Some(q) = self.recent.get(n as usize).cloned() {
                self.set_query(&q);
            },
            Cmd::ForgetSearches => {
                crate::find::remember(None);
                self.tab().note = "The searches made before are forgotten.".into();
            }
            Cmd::Favourite if has => self.verb("pintohomefile"),
            Cmd::Unfavourite if has => self.verb("unpinfromhomefile"),
            Cmd::ClearHistory => {
                unsafe { SHAddToRecentDocs(0, None) };
                shell::set_typed(None);
                crate::find::remember(None);
                self.reload_all(HOME);
                self.tab().note = "The history of recent files, addresses and searches is cleared.".into();
            }
            Cmd::Verb(v) if has => self.verb(v),
            Cmd::RestoreAll => self.acts.push(Act::RestoreAll),
            Cmd::Versions => if let [p] = &self.sel_paths()[..] {
                self.acts.push(Act::Versions(p.clone()));
            },
            Cmd::Pack(ext) if has && real => {
                let p = self.sel_paths();
                self.tab().note = "Making the archive…".into();
                work::make(self.tx.clone(), dir, true, move || crate::info::pack(&p, ext).map(|z| vec![z]));
            }
            Cmd::Jump(n) => self.jump(n),
            Cmd::LeftOut => {
                let v = self.tabs[self.cur].loc.crumbs().into_iter().take(self.left_out).rev().map(|(n, p)| Row::new(&n.replace('&', "&&"), Kind::Path(p)).glyph("\u{E8B7}")).collect();
                let p = self.below(c);
                self.acts.push(Act::Places(v, p));
            }
            Cmd::Typed => {
                let v: Vec<Row> = shell::typed().iter().map(|p| Row::new(&p.replace('&', "&&"), Kind::Path(p.clone()))).collect();
                if v.is_empty() {
                    self.open_address();
                } else {
                    let p = self.to_screen(self.addr_rect.x, self.addr_rect.bottom() + 2.0);
                    self.acts.push(Act::Places(v, p));
                }
            }
            Cmd::ForgetTyped => {
                shell::set_typed(None);
                self.tab().note = "The addresses typed before are forgotten.".into();
            }
            Cmd::CopyAddress => shell::clip_text(&if dir.starts_with("::") { self.tabs[self.cur].title.clone() } else { dir }),
            Cmd::EditAddress => self.open_address(),
            Cmd::Fold(g) => {
                let t = self.tab();
                if let Some(n) = t.groups.get(g).map(|g| g.0.clone())
                    && !t.folded.remove(&n)
                {
                    t.folded.insert(n);
                }
            }
            Cmd::FoldAll(on) => {
                let t = self.tab();
                t.folded = if on { t.groups.iter().map(|g| g.0.clone()).collect() } else { HashSet::new() };
            }
            Cmd::Undo => if let Some(u) = self.undo.pop() {
                self.begin(Op::Undo(u), OpKind::Undo, false, dir);
            },
            Cmd::Redo => if let Some(u) = self.redo.pop() {
                self.begin(Op::Undo(u), OpKind::Redo, false, dir);
            },
            Cmd::SelectAll => self.tab().select_all(),
            Cmd::SelectNone => self.tab().clear_sel(),
            Cmd::Invert => self.tab().invert(),
            Cmd::Properties => {
                let p = if has { self.sel_paths() } else { vec![dir] };
                self.acts.push(Act::Props(p));
            }
            Cmd::OpenWindow if has => self.sel_paths().iter().for_each(|p| new_window(p)),
            Cmd::OpenPlace if has => self.sel_paths().into_iter().for_each(|p| {
                // Of a shortcut it is where the shortcut leads.
                let link = p.to_lowercase().ends_with(".lnk") && !self.tabs[self.cur].searching && dir != HOME;
                let p = if link { let q = p.clone(); work::within(1500, move || link_target(&q)).flatten().unwrap_or(p) } else { p };
                if let Some((d, n)) = shell::split(&p) {
                    self.open_tab(&d, true);
                    self.tab().pending = Some((vec![n], false));
                }
            }),
            Cmd::RunAs if has => self.sel_paths().iter().for_each(|p| shell::run(p, "", &dir, "runas")),
            Cmd::MakeLink if has && real => {
                let p = self.sel_paths();
                work::make(self.tx.clone(), dir, false, move || p.iter().map(|p| crate::info::make_link(p)).collect());
            }
            Cmd::Zip if has && real => {
                let p = self.sel_paths();
                self.tab().note = "Making the archive…".into();
                work::make(self.tx.clone(), dir, true, move || crate::info::zip(&p).map(|z| vec![z]));
            }
            Cmd::Extract if self.tabs[self.cur].zip.is_some() && !real => {
                let zip = self.tabs[self.cur].zip.clone().unwrap();
                self.unzip(zip);
            }
            Cmd::Extract if has && real && self.sel_paths().iter().all(|p| p.to_lowercase().ends_with(".zip")) => self.sel_paths().into_iter().for_each(|p| self.unzip(p)),
            Cmd::Extract if has && real => {
                let p = self.sel_paths();
                self.tab().note = "Extracting…".into();
                work::make(self.tx.clone(), dir, false, move || p.iter().map(|p| crate::info::unzip(p)).collect());
            }
            Cmd::Unpin if has => work::unpin(self.tx.clone(), self.sel_paths()),
            Cmd::OpenSel => self.open_items(false),
            Cmd::OpenTab => self.open_items(true),
            Cmd::EmptyBin => self.acts.push(Act::EmptyBin),
            Cmd::View(v) => self.relook(|l| l.view = v),
            Cmd::Sort(s) => self.relook(|l| {
                l.desc = if l.sort == s { !l.desc } else { starts_down(s) };
                (l.sort, l.then) = (s, None);
            }),
            // By this one too, among those that are equal so far.
            Cmd::SortThen(s) => self.relook(|l| {
                if l.sort == s {
                    l.desc = !l.desc;
                } else {
                    l.then = Some((s, l.then.filter(|t| t.0 == s).map_or(starts_down(s), |t| !t.1)));
                }
            }),
            Cmd::Asc => self.relook(|l| l.desc = false),
            Cmd::Desc => self.relook(|l| l.desc = true),
            Cmd::Group(g) => self.relook(|l| l.group = g),
            Cmd::DetailsPane | Cmd::PreviewPane => {
                let s = if c == Cmd::DetailsPane { Side::Details } else { Side::Preview };
                self.set.side = if self.set.side == s { Side::None } else { s };
                self.acts.push(Act::Preview(None));
                self.sel_changed();
            }
            Cmd::NavPane => self.set.nav_pane = !self.set.nav_pane,
            Cmd::Compact => self.set.compact = !self.set.compact,
            Cmd::Extensions => self.set.ext = !self.set.ext,
            Cmd::Hidden => {
                self.set.hidden = !self.set.hidden;
                self.refresh_tree();
                self.relook(|_| {});
            }
            Cmd::FastIndex => {
                self.set.fast_index = !self.set.fast_index;
                crate::mft::helper::allow_prompt();
            }
            Cmd::Sizes => {
                let on = !self.tabs[self.cur].sizes;
                self.tab().sizes = on;
                crate::mft::helper::allow_prompt();
                self.tab().note = if on { "Reading the drive index…".into() } else { String::new() };
                self.load(self.cur);
            }
            Cmd::KeepLocal | Cmd::FreeSpace if has => {
                let id = self.tabs[self.cur].id;
                work::pin(self.tx.clone(), id, dir, self.sel_paths(), c == Cmd::KeepLocal);
            }
            Cmd::CloudBin => shell::run("https://onedrive.live.com/?id=root&qt=recyclebin", "", "", "open"),
            Cmd::Drive(x) => work::tell_drive(self.tx.clone(), x),
            Cmd::CloudLink | Cmd::CloudWeb => {
                // With nothing picked it is about the folder itself.
                if let [p] = &(if has { self.sel_paths() } else { vec![dir] })[..] {
                    work::address(self.tx.clone(), p.clone(), c == Cmd::CloudWeb);
                    self.tab().note = if c == Cmd::CloudLink { "Making a link…" } else { "Opening OneDrive…" }.into();
                }
            }
            Cmd::Terminal => shell::run("wt.exe", &format!("-d \"{}\"", dir.trim_end_matches('\\')), "", "open"),
            Cmd::PinHome => {
                let p = if has { self.sel_pidls() } else { Pidl::parse(&dir).into_iter().collect() };
                self.acts.push(Act::Verb(p, "pintohome"));
            }
            Cmd::FullScreen => self.acts.push(Act::Full),
            _ => {}
        }
        if matches!(c, Cmd::SelectAll | Cmd::SelectNone | Cmd::Invert | Cmd::Filter(_)) {
            self.sel_changed();
        }
        self.redraw();
    }

    /// A command from the menu of something other than the selection: a folder
    /// in the navigation tree, or "paste into" the folder that was clicked.
    fn cmd_at(&mut self, c: Cmd, p: &str) {
        let pidl = Pidl::parse(p);
        match c {
            Cmd::OpenSel => self.go(p),
            Cmd::OpenTab => self.open_tab(p, false),
            Cmd::OpenWindow => new_window(p),
            Cmd::CopyPath => shell::clip_text(&format!("\"{p}\"")),
            Cmd::Terminal => shell::run("wt.exe", &format!("-d \"{}\"", p.trim_end_matches('\\')), "", "open"),
            Cmd::Properties => self.acts.push(Act::Props(vec![p.into()])),
            Cmd::EmptyBin => self.cmd(c),
            Cmd::Unpin => work::unpin(self.tx.clone(), vec![p.to_string()]),
            Cmd::PinHome => if let Ok(d) = pidl {
                self.acts.push(Act::Verb(vec![d], "pintohome"));
            },
            Cmd::Copy | Cmd::Cut => if let Ok(d) = pidl {
                self.acts.push(Act::Clip(vec![d], c == Cmd::Cut));
            },
            Cmd::Rename => self.rename_node(p),
            Cmd::Delete => if let Ok(d) = pidl {
                // A folder that is shown cannot go while we are in it.
                let low = p.to_lowercase();
                let up = Loc::new(p).parent().map_or(THIS_PC.to_string(), |u| u.path);
                let cur = self.cur;
                for i in 0..self.tabs.len() {
                    let t = self.tabs[i].loc.path.to_lowercase();
                    if t == low || t.starts_with(&format!("{low}\\")) {
                        self.cur = i;
                        self.go(&up);
                    }
                }
                self.cur = cur;
                self.begin(Op::Delete { items: vec![d], permanent: false }, OpKind::Do, false, up);
            },
            Cmd::PasteInto => self.paste_to(p.to_string(), self.tabs[self.cur].zip_here().is_some() || p.to_lowercase().ends_with(".zip")),
            _ => self.cmd(c),
        }
    }

    fn pinned(&self, p: &str) -> bool {
        self.tree.iter().any(|n| (n.pin || n.path.ends_with("OneDrive")) && n.path.eq_ignore_ascii_case(p))
    }

    /// Something about the background, away from the window: Windows can take a while.
    fn backdrop(&self, done: &'static str, f: impl FnOnce() -> Result<()> + Send + 'static) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            shell::com_init();
            tx.send(Msg::Note(f().map_or_else(|e| e.message().trim().to_string(), |_| done.into())));
        });
    }
    /// Entries that make the selection a background, where it can be one.
    fn backdrop_rows(&self) -> Vec<Row> {
        let t = &self.tabs[self.cur];
        let sel = t.selected();
        let item = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c)).glyph(glyph(c));
        let is = |f: fn(&str) -> bool| sel.iter().all(|&i| !t.is_folder(i) && f(&t.list.ext(i)));
        let engine = t.loc.path == BACKGROUNDS && sel.iter().all(|&i| t.virt.get(i).is_some_and(|v| !v.is_fs));
        let (still, one) = (is(crate::backdrop::is_picture) && !engine, sel.len() == 1);
        if !(still || one && (engine || is(crate::backdrop::is_moving))) {
            return vec![];
        }
        let screens = unsafe { GetSystemMetrics(SM_CMONITORS) }.clamp(1, 16) as u8;
        let mut v = vec![if screens > 1 && one {
            let mut s = vec![item("&All screens", Cmd::Backdrop(None)), Row::sep()];
            s.extend((0..screens).map(|i| Row::new(&format!("Screen &{}{}", i + 1, if i == 0 { " (leftmost)" } else { "" }), Kind::Cmd(Cmd::Backdrop(Some(i))))));
            Row::new("Set as desktop &background", Kind::Sub(s)).glyph("\u{E771}")
        } else {
            item(if one { "Set as desktop &background" } else { "Show as desktop &background slide show" }, Cmd::Backdrop(None))
        }];
        if still && one {
            v.push(item("Set as &lock screen", Cmd::LockScreen));
        }
        v
    }
    fn backdrop_menu(&self) -> Menu {
        let item = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c)).glyph(glyph(c));
        let mut v = self.backdrop_rows();
        v.extend([Row::sep(), item("Open file locat&ion", Cmd::OpenPlace), item("Copy &as path\tCtrl+Shift+C", Cmd::CopyPath), Row::sep(), item("P&roperties\tAlt+Enter", Cmd::Properties)]);
        Menu { rows: v, ..Default::default() }
    }

    /// Right-click menu for the selection.
    fn item_menu(&self) -> (Menu, Option<String>, Option<String>) {
        let t = &self.tabs[self.cur];
        let sel = t.selected();
        let (one, fs) = (sel.len() == 1, t.loc.fs);
        let i = sel[0];
        let (path, ext) = (t.path(i), t.list.ext(i));
        let dirs = sel.iter().all(|&i| t.is_folder(i) || t.virt.get(i).is_some_and(|v| v.folder && !v.parse.to_lowercase().ends_with(".zip")));
        let bin = t.loc.path == RECYCLE;
        let on_disk = !path.starts_with("::") && path.as_bytes().get(1) == Some(&b':') || path.starts_with("\\\\");
        let drive = path.len() == 3;
        // A computer or device, which is not a thing to copy or delete.
        let host = t.loc.path == NETWORK || path.starts_with(r"\\") && !path[2..].contains('\\');
        let share = path.starts_with(r"\\") && !host && !path[2..].trim_end_matches('\\').split_once('\\').is_some_and(|x| x.1.contains('\\'));
        let item = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c)).glyph(glyph(c));
        let mut v = vec![];
        if !bin {
            v.push(item("&Open\tEnter", Cmd::OpenSel).glyph(if dirs { "\u{E838}" } else { "\u{E8E5}" }));
        }
        let mut at = None;
        if dirs && !bin {
            v.push(item("Open in new &tab\tCtrl+Enter", Cmd::OpenTab));
            v.push(item("Open in new &window", Cmd::OpenWindow));
            if one && on_disk {
                at = Some(path.clone());
                v.push(item("&Paste into folder", Cmd::PasteInto).on(self.can_paste));
                v.push(Row::sep());
                v.push(if self.pinned(&path) { item("Unpin from &Quick access", Cmd::Unpin) } else { item("Pin to &Quick access", Cmd::PinHome) });
                v.push(item("Open in Terminal", Cmd::Terminal));
                if share {
                    v.push(item("&Map network drive…", Cmd::MapDrive));
                }
            }
        }
        let file = (one && !dirs && on_disk && !bin && ext != ".lnk").then(|| path.clone());
        let best = one && t.virt.get(sel[0]).is_some_and(|v| v.pinned);
        let fav = (one && !dirs && on_disk && !bin && !path.starts_with(r"\\")).then(|| if best { item("Remove from &Favorites", Cmd::Unfavourite) } else { item("Add to &Favorites", Cmd::Favourite) });
        if file.is_some() {
            if matches!(ext.as_str(), ".exe" | ".bat" | ".cmd" | ".msi" | ".msc" | ".cpl") {
                v.push(item("Run as &administrator", Cmd::RunAs));
            } else {
                v.push(Row::new("Open wit&h", Kind::Sub(vec![Row::new("Loading…", Kind::Note)])).glyph("\u{E7AC}").slot(Slot::OpenWith));
            }
        }
        if on_disk && !bin && !drive && !host {
            v.extend(self.backdrop_rows());
        }
        if t.searching || t.loc.path == HOME || one && ext == ".lnk" && on_disk && !bin {
            v.push(item("Open file locat&ion", Cmd::OpenPlace));
        }
        if fs && !drive {
            v.push(Row::sep());
            if sel.iter().all(|&i| !t.is_folder(i) && is_packed(&t.list.ext(i))) {
                v.push(item("E&xtract all", Cmd::Extract));
            }
            v.extend(fav);
            v.push(Row::new("Compress &to", Kind::Sub(vec![item("&ZIP file", Cmd::Zip), item("&7z file", Cmd::Pack(".7z")).glyph(glyph(Cmd::Zip)), item("&TAR file", Cmd::Pack(".tar")).glyph(glyph(Cmd::Zip))])).glyph(glyph(Cmd::Zip)).on(!t.searching));
            v.push(item("Create &shortcut", Cmd::MakeLink));
        }
        if on_disk && !bin {
            v.push(item("Copy &as path\tCtrl+Shift+C", Cmd::CopyPath));
        }
        if one && on_disk && !bin && !host {
            v.push(item("Restore pre&vious versions", Cmd::Versions));
        }
        if t.in_sync {
            v.extend([Row::sep(), item("Always &keep on this device", Cmd::KeepLocal), item("&Free up space", Cmd::FreeSpace)]);
            if one && self.in_drive(&t.path(sel[0])) {
                v.extend([item("Copy OneDrive &link", Cmd::CloudLink), item("View onl&ine", Cmd::CloudWeb)]);
            }
        }
        v.extend([Row::sep(), item("P&roperties\tAlt+Enter", Cmd::Properties)]);
        let tools: Vec<Tool> = vec![
            ("\u{E8C6}", "Cut", Cmd::Cut, !drive && !host && !share), ("\u{E8C8}", "Copy", Cmd::Copy, !bin && !host), ("\u{E8AC}", "Rename", Cmd::Rename, !bin && !host && !share),
            ("\u{E72D}", "Share", Cmd::Share, !dirs && on_disk && !bin && t.zip_here().is_none()), ("\u{E74D}", "Delete", Cmd::Delete, !drive && !host && !share),
        ];
        let kind = if bin { "bin".into() } else if !one { "many".into() } else if drive { "drive".into() } else if dirs { "folder".into() } else { ext };
        // Every other command acts on the selection, which is this same folder.
        (Menu { tools, rows: v, host: None, kind }, file, at)
    }

    /// The OneDrive button's menu: how syncing goes, what needs a decision, and
    /// what can be done with the selection. Explorer's has the same parts.
    fn drive_rows(&self, has: bool) -> Vec<Row> {
        use crate::drive::Ask;
        let item = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c)).glyph(glyph(c));
        let mine = vec![item("Always &keep on this device", Cmd::KeepLocal).on(has), item("&Free up space", Cmd::FreeSpace).on(has)];
        let Some(d) = self.drive_here() else { return mine };
        let mut v: Vec<Row> = d.lines().iter().enumerate().map(|(i, l)| {
            let l = Row::new(&l.replace('&', "&&"), Kind::Note);
            if i == 0 { l.glyph(d.glyph().0) } else { l }
        }).collect();
        if !d.running {
            v.push(item("&Start SwiftDrive", Cmd::Drive(Ask::Start)));
            v.push(Row::sep());
            v.extend(mine);
            return v;
        }
        let name = |p: &str| p.rsplit('\\').next().unwrap_or(p).replace('&', "&&");
        if d.held > 0 {
            v.push(Row::sep());
            v.push(item("&Delete them from OneDrive too", Cmd::Drive(Ask::Confirm)));
            v.push(item("&Bring the deleted items back", Cmd::Drive(Ask::Restore)));
        }
        if !d.problems.is_empty() || !d.recent.is_empty() {
            v.push(Row::sep());
        }
        if !d.problems.is_empty() {
            let mut w: Vec<Row> = d.problems.iter().take(50).map(|(p, why)| Row::new(&format!("{}: {}", name(p), why.replace('&', "&&")), Kind::Path(shell::join(&d.root, p)))).collect();
            if d.problems.len() > 50 {
                w.push(Row::new(&format!("and {} more", d.problems.len() - 50), Kind::Note));
            }
            v.push(Row::new("&Can't be synced", Kind::Sub(w)).glyph("\u{E783}"));
        }
        if !d.recent.is_empty() {
            v.push(Row::new("&Recent changes", Kind::Sub(d.recent.iter().map(|(what, p)| Row::new(&format!("{}\t{what}", name(p)), Kind::Path(p.clone()))).collect())).glyph("\u{E81C}"));
        }
        v.push(Row::sep());
        v.extend(mine);
        let one = self.tabs[self.cur].sel_count < 2;
        v.push(item("Copy OneDrive &link", Cmd::CloudLink).on(one && has && !d.readonly));
        v.push(item(if has { "&View online" } else { "&View this folder online" }, Cmd::CloudWeb).on(one));
        v.push(Row::sep());
        v.push(item("S&ync now", Cmd::Drive(Ask::Sync)));
        v.push(if d.state == "paused" { item("Res&ume syncing", Cmd::Drive(Ask::Resume)) } else {
            Row::new("&Pause syncing", Kind::Sub([(2, "&2 hours"), (8, "&8 hours"), (24, "2&4 hours")].map(|(h, l)| Row::new(l, Kind::Cmd(Cmd::Drive(Ask::Pause(h))))).into())).glyph("\u{E769}")
        });
        v.push(item("OneDrive r&ecycle bin", Cmd::CloudBin));
        v.push(item("&Open SwiftDrive", Cmd::Drive(Ask::Show)));
        v
    }

    /// Go to an item's folder and pick the item there.
    fn show_item(&mut self, p: &str) {
        if let Some((d, n)) = shell::split(p) {
            self.go(&d);
            self.tab().pending = Some((vec![n], false));
        }
    }

    /// For a folder in the navigation pane that cannot be found.
    fn gone_menu(&self, p: &str) -> Menu {
        let item = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c)).glyph(glyph(c));
        let mut rows = vec![item("Copy &as path", Cmd::CopyPath)];
        if self.pinned(p) {
            rows.insert(0, item("Unpin from &Quick access", Cmd::Unpin));
        }
        Menu { rows, ..Default::default() }
    }

    fn folder_menu(&self, p: &str, pin: bool) -> Menu {
        let on_disk = !p.starts_with("::");
        let item = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c)).glyph(glyph(c));
        let mut v = vec![item("&Open", Cmd::OpenSel).glyph("\u{E838}"), item("Open in new &tab", Cmd::OpenTab), item("Open in new &window", Cmd::OpenWindow)];
        if p == RECYCLE {
            v.extend([Row::sep(), item("&Empty Recycle Bin", Cmd::EmptyBin)]);
        }
        if on_disk {
            v.extend([
                Row::sep(), if self.pinned(p) { item("Unpin from &Quick access", Cmd::Unpin) } else { item("Pin to &Quick access", Cmd::PinHome) }, item("&Paste into folder", Cmd::PasteInto).on(self.can_paste),
                item("Copy &as path", Cmd::CopyPath), item("Open in Terminal", Cmd::Terminal), Row::sep(), item("P&roperties", Cmd::Properties),
            ]);
        }
        let (whole, host) = (p.len() == 3, p.starts_with(r"\\") && !p[2..].trim_end_matches('\\').split_once('\\').is_some_and(|x| x.1.contains('\\')));
        let tools: Vec<Tool> = if !on_disk { vec![] } else {
            vec![("\u{E8C6}", "Cut", Cmd::Cut, !whole && !host && !pin), ("\u{E8C8}", "Copy", Cmd::Copy, true), ("\u{E8AC}", "Rename", Cmd::Rename, !host && !pin), ("\u{E74D}", "Delete", Cmd::Delete, !whole && !host && !pin)]
        };
        Menu { tools, rows: v, kind: if p.len() == 3 { "drive".into() } else if on_disk { "node".into() } else { "place".into() }, ..Default::default() }
    }

    fn back_menu(&self) -> Menu {
        let t = &self.tabs[self.cur];
        let (fs, real) = (t.loc.fs && !t.searching, t.loc.fs);
        let item = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c)).glyph(glyph(c));
        let mut v = vec![
            Row::new("&View", Kind::Sub(rows(self.view_items()))).glyph("\u{E8A9}"), Row::new("S&ort by", Kind::Sub(rows(self.sort_items()))).glyph("\u{E8CB}"),
            item("R&efresh\tF5", Cmd::Refresh), Row::sep(),
        ];
        if real {
            v.extend([item("&Paste\tCtrl+V", Cmd::Paste).on(fs && self.can_paste), item("Paste &shortcut", Cmd::PasteLink).on(fs && self.can_paste)]);
        }
        if t.zip_here().is_some() {
            v.extend([item("&Paste\tCtrl+V", Cmd::Paste).on(self.can_paste), item("New &folder\tCtrl+Shift+N", Cmd::NewFolder), item("E&xtract all", Cmd::Extract)]);
        }
        v.push(item("&Undo\tCtrl+Z", Cmd::Undo).on(!self.undo.is_empty()));
        if real {
            v.extend([
                Row::sep(), Row::new("Ne&w", Kind::Sub(vec![item("&Folder\tCtrl+Shift+N", Cmd::NewFolder), Row::sep(), Row::new("Loading…", Kind::Note)])).glyph("\u{E710}").on(fs).slot(Slot::New),
                item("Open in &Terminal", Cmd::Terminal),
            ]);
        }
        if t.loc.path == RECYCLE {
            v.extend([Row::sep(), item("&Empty Recycle Bin", Cmd::EmptyBin)]);
        }
        if t.loc.path == THIS_PC || t.loc.path == NETWORK {
            v.extend([Row::sep(), item("&Map network drive…", Cmd::MapDrive), item("&Disconnect network drive…", Cmd::UnmapDrive), item("&Add a network location…", Cmd::AddPlace)]);
        }
        if t.loc.path == BACKGROUNDS {
            let now = crate::backdrop::fit();
            let playing = !crate::backdrop::playing().is_empty();
            v.extend([
                Row::sep(), Row::new("Picture fi&t", Kind::Sub(crate::backdrop::FITS.iter().enumerate().map(|(i, f)| Row::new(f.0, Kind::Cmd(Cmd::Fit6(i as u8))).check(now == Some(i))).collect())).glyph("\u{E9A6}"),
                item("&Pause or resume", Cmd::BackPause).on(playing), item("Stop &moving background", Cmd::BackStop), Row::sep(),
                item("Open &Wallpaper Engine", Cmd::WallpaperEngine), item("&Background settings", Cmd::BackSettings), item("&Lock screen settings", Cmd::LockSettings),
            ]);
        }
        if t.loc.path == NETWORK {
            v.extend([item("Network and Sharing &Centre", Cmd::NetCentre), item("Ad&vanced sharing settings", Cmd::NetSettings)]);
        }
        if real {
            v.extend([Row::sep(), item("P&roperties\tAlt+Enter", Cmd::Properties)]);
        }
        Menu { rows: v, kind: if real { "back".into() } else { "backv".into() }, ..Default::default() }
    }

    fn verb(&mut self, v: &'static str) {
        let p = self.sel_pidls();
        self.acts.push(Act::Verb(p, v));
    }

    // ---------------------------------------------------------- text boxes

    fn make_edits(&mut self) {
        unsafe {
            let inst = GetModuleHandleW(None).unwrap_or_default();
            for id in [E_ADDR, E_FIND, E_NAME] {
                let style = WS_CHILD | WINDOW_STYLE((ES_AUTOHSCROLL) as u32) | if id == E_FIND { WS_VISIBLE } else { WINDOW_STYLE(0) };
                let h = CreateWindowExW(WINDOW_EX_STYLE(0), w!("EDIT"), w!(""), style, 0, 0, 10, 10, Some(self.hwnd), Some(HMENU(id as _)), Some(inst.into()), None).unwrap_or_default();
                let _ = SetWindowSubclass(h, Some(edit_proc), id, self.hwnd.0 as usize);
                self.edits[id] = h;
            }
            let _ = SHAutoComplete(self.edits[E_ADDR], SHACF_FILESYS_DIRS);
            SendMessageW(self.edits[E_FIND], EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(w!("Search").0 as isize)));
        }
        self.style_edits();
    }

    fn style_edits(&mut self) {
        unsafe {
            let _ = DeleteObject(self.font.into());
            let _ = DeleteObject(self.brush.into());
            let c = self.theme.field;
            self.brush = CreateSolidBrush(COLORREF((c & 0xff) << 16 | c & 0xff00 | (c >> 16) & 0xff));
            self.font = CreateFontW(-(12.5 * self.scale).round() as i32, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI Variable Text"));
            for id in [E_ADDR, E_FIND, E_NAME] {
                SendMessageW(self.edits[id], WM_SETFONT, Some(WPARAM(self.font.0 as usize)), Some(LPARAM(1)));
                let _ = SetWindowTheme(self.edits[id], if self.theme.dark { w!("DarkMode_Explorer") } else { w!("Explorer") }, PCWSTR::null());
            }
        }
    }

    fn put_edit(&mut self, id: usize, q: R) {
        let k = |v: f32| (v * self.scale).round() as i32;
        let (x, y, w, h) = (k(q.x), k(q.y), k(q.w).max(1), k(q.h).max(1));
        unsafe {
            let mut c = RECT::default();
            let _ = GetWindowRect(self.edits[id], &mut c);
            let mut p = POINT { x: c.left, y: c.top };
            let _ = ScreenToClient(self.hwnd, &mut p);
            if (p.x, p.y, c.right - c.left, c.bottom - c.top) != (x, y, w, h) {
                let _ = SetWindowPos(self.edits[id], None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            if let Some((_, end)) = self.edit_sel.take_if(|s| s.0 == id) {
                SendMessageW(self.edits[id], EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(0)));
                SendMessageW(self.edits[id], EM_SCROLLCARET, None, None);
                SendMessageW(self.edits[id], EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(end)));
            }
        }
    }
    pub fn place_edits(&mut self, addr: R, find: R) {
        if self.addr_open {
            self.put_edit(E_ADDR, addr);
        }
        self.put_edit(E_FIND, find);
    }
    pub fn place_rename(&mut self, q: R, _centre: bool) {
        self.put_edit(E_NAME, q);
        self.gfx.as_ref().unwrap().frame(q.inset(-2.0, -2.0), 3.0, self.theme.accent, 1.0);
    }

    fn set_text(&self, id: usize, s: &str) {
        unsafe {
            let _ = SetWindowTextW(self.edits[id], PCWSTR(wide(s).as_ptr()));
        }
    }
    fn get_text(&self, id: usize) -> String {
        let mut b = vec![0u16; 4096];
        let n = unsafe { GetWindowTextW(self.edits[id], &mut b) };
        String::from_utf16_lossy(&b[..n.max(0) as usize])
    }

    fn open_address(&mut self) {
        let p = self.tabs[self.cur].loc.path.clone();
        let t = if p.starts_with("::") { self.tabs[self.cur].title.clone() } else { p };
        self.set_text(E_ADDR, &t);
        self.addr_open = true;
        self.edit_sel = Some((E_ADDR, -1));
        unsafe {
            let _ = ShowWindow(self.edits[E_ADDR], SW_SHOW);
        }
        self.acts.push(Act::Focus(self.edits[E_ADDR]));
        self.redraw();
    }

    fn end_edits(&mut self) {
        self.addr_open = false;
        self.renaming = None;
        self.renaming_node = None;
        unsafe {
            let _ = ShowWindow(self.edits[E_ADDR], SW_HIDE);
            let _ = ShowWindow(self.edits[E_NAME], SW_HIDE);
        }
        self.redraw();
    }

    /// Change the name of a folder where it stands in the tree.
    fn rename_node(&mut self, p: &str) {
        let name = if p.len() == 3 { model::label(p).unwrap_or_default() } else { shell::split(p).map_or(String::new(), |x| x.1) };
        self.end_edits();
        self.renaming_node = Some(p.into());
        self.set_text(E_NAME, &name);
        unsafe {
            let _ = ShowWindow(self.edits[E_NAME], SW_SHOW);
        }
        self.edit_sel = Some((E_NAME, -1));
        self.acts.push(Act::Focus(self.edits[E_NAME]));
        self.redraw();
    }
    fn commit_node(&mut self, p: String) {
        let new = self.get_text(E_NAME).trim_matches(' ').trim_end_matches(['.', ' ']).to_string();
        self.end_edits();
        self.acts.push(Act::Focus(self.hwnd));
        let (dir, old) = shell::split(&p).unwrap_or_default();
        if p.len() == 3 {
            let shown = model::label(&p).unwrap_or_default();
            return self.name_drive(p, &new, &shown);
        }
        if new == old || new.is_empty() {
            return;
        }
        if let Some(bad) = new.chars().find(|c| "\\/:*?\"<>|".contains(*c)) {
            return self.acts.push(Act::Message(format!("A file name can't contain {bad}\n\nThese characters aren't allowed: \\ / : * ? \" < > |")));
        }
        if let Ok(d) = Pidl::parse(&p) {
            self.moved = Some((p, shell::join(&dir, &new)));
            self.begin(Op::Rename(vec![(d, new)]), OpKind::Do, false, dir);
        }
    }

    /// Name a drive. Windows lets only administrators do that to fixed ones.
    fn name_drive(&mut self, root: String, new: &str, old: &str) {
        if new == old {
            return;
        }
        if let Some(bad) = new.chars().find(|c| "\\/:*?\"<>|".contains(*c)) {
            return self.acts.push(Act::Message(format!("A drive name can't contain {bad}\n\nThese characters aren't allowed: \\ / : * ? \" < > |")));
        }
        let (tx, look, new) = (self.tx.clone(), self.look(), new.to_string());
        std::thread::spawn(move || {
            let done = |tx: &work::Tx, root: &str, error: Option<windows_core::Error>| {
                model::relabelled(root);
                tx.send(Msg::Drives);
                // Refusing the administrator prompt is no error.
                tx.send(Msg::OpDone { done: OpDone { undo: vec![], created: vec![], error: error.filter(|e| e.code() != E_ABORT) }, kind: OpKind::Do, rename: false, dir: THIS_PC.into() });
            };
            match crate::info::set_label(&root, &new) {
                Err(e) if e.code() == E_ACCESSDENIED && !crate::files::elevated() => {
                    let d = jobs::Dialog { title: "Administrator permission needed".into(), text: format!("Renaming the drive {} needs the permission of an administrator.", &root[..2]), buttons: vec![("Continue", 1), ("Cancel", 0)], ..Default::default() };
                    jobs::ask(look, d, move |b| if b == 1 {
                        done(&tx, &root, crate::info::set_label_as_admin(&root, &new).err());
                    });
                }
                r => done(&tx, &root, r.err()),
            }
        });
    }

    fn start_rename(&mut self) {
        let t = &self.tabs[self.cur];
        // Deleted files are found again by the names they have in the bin.
        if [RECYCLE, BACKGROUNDS].contains(&t.loc.path.as_str()) {
            return;
        }
        let Some(i) = t.at(t.focus).filter(|&i| t.sel[i]).or_else(|| t.selected().first().copied()) else { return };
        let pos = t.order.iter().position(|&k| k as usize == i).unwrap();
        let mut name = self.display_name(i);
        // Of a drive only the label can change, not its letter.
        if let Some(root) = Some(t.path(i)).filter(|p| p.len() == 3 && p.ends_with(":\\")) {
            name = model::label(&root).unwrap_or_default();
        }
        let dir = t.is_folder(i);
        self.tab().focus = pos;
        self.reveal();
        self.tab().pan = 0.0; // names are at the left
        self.renaming = Some(i);
        self.edit_sel = None;
        self.set_text(E_NAME, &name);
        // Select the name without its extension.
        let end = if dir || !self.set.ext { -1 } else { name.rfind('.').filter(|&p| p > 0).map_or(-1, |p| name[..p].encode_utf16().count() as isize) };
        unsafe {
            let _ = ShowWindow(self.edits[E_NAME], SW_SHOW);
        }
        self.edit_sel = Some((E_NAME, end));
        self.acts.push(Act::Focus(self.edits[E_NAME]));
        self.redraw();
    }

    fn commit_rename(&mut self, then: i32) {
        if let Some(p) = self.renaming_node.take() {
            return self.commit_node(p);
        }
        let Some(i) = self.renaming else { return };
        let typed = self.get_text(E_NAME);
        self.end_edits();
        self.acts.push(Act::Focus(self.hwnd));
        let t = &self.tabs[self.cur];
        let Some(pos) = t.order.iter().position(|&k| k as usize == i) else { return };
        let drive = Some(t.path(i)).filter(|p| p.len() == 3 && p.ends_with(":\\"));
        let shown = drive.as_ref().map_or_else(|| self.display_name(i), |d| model::label(d).unwrap_or_default());
        if let Some(d) = drive {
            return self.name_drive(d, typed.trim(), &shown);
        }
        // A name can begin with a space; only what was typed is tidied up.
        let new = if typed == shown { typed } else { typed.trim_matches(' ').trim_end_matches(['.', ' ']).to_string() };
        if !new.is_empty() && new != shown {
            if let Some(bad) = new.chars().find(|c| "\\/:*?\"<>|".contains(*c)) {
                self.acts.push(Act::Message(format!("A file name can't contain {bad}\n\nThese characters aren't allowed: \\ / : * ? \" < > |")));
                return;
            }
            // The hidden extension, if any. Home shows names as Windows does, so look at the file.
            let real = |j: usize| t.virt.get(j).filter(|v| v.is_fs && !v.folder).and_then(|v| shell::split(&v.parse)).map_or_else(|| t.list.leaf(j), |x| x.1);
            let ext = |j: usize| if t.virt.is_empty() || t.is_folder(j) { String::from_utf16_lossy(t.list.ext16(j)) } else { let n = real(j); n.rfind('.').filter(|&p| p > 0).map_or(String::new(), |p| n[p..].to_string()) };
            let suffix = real(i).strip_prefix(&shown).unwrap_or_default().to_string();
            let sel = t.selected();
            if let Some((zip, members)) = self.sel_members() {
                let many = members.len() > 1;
                let stem = new.rfind('.').filter(|&p| self.set.ext && p > 0 && !t.is_folder(i)).map_or(new.as_str(), |p| &new[..p]);
                let to: Vec<String> = sel.iter().enumerate().map(|(k, &j)| if many { format!("{stem} ({}){}", k + 1, ext(j)) } else { format!("{new}{suffix}") }).collect();
                let taken = (0..t.list.len()).filter(|j| !sel.contains(j)).any(|j| to.iter().any(|n| n.to_lowercase() == t.list.name(j).to_lowercase()));
                if taken {
                    self.acts.push(Act::Message(format!("\u{201C}{}\u{201D} is already used here\n\nChoose another name.", to[0])));
                    return;
                }
                let made = to.iter().map(|n| shell::join(&t.loc.path, n)).collect();
                let edit = archive::Edit { rename: members.into_iter().zip(to).collect(), ..Default::default() };
                return self.operate(Op::Zip { zip, edit, ask: vec![], made }, false);
            }
            let items: Vec<(Pidl, String)> = if sel.len() > 1 && t.sel[i] {
                // Several items: "name (1)", "name (2)", each keeping its extension.
                let stem = new.rfind('.').filter(|&p| self.set.ext && p > 0 && !t.is_folder(i)).map_or(new.as_str(), |p| &new[..p]).to_string();
                // One by one: a file that has gone must not shift the names of the others.
                let at = |j: usize| Pidl::parse(&t.path(j)).ok().or_else(|| t.virt.get(j).map(|v| v.pidl.clone()));
                sel.iter().filter_map(|&j| Some((j, at(j)?))).enumerate().map(|(k, (j, p))| (p, format!("{stem} ({}){}", k + 1, ext(j)))).collect()
            } else {
                Pidl::parse(&t.path(i)).ok().or_else(|| t.virt.get(i).map(|v| v.pidl.clone())).map(|p| (p, format!("{new}{suffix}"))).into_iter().collect()
            };
            let one = items.len() == 1;
            self.operate(Op::Rename(items), false);
            if one && then == 0 {
                self.tab().pending = Some((vec![format!("{new}{suffix}")], false));
            }
        } else if !t.searching {
            let c = self.cur;
            self.load(c); // pick up anything that changed while editing
        }
        if then != 0 {
            let n = self.tabs[self.cur].order.len() as i32;
            let p = (pos as i32 + then).rem_euclid(n) as usize;
            self.tab().select(p, false, false);
            self.start_rename();
        }
    }

    fn go_typed(&mut self) {
        let s = self.get_text(E_ADDR).trim().to_string();
        self.end_edits();
        self.acts.push(Act::Focus(self.hwnd));
        if s.is_empty() {
            return;
        }
        let e = expand_env(&s);
        let here = self.tabs[self.cur].loc.clone();
        let l = e.to_lowercase();
        let named = [("this pc", THIS_PC), ("home", HOME), ("recycle bin", RECYCLE), ("network", NETWORK), ("gallery", GALLERY), ("backgrounds", BACKGROUNDS), ("libraries", LIBRARIES), ("linux", LINUX)].into_iter().find(|x| x.0 == l);
        // The user's own folders by name, wherever they are.
        let mine = [("desktop", "Desktop"), ("documents", "Personal"), ("downloads", "Downloads"), ("music", "My Music"), ("pictures", "My Pictures"), ("videos", "My Video"), ("onedrive", "OneDrive"), ("favorites", "Favorites"), ("fonts", "Fonts")].into_iter().find(|x| x.0 == l);
        let mine = mine.filter(|_| !(here.fs && there(&shell::join(&here.path, &e), |_| true))).map(|x| resolve(&format!("shell:{}", x.1))).filter(|p| !p.starts_with("shell:"));
        shell::set_typed(Some(&s));
        if l == "control panel" {
            shell::run("control.exe", "", "", "open");
        } else if let Some(p) = mine {
            self.go(&p);
        } else if let Some((_, p)) = named {
            self.go(p);
        } else if e.starts_with("\\\\") || e.starts_with("::") || e.starts_with("shell:") || e.as_bytes().get(1) == Some(&b':') {
            self.go(&e);
        } else if here.fs && there(&shell::join(&here.path, &e), |_| true) {
            self.go(&shell::join(&here.path, &e));
        } else {
            // "cmd", "notepad x.txt" or a web address, run from this folder as Explorer does.
            let (f, a) = e.split_once(' ').unwrap_or((&e, ""));
            if !shell::started(f, a, if here.fs { &here.path } else { "" }, "open") {
                self.acts.push(Act::Message(format!("Windows can't find \u{2018}{e}\u{2019}\n\nCheck the spelling and try again.")));
            }
        }
    }

    fn edit_event(&mut self, id: usize, key: usize) {
        let k = VIRTUAL_KEY(key as u16);
        match (id, k) {
            (E_ADDR, VK_RETURN) => self.go_typed(),
            (E_ADDR | E_FIND, VK_TAB | VK_F6) => self.next_pane(if id == E_ADDR { 2 } else { 3 }, down(VK_SHIFT)),
            (E_ADDR, _) => {
                self.end_edits();
                if k == VK_ESCAPE {
                    self.acts.push(Act::Focus(self.hwnd));
                }
            }
            (E_NAME, VK_ESCAPE) => {
                self.end_edits();
                self.acts.push(Act::Focus(self.hwnd));
                if !self.tabs[self.cur].searching {
                    self.load(self.cur);
                }
            }
            // The box lost the focus, but for the next item it has it again.
            (E_NAME, VIRTUAL_KEY(0)) if unsafe { GetFocus() } == self.edits[E_NAME] => {}
            (E_NAME, VK_TAB) => self.commit_rename(if down(VK_SHIFT) { -1 } else { 1 }),
            (E_NAME, _) => self.commit_rename(0),
            (E_FIND, VK_ESCAPE) => {
                self.cmd(Cmd::EndSearch);
                self.acts.push(Act::Focus(self.hwnd));
            }
            (E_FIND, VK_RETURN) => {
                self.search_now();
                let q = self.tabs[self.cur].query.clone();
                if !q.is_empty() {
                    crate::find::remember(Some(&q));
                }
                self.acts.push(Act::Focus(self.hwnd));
            }
            // With nothing typed yet, what was looked for before.
            (E_FIND, VK_DOWN) if self.get_text(E_FIND).is_empty() => {
                self.recent = crate::find::recent();
                let v = self.recent_rows();
                if !v.is_empty() {
                    let q = self.hits.iter().rev().find(|h| h.1 == Hit::Cmd(Cmd::MenuSearch)).map_or(r(self.addr_rect.right() + 8.0, self.addr_rect.y, 0.0, self.addr_rect.h), |h| h.0);
                    let p = self.to_screen(q.x, q.bottom() + 2.0);
                    self.acts.push(Act::Rows(v, p));
                }
            }
            (E_FIND, VK_DOWN) => self.acts.push(Act::Focus(self.hwnd)),
            _ => {}
        }
    }

    fn set_query(&mut self, q: &str) {
        self.set_text(E_FIND, q);
        self.search_now();
    }
    /// What Explorer has under "Search options".
    fn search_rows(&self) -> Vec<Row> {
        let (t, q) = (&self.tabs[self.cur], self.get_text(E_FIND));
        let row = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c));
        let tick = |mut r: Row, on: bool| {
            r.checked = on;
            r
        };
        let group = |l: &str, k: &'static str, v: &[(&str, &'static str)]| {
            Row::new(l, Kind::Sub(v.iter().map(|&(l, v)| tick(row(l, Cmd::Narrow(k, v)), crate::query::has(&q, k, v))).collect()))
        };
        let mut v = vec![
            tick(row("&All subfolders", Cmd::Flat(false)), !t.flat), tick(row("&Current folder", Cmd::Flat(true)).on(t.loc.fs), t.flat), Row::sep(),
            group("&Date modified", "date", &[("Today", "today"), ("Yesterday", "yesterday"), ("This week", "this week"), ("Last week", "last week"), ("This month", "this month"), ("Last month", "last month"), ("This year", "this year"), ("Last year", "last year")]),
            group("&Kind", "kind", &[("Folder", "folder"), ("Document", "document"), ("Picture", "picture"), ("Video", "video"), ("Music", "music"), ("Program", "program"), ("Archive", "archive"), ("Link", "link")]),
            group("&Size", "size", &[("Empty (0 KB)", "empty"), ("Tiny (0 - 16 KB)", "tiny"), ("Small (16 KB - 1 MB)", "small"), ("Medium (1 - 128 MB)", "medium"), ("Large (128 MB - 1 GB)", "large"), ("Huge (1 - 4 GB)", "huge"), ("Gigantic (> 4 GB)", "gigantic")]),
            Row::sep(), tick(row("&File contents", Cmd::InFiles), q.contains("content:")), Row::sep(),
        ];
        let old = self.recent_rows();
        v.push(Row::new("&Recent searches", Kind::Sub(old.clone())).on(!old.is_empty()));
        v.push(row("C&lear search history", Cmd::ForgetSearches).on(!old.is_empty()));
        v
    }
    fn recent_rows(&self) -> Vec<Row> {
        self.recent.iter().enumerate().map(|(i, s)| Row::new(&s.replace('&', "&&"), Kind::Cmd(Cmd::Recent(i as u8)))).collect()
    }
    fn search_now(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_SEARCH);
        }
        let q = self.get_text(E_FIND).trim().to_string();
        let t = self.tab();
        if q == t.query {
            return;
        }
        if q.is_empty() {
            return self.arrive();
        }
        if !t.loc.fs && ![HOME, THIS_PC].contains(&t.loc.path.as_str()) {
            t.note = "Search works inside drives and folders. Open one first.".into();
            return self.redraw();
        }
        t.query = q;
        let c = self.cur;
        self.start_search(c);
    }

    // ---------------------------------------------------------- mouse

    fn target(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.iter().rev().find(|(q, _)| q.has(x, y)).map(|h| h.1.clone())
    }
    /// Folder a drop at this point would land in.
    fn drop_target(&self, x: f32, y: f32) -> Option<String> {
        let t = &self.tabs[self.cur];
        match self.target(x, y)? {
            Hit::Item(p) => {
                let i = t.at(p)?;
                let ok = t.is_folder(i) || matches!(t.list.ext(i).as_str(), ".exe" | ".zip" | ".lnk" | ".bat" | ".cmd");
                Some(if ok && !(t.sel[i] && !matches!(self.drag, Drag::None)) { t.path(i) } else { t.loc.path.clone() })
            }
            Hit::Body | Hit::Group(_) => Some(t.loc.path.clone()),
            Hit::Node(i) | Hit::NodeArrow(i) => Some(self.tree[i].path.clone()),
            Hit::Tab(i) => Some(self.tabs[i].loc.path.clone()),
            Hit::Crumb(p) => Some(p),
            _ => None,
        }
    }

    fn mouse_down(&mut self, x: f32, y: f32, double: bool) {
        self.keys = false;
        self.no_tip();
        self.rename_soon = None;
        self.tree_on = None;
        self.press = (x, y);
        let Some(h) = self.target(x, y) else { return };
        if self.renaming.is_some() || self.renaming_node.is_some() {
            self.commit_rename(0);
        }
        let (c, s) = (down(VK_CONTROL), down(VK_SHIFT));
        self.acts.push(Act::Focus(self.hwnd));
        unsafe { SetCapture(self.hwnd) };
        match h {
            Hit::Tab(i) => {
                self.switch(i);
                self.grab_tab(x, y);
            }
            Hit::Check(p) => {
                self.tab().select(p, true, false);
                self.sel_changed();
            }
            Hit::Item(p) => {
                if double && !self.set.one_click {
                    self.drag = Drag::None;
                    return self.open_items(c);
                }
                let was = self.tabs[self.cur].is_sel(p);
                // Not the click that brought the window to the front.
                self.again = was && !c && !s && !double && self.tabs[self.cur].sel_count == 1 && self.woke.elapsed().as_millis() > 400 && self.name_rect.is_some_and(|(q, r)| q == p && r.has(x, y));
                if !was || s || c {
                    self.tab().select(p, c, s);
                    self.sel_changed();
                } else {
                    self.tab().focus = p;
                }
                let path = self.tabs[self.cur].at(p).map_or(String::new(), |i| self.tabs[self.cur].path(i));
                self.drag = Drag::Item { x, y, path, single: was && !c && !s };
            }
            Hit::GroupArrow(g) => self.cmd(Cmd::Fold(g)),
            Hit::Group(g) if double => self.cmd(Cmd::Fold(g)),
            Hit::Group(g) => {
                let sec = self.tabs[self.cur].groups[g].1;
                let t = self.tab();
                if !c {
                    t.clear_sel();
                }
                (sec.start..sec.start + sec.len).for_each(|p| t.set(p, true));
                t.chosen = true;
                self.sel_changed();
            }
            Hit::Body => {
                if !c && !s {
                    self.tab().clear_sel();
                    self.sel_changed();
                }
                let base = self.tab().sel.clone();
                // Band coordinates are in content space so scrolling keeps the anchor.
                let sc = self.tab().scroll;
                let side = self.tabs[self.cur].look.view == View::List;
                self.drag = Drag::Band { x: x + if side { sc } else { self.tab().pan }, y: y + if side { 0.0 } else { sc }, base };
            }
            Hit::ScrollBar => if let Some(b) = &self.bar {
                let p = if b.sideways { x } else { y } - b.start;
                let at = self.tabs[self.cur].scroll / b.max * (b.len - b.thumb);
                let grab = if p >= at && p < at + b.thumb { p - at } else { b.thumb / 2.0 };
                self.drag = Drag::Scroll { grab };
                self.mouse_move(x, y);
            },
            Hit::PanBar => if let Some(b) = &self.pan_bar {
                let p = x - b.start;
                let at = self.tabs[self.cur].pan / b.max * (b.len - b.thumb);
                let grab = if p >= at && p < at + b.thumb { p - at } else { b.thumb / 2.0 };
                self.drag = Drag::Pan { grab };
                self.mouse_move(x, y);
            },
            Hit::TreeEdge => self.drag = Drag::Tree,
            Hit::SideEdge => self.drag = Drag::Side,
            Hit::Child(i) if double => if let Preview::Folder { items, .. } = &self.preview
                && let Some(c) = items.get(i)
            {
                let (p, dir, base) = (shell::join(&self.preview_path, &c.name), c.dir, self.preview_path.clone());
                if dir {
                    self.go(&p);
                } else {
                    self.open_file(&p, base);
                }
            },
            Hit::ColumnEdge(k) if double => self.fit(k),
            Hit::ColumnEdge(k) => {
                // From the width on screen: the name column may have been shrunk to fit.
                let w = self.widths(self.items.w).into_iter().find(|q| q.0 == k).map_or(0.0, |q| q.2);
                self.drag = Drag::Column(k, x - w);
            }
            Hit::NodeArrow(i) => self.toggle_node(i),
            other => self.drag = Drag::Press(other),
        }
        self.redraw();
    }

    fn mouse_up(&mut self, x: f32, y: f32) {
        unsafe {
            let _ = ReleaseCapture();
        }
        self.band = None;
        match std::mem::replace(&mut self.drag, Drag::None) {
            Drag::Item { path, single, .. } if single || self.set.one_click && !down(VK_CONTROL) && !down(VK_SHIFT) => {
                // The list may have been sorted anew since the button went down.
                let t = self.tab();
                let pos = (0..t.order.len()).find(|&p| t.path(t.order[p] as usize) == path);
                if let Some(pos) = pos {
                    t.select(pos, false, false);
                    self.sel_changed();
                }
                if self.set.one_click && pos.is_some() {
                    self.open_items(false);
                } else if std::mem::take(&mut self.again) && pos.is_some() {
                    self.rename_soon = Some(path);
                    unsafe { SetTimer(Some(self.hwnd), T_RENAME, GetDoubleClickTime() + 30, None) };
                }
            }
            Drag::MoveColumn(k, _) => {
                let w = self.widths(self.items.w);
                let at = w.iter().filter(|q| q.0 != k && self.content.x + q.1 + q.2 / 2.0 < x).count().max(1);
                self.set_columns(|c| {
                    c.retain(|x| *x != k);
                    c.insert(at.min(c.len()), k);
                });
            }
            Drag::Press(h) if self.target(x, y) == Some(h.clone()) => match h {
                Hit::TabClose(i) => self.close_tab(i),
                Hit::Cmd(c) => self.cmd(c),
                Hit::Crumb(p) => self.go(&p),
                Hit::CrumbMenu(p) => {
                    let pt = self.to_screen(x, self.addr_rect.bottom() + 2.0);
                    self.acts.push(Act::PathMenu(p, pt));
                }
                Hit::Address => self.open_address(),
                Hit::Node(i) => {
                    let p = self.tree[i].path.clone();
                    if down(VK_CONTROL) { self.open_tab(&p, false) } else { self.go(&p) }
                }
                Hit::ColumnFilter(k) => self.filter_rows(k),
                Hit::Column(k) => if let Some(s) = k.sort() {
                    self.cmd(if down(VK_SHIFT) { Cmd::SortThen(s) } else { Cmd::Sort(s) });
                },
                _ => {}
            },
            Drag::Tab(h) => self.drop_tab(h, x, y),
            Drag::Side => self.sel_changed(), // the picture may now need more pixels
            _ => {}
        }
        self.redraw();
    }

    fn mouse_move(&mut self, x: f32, y: f32) {
        match &self.drag {
            Drag::Item { x: a, y: b, .. } => {
                if (x - a).abs().max((y - b).abs()) > 5.0 {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let p = self.sel_pidls();
                    let t = &self.tabs[self.cur];
                    let pins = t.loc.path == HOME && t.selected().iter().any(|&i| t.is_folder(i));
                    if !p.is_empty() {
                        self.acts.push(Act::Drag(p, pins));
                    } else {
                        self.drag = Drag::None;
                    }
                }
            }
            Drag::Band { .. } => self.band_to(x, y),
            Drag::Press(Hit::Node(i)) => {
                if (x - self.press.0).abs().max((y - self.press.1).abs()) > 5.0
                    && let Some((p, pin)) = self.tree.get(*i).filter(|n| !n.path.starts_with("::")).and_then(|n| Some((Pidl::parse(&n.path).ok()?, n.pin)))
                {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    self.acts.push(Act::Drag(vec![p], pin));
                }
            }
            Drag::Press(Hit::Column(k)) if *k != Col::Name => {
                let k = *k;
                if self.hits.iter().find(|h| h.1 == Hit::Column(k)).is_none_or(|h| !h.0.inset(-12.0, -40.0).has(x, y)) {
                    self.drag = Drag::MoveColumn(k, x);
                }
            }
            Drag::MoveColumn(k, _) => {
                self.drag = Drag::MoveColumn(*k, x);
                self.redraw();
            }
            Drag::Tab(_) => self.drag_tab(x, y),
            Drag::Scroll { grab } => if let Some(b) = &self.bar {
                let p = if b.sideways { x } else { y } - b.start - grab;
                let v = (p / (b.len - b.thumb).max(1.0)).clamp(0.0, 1.0) * b.max;
                self.tab().scroll = v;
                self.redraw();
            },
            Drag::Pan { grab } => if let Some(b) = &self.pan_bar {
                let v = ((x - b.start - grab) / (b.len - b.thumb).max(1.0)).clamp(0.0, 1.0) * b.max;
                self.tab().pan = v;
                self.redraw();
            },
            Drag::Tree => {
                self.set.nav_w = x.clamp(120.0, 600.0);
                self.redraw();
            }
            Drag::Side => {
                self.set.side_w = (self.client.0 as f32 / self.scale - x).clamp(180.0, 900.0);
                self.sel_changed();
                self.redraw();
            }
            Drag::Column(c, off) => {
                let (c, w) = (*c, x - off);
                self.size_column(c, w);
                self.redraw();
            }
            _ => {
                let h = self.target(x, y);
                self.at = (x, y);
                if h != self.hover {
                    self.tip = None;
                    unsafe {
                        SetTimer(Some(self.hwnd), T_TIP, 700, None);
                    }
                }
                if self.drop_tab.take().is_some() || h != self.hover {
                    self.hover = h;
                    self.redraw();
                }
            }
        }
    }

    fn no_tip(&mut self) {
        self.tip = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_TIP);
        }
    }
    /// The words for what the pointer rests on.
    fn tip_for(&self) -> Option<(String, f32, f32)> {
        if self.drag != Drag::None || self.renaming.is_some() || self.renaming_node.is_some() {
            return None;
        }
        let (x, y) = self.at;
        let h = self.target(x, y).filter(|h| self.hover.as_ref() == Some(h))?;
        let s = match h {
            Hit::Item(_) if !self.set.tips => return None,
            Hit::Item(p) => {
                let i = self.tabs[self.cur].at(p)?;
                self.about(i)
            }
            Hit::Tab(i) => self.tabs.get(i).map(|t| if t.loc.path.starts_with("::") { t.title.clone() } else { t.loc.path.clone() })?,
            Hit::Node(i) => self.tree.get(i).filter(|n| !n.path.starts_with("::")).map(|n| n.path.clone())?,
            Hit::Cmd(c) => cmd_name(c)?.into(),
            _ => return None,
        };
        (!s.is_empty()).then_some((s, x, y))
    }
    /// Ask Windows what it says of the thing under the pointer: the length of a
    /// song, what is in a folder. Ours stands there until it answers.
    fn more_tip(&self) {
        let t = &self.tabs[self.cur];
        let p = match (&self.tip, &self.hover) {
            // Never what would have to be downloaded, and nothing that is not there.
            (Some(_), Some(Hit::Item(p))) if t.zip.is_none() && t.loc.path != RECYCLE => t.at(*p).filter(|&i| t.list.entries[i].attrs & crate::cloud::ATTR_RECALL_ON_DATA == 0 && t.virt.get(i).is_none_or(|v| v.is_fs)).map(|i| t.path(i)),
            _ => None,
        };
        if let Some(p) = p.filter(|p| !p.starts_with(r"\\")) {
            work::tip(self.tx.clone(), p);
        }
    }
    /// Name and details of an item, a line each, as Explorer's own tips.
    pub fn about(&self, i: usize) -> String {
        let t = &self.tabs[self.cur];
        let mut v = vec![self.display_name(i)];
        for c in [Col::Type, Col::Size, Col::Modified] {
            let s = if c == Col::Size && !t.is_folder(i) { engine::format_bytes(t.list.entries[i].size) } else { self.cell_text(i, c) };
            if !s.is_empty() && (c != Col::Size || t.list.entries[i].size > 0) {
                v.push(format!("{}: {s}", c.title()));
            }
        }
        if let Some((free, total)) = t.virt.get(i).and_then(|v| v.space) {
            v.push(format!("{} free of {}", engine::format_bytes(free), engine::format_bytes(total)));
        }
        let (state, text) = self.cloud_of(i);
        if state != CloudState::None {
            v.push(text);
        }
        v.join("\n")
    }

    fn band_to(&mut self, x: f32, y: f32) {
        let l = self.layout();
        let a = self.items;
        let name_w = self.widths(a.w).first().map_or(0.0, |q| q.2);
        let Drag::Band { x: bx, y: by, base } = &self.drag else { return };
        let (bx, by, base) = (*bx, *by, base.clone());
        let t = &mut self.tabs[self.cur];
        // Pull the list along when dragging past an edge.
        if l.sideways {
            t.scroll = (t.scroll + (x - a.right()).max(0.0) * 0.3 - (a.x - x).max(0.0) * 0.3).clamp(0.0, (l.total - a.w).max(0.0));
        } else {
            t.scroll = (t.scroll + (y - a.bottom()).max(0.0) * 0.3 - (a.y - y).max(0.0) * 0.3).clamp(0.0, (l.total - a.h).max(0.0));
        }
        let (sx, sy) = if l.sideways { (t.scroll, 0.0) } else { (t.pan, t.scroll) };
        let (cx, cy) = (x + sx, y + sy);
        let q = r(bx.min(cx), by.min(cy), (cx - bx).abs(), (cy - by).abs());
        let inner = r(q.x - a.x, q.y - a.y, q.w, q.h);
        t.sel = base;
        for p in l.range(inner).into_iter().flatten() {
            let mut c = l.cell(p);
            if l.view_at(p) == View::Details {
                c.w = name_w; // only the name column catches the band
            }
            if c.inset(4.0, 2.0).hits(&inner) {
                let i = t.order[p] as usize;
                t.sel[i] = !t.sel[i] || !down(VK_CONTROL);
            }
        }
        t.sel_count = t.sel.iter().filter(|s| **s).count();
        t.chosen = true;
        self.band = Some(r(q.x - sx, q.y - sy, q.w, q.h));
        self.redraw();
    }

    fn context(&mut self, x: f32, y: f32, keyboard: bool) {
        let ext = down(VK_SHIFT);
        let pt = self.to_screen(x, y);
        let h = if keyboard { if self.tabs[self.cur].sel_count > 0 { Some(Hit::Item(self.tabs[self.cur].focus)) } else { Some(Hit::Body) } } else { self.target(x, y) };
        let dir = self.tabs[self.cur].loc.path.clone();
        match h {
            Some(Hit::Item(p)) => {
                if !self.tabs[self.cur].is_sel(p) {
                    self.tab().select(p, false, false);
                    self.sel_changed();
                }
                self.tab().chosen = true; // the menu is about these
                if dir == BACKGROUNDS {
                    let rows = self.backdrop_menu().rows;
                    self.acts.push(Act::Rows(rows, pt));
                    return self.redraw();
                }
                let pidls = self.sel_pidls();
                if pidls.is_empty() {
                    return;
                }
                let (menu, file, at) = self.item_menu();
                self.acts.push(Act::Context { menu, target: Target::Items(pidls), file, pt, ext, dir, at });
            }
            Some(Hit::Group(g) | Hit::GroupArrow(g)) => {
                let t = &self.tabs[self.cur];
                let folded = t.groups.get(g).is_some_and(|g| t.folded.contains(&g.0));
                let row = |l: &str, c: Cmd, on: bool| Row::new(l, Kind::Cmd(c)).on(on);
                self.acts.push(Act::Rows(vec![
                    row(if folded { "&Expand group" } else { "&Collapse group" }, Cmd::Fold(g), true), Row::sep(),
                    row("E&xpand all groups", Cmd::FoldAll(false), !t.folded.is_empty()), row("Collapse &all groups", Cmd::FoldAll(true), t.folded.len() < t.groups.len()),
                ], pt));
            }
            Some(Hit::Cmd(c @ (Cmd::Back | Cmd::Forward))) => {
                let t = &self.tabs[self.cur];
                let (list, way) = if c == Cmd::Back { (&t.back, -1) } else { (&t.fwd, 1) };
                let v: Vec<Row> = list.iter().rev().take(20).enumerate().map(|(i, l)| Row::new(&l.title().replace('&', "&&"), Kind::Cmd(Cmd::Jump(way * (i as i16 + 1))))).collect();
                let p = self.below(c);
                self.acts.push(Act::Rows(v, p));
            }
            Some(Hit::Address | Hit::Crumb(_) | Hit::CrumbMenu(_)) => {
                let row = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c));
                self.acts.push(Act::Rows(vec![
                    row("&Copy address", Cmd::CopyAddress), row("Copy address as &text", Cmd::CopyPath).on(!dir.starts_with("::")), row("&Edit address\tCtrl+L", Cmd::EditAddress), Row::sep(),
                    row("&Previous addresses\tF4", Cmd::Typed), row("&Delete history", Cmd::ForgetTyped),
                ], pt));
            }
            Some(Hit::Body) => {
                if !keyboard {
                    self.tab().clear_sel();
                }
                if dir == BACKGROUNDS {
                    let rows = self.back_menu().rows;
                    self.acts.push(Act::Rows(rows, pt));
                } else if let Ok(p) = Pidl::parse(&dir) {
                    let menu = self.back_menu();
                    self.acts.push(Act::Context { menu, target: Target::Folder(p), file: None, pt, ext, dir, at: None });
                }
            }
            Some(Hit::Node(i) | Hit::NodeArrow(i)) => {
                let at = self.tree[i].path.clone();
                let (menu, target) = match Pidl::parse(&at) {
                    // One that is pinned is there to be opened or unpinned, not to be deleted by accident.
                    Ok(p) => (self.folder_menu(&at, self.tree[i].depth == 0), vec![p]),
                    // Deleted, or on a drive that is not there: it can still go off Home.
                    Err(_) => (self.gone_menu(&at), vec![]),
                };
                self.acts.push(Act::Context { menu, target: Target::Items(target), file: None, pt, ext, dir: String::new(), at: Some(at) });
            }
            Some(Hit::Header | Hit::Column(_) | Hit::ColumnEdge(_) | Hit::ColumnFilter(_)) => {
                let mut v = vec![];
                if let Some(Hit::Column(k) | Hit::ColumnEdge(k) | Hit::ColumnFilter(k)) = h {
                    v.push(Row::new("Size &column to fit", Kind::Cmd(Cmd::Fit(k))));
                }
                v.extend([Row::new("Size &all columns to fit", Kind::Cmd(Cmd::FitAll)), Row::sep()]);
                v.extend(self.column_rows());
                self.acts.push(Act::Rows(v, pt));
            }
            Some(Hit::Tab(i) | Hit::TabClose(i)) => {
                let n = self.tabs.len();
                let row = |l: &str, c: Cmd, on: bool| Row::new(l, Kind::Cmd(c)).on(on);
                self.acts.push(Act::Rows(vec![
                    row("&Close tab\tCtrl+W", Cmd::CloseOne(i), true), row("Close &other tabs", Cmd::CloseOthers(i), n > 1), row("Close tabs to the &right", Cmd::CloseRight(i), i + 1 < n), Row::sep(),
                    row("&Duplicate tab", Cmd::Duplicate(i), true), row("R&eopen closed tab\tCtrl+Shift+T", Cmd::Reopen, !self.closed.is_empty()),
                ], pt));
            }
            Some(Hit::Tree) => {
                let s = &self.set;
                let row = |l: &str, c: Cmd, on: bool| Row::new(l, Kind::Cmd(c)).check(on);
                self.acts.push(Act::Rows(vec![row("Show This &PC", Cmd::NavPc, s.nav_pc), row("Show &Network", Cmd::NavNetwork, s.nav_network), row("Show &libraries", Cmd::NavLibraries, s.nav_libraries), Row::sep(), row("&Expand to open folder", Cmd::NavFollow, s.nav_follow)], pt));
            }
            _ => {}
        }
        self.redraw();
    }

    fn wheel(&mut self, d: i32, x: f32, y: f32, sideways: bool) {
        self.rename_soon = None;
        if self.renaming.is_some() || self.renaming_node.is_some() {
            self.commit_rename(0); // the box would stay behind as the list moves
        }
        if down(VK_CONTROL) && !sideways {
            self.wheel += d;
            let step = self.wheel / 120;
            if step != 0 {
                self.wheel %= 120;
                let v = self.tabs[self.cur].look.view;
                let k = VIEWS.iter().position(|e| e.0 == v).unwrap() as i32;
                self.cmd(Cmd::View(VIEWS[(k - step).clamp(0, 7) as usize].0));
            }
            return;
        }
        // As many lines as Windows is set to, or a page.
        let mut lines = 3u32;
        let what = if sideways { SPI_GETWHEELSCROLLCHARS } else { SPI_GETWHEELSCROLLLINES };
        let _ = unsafe { SystemParametersInfoW(what, 0, Some(&mut lines as *mut _ as _), Default::default()) };
        let px = d as f32 / 120.0 * if lines > 100 { self.items.h * 0.9 } else { lines as f32 * 32.0 };
        if self.set.side != Side::None && self.side_rect.has(x, y) {
            self.side_scroll = (self.side_scroll - px).max(0.0);
        } else if matches!(self.target(x, y), Some(Hit::Tree | Hit::Node(_) | Hit::NodeArrow(_))) {
            self.tree_scroll -= px;
        } else {
            let t = self.tab();
            // A list view only goes sideways, so either wheel moves it.
            let by = if (sideways || down(VK_SHIFT)) && t.look.view != View::List { &mut t.pan } else { &mut t.scroll };
            *by = (*by - px).max(0.0);
        }
        self.hover = None;
        self.redraw();
        if let Drag::Band { .. } = self.drag {
            self.band_to(x, y);
        }
    }

    // ---------------------------------------------------------- keyboard

    /// Shortcuts recovered from Explorer's accelerator tables. True if handled.
    fn key(&mut self, k: VIRTUAL_KEY) -> bool {
        self.rename_soon = None;
        let (c, s, a) = (down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU));
        let ch = k.0 as u8 as char;
        if !c && !a && (k == VK_TAB || k == VK_F6) {
            self.next_pane(if self.tree_on.is_some() { 1 } else { 0 }, s);
            return true;
        }
        if self.tree_on.is_some() && self.set.nav_pane && let Some(done) = self.tree_key(k, c, s, a) {
            return done;
        }
        let cmd = match (c, s, a, k) {
            (false, false, true, VK_LEFT) => Cmd::Back,
            (false, false, true, VK_RIGHT) => Cmd::Forward,
            (false, false, true, VK_UP) => Cmd::Up,
            (false, false, true, VK_RETURN) => Cmd::Properties,
            (false, false, false, VK_BACK) => Cmd::Back,
            (_, _, false, VK_F5) => Cmd::Refresh,
            (false, false, false, VK_F2) => Cmd::Rename,
            (false, false, false, VK_F11) => Cmd::FullScreen,
            (false, false, false, VK_DELETE) => Cmd::Delete,
            (false, true, false, VK_DELETE) => Cmd::DeleteForever,
            (true, false, false, VK_INSERT) => Cmd::Copy,
            (false, true, false, VK_INSERT) => Cmd::Paste,
            (true, false, false, VK_F4) => Cmd::CloseTab,
            (true, false, false, VK_RETURN) => Cmd::OpenTab,
            (false, _, false, VK_RETURN) => Cmd::OpenSel,
            (true, true, false, _) if ('1'..='8').contains(&ch) => Cmd::View(VIEWS[ch as usize - '1' as usize].0),
            (true, false, false, _) if ('1'..='9').contains(&ch) => {
                let i = if ch == '9' { self.tabs.len() - 1 } else { ch as usize - '1' as usize };
                if i < self.tabs.len() {
                    self.switch(i);
                }
                return true;
            }
            (true, true, false, _) => match ch {
                'N' => Cmd::NewFolder,
                'C' => Cmd::CopyPath,
                'T' => Cmd::Reopen,
                'E' => {
                    self.expand_here();
                    return true;
                }
                '\t' => {
                    self.switch((self.cur + self.tabs.len() - 1) % self.tabs.len());
                    return true;
                }
                _ => return false,
            },
            (false, false, true, _) if ch == 'P' => Cmd::PreviewPane,
            (false, true, true, _) if ch == 'P' => Cmd::DetailsPane,
            (true, false, false, _) if ch.is_ascii_uppercase() || ch == '\t' => match ch {
                'T' => Cmd::NewTab,
                'W' => Cmd::CloseTab,
                'N' => Cmd::NewWindow,
                'R' => Cmd::Refresh,
                'A' => Cmd::SelectAll,
                'C' => Cmd::Copy,
                'X' => Cmd::Cut,
                'V' => Cmd::Paste,
                'Z' => Cmd::Undo,
                'Y' => Cmd::Redo,
                'D' => Cmd::Delete,
                'L' => {
                    self.open_address();
                    return true;
                }
                'E' | 'F' => {
                    self.acts.push(Act::Focus(self.edits[E_FIND]));
                    return true;
                }
                '\t' => {
                    self.switch((self.cur + 1) % self.tabs.len());
                    return true;
                }
                _ => return false,
            },
            _ => return self.move_key(k, c, a),
        };
        self.cmd(cmd);
        true
    }

    fn move_key(&mut self, k: VIRTUAL_KEY, c: bool, a: bool) -> bool {
        let l = self.layout();
        let t = &self.tabs[self.cur];
        let (n, f) = (t.order.len(), t.focus);
        let page = ((self.items.h / l.cell_h) as i32 - 1).max(1);
        let first = t.sel_count == 0 && !self.keys;
        let to = match k {
            VK_F4 if !a => {
                self.cmd(Cmd::Typed);
                return true;
            }
            VK_D if a => {
                self.open_address();
                return true;
            }
            VK_F3 => {
                self.acts.push(Act::Focus(self.edits[E_FIND]));
                return true;
            }
            VK_ESCAPE if self.cancel_tab() => return true,
            VK_ESCAPE => {
                self.tab().clear_sel();
                self.cut.clear();
                self.sel_changed();
                self.redraw();
                return true;
            }
            VK_APPS => return self.menu_key(),
            VK_F10 if down(VK_SHIFT) => return self.menu_key(),
            _ if a || n == 0 => return false,
            VK_LEFT | VK_RIGHT if self.pan_bar.is_some() => {
                let t = self.tab();
                t.pan = (t.pan + if k == VK_RIGHT { 48.0 } else { -48.0 }).max(0.0);
                self.redraw();
                return true;
            }
            VK_DOWN | VK_UP | VK_LEFT | VK_RIGHT if first => f.min(n - 1),
            VK_DOWN => l.step(f, 0, 1),
            VK_UP => l.step(f, 0, -1),
            VK_LEFT => l.step(f, -1, 0),
            VK_RIGHT => l.step(f, 1, 0),
            VK_HOME => 0,
            VK_END => n - 1,
            VK_NEXT => (0..page).fold(f, |p, _| l.step(p, 0, 1)),
            VK_PRIOR => (0..page).fold(f, |p, _| l.step(p, 0, -1)),
            VK_SPACE if self.typed.is_empty() => {
                let t = self.tab();
                t.select(f, c, false);
                self.sel_changed();
                self.redraw();
                return true;
            }
            _ => return false,
        };
        self.move_to(to);
        true
    }
    fn menu_key(&mut self) -> bool {
        self.reveal();
        let l = self.layout();
        let t = &self.tabs[self.cur];
        let (x, y) = if t.sel_count > 0 && !t.order.is_empty() {
            let q = l.cell(t.focus.min(t.order.len() - 1));
            if l.sideways { (self.items.x + q.x - t.scroll + 40.0, self.items.y + q.bottom()) } else { (self.items.x + q.x + 40.0, self.items.y + q.bottom() - t.scroll) }
        } else {
            (self.items.x + 20.0, self.items.y + 20.0)
        };
        self.context(x, y, true);
        true
    }

    /// From one part of the window to the next: list, tree, address, search.
    fn next_pane(&mut self, now: usize, back: bool) {
        let order: &[usize] = if self.set.nav_pane { &[0, 1, 2, 3] } else { &[0, 2, 3] };
        let i = order.iter().position(|&p| p == now).unwrap_or(0);
        let to = order[(i + if back { order.len() - 1 } else { 1 }) % order.len()];
        self.tree_on = None;
        if now == 2 {
            self.end_edits();
        }
        match to {
            1 => {
                let here = self.tabs[self.cur].loc.path.to_lowercase();
                let i = self.tree.iter().position(|n| n.path.to_lowercase() == here).unwrap_or(0);
                self.tree_to(i);
                self.acts.push(Act::Focus(self.hwnd));
            }
            2 => self.open_address(),
            3 => self.acts.push(Act::Focus(self.edits[E_FIND])),
            _ => {
                self.keys = true;
                self.acts.push(Act::Focus(self.hwnd));
            }
        }
        self.redraw();
    }
    /// Put the keyboard on a folder of the tree, and that on screen.
    fn tree_to(&mut self, i: usize) {
        let Some(n) = self.tree.get(i) else { return };
        self.tree_on = Some((i, n.path.clone()));
        self.tree_show(i);
    }
    fn tree_show(&mut self, i: usize) {
        let y = 8.0 + self.tree[..=i.min(self.tree.len() - 1)].iter().map(|n| if n.gap { 44.0 } else { 30.0 }).sum::<f32>() - 30.0;
        if y < self.tree_scroll {
            self.tree_scroll = y;
        } else if y + 30.0 > self.tree_scroll + self.tree_h {
            self.tree_scroll = y + 30.0 - self.tree_h;
        }
        self.redraw();
    }
    /// Keys while the keyboard is in the tree. None for those that mean the same everywhere.
    fn tree_key(&mut self, k: VIRTUAL_KEY, c: bool, s: bool, a: bool) -> Option<bool> {
        let (i, p) = self.tree_on.clone()?;
        let n = self.tree.get(i).filter(|n| n.path == p)?.clone();
        let mine = !p.starts_with("::") && n.depth > 0;
        let can_go = mine && p.len() > 3;
        let page = (self.tree_h / 30.0) as usize;
        let last = self.tree.len() - 1;
        match (c, s, a, k) {
            (false, _, false, VK_UP) => self.tree_to(i.saturating_sub(1)),
            (false, _, false, VK_DOWN) => self.tree_to((i + 1).min(last)),
            (false, _, false, VK_HOME) => self.tree_to(0),
            (false, _, false, VK_END) => self.tree_to(last),
            (false, _, false, VK_PRIOR) => self.tree_to(i.saturating_sub(page)),
            (false, _, false, VK_NEXT) => self.tree_to((i + page).min(last)),
            (false, _, false, VK_RIGHT) if n.can_open && !n.open => self.toggle_node(i),
            (false, _, false, VK_RIGHT) if n.open => self.tree_to((i + 1).min(last)),
            (false, _, false, VK_LEFT) if n.open => self.toggle_node(i),
            (false, _, false, VK_LEFT) => if let Some(up) = self.tree[..i].iter().rposition(|x| x.depth < n.depth) {
                self.tree_to(up);
            },
            (false, _, false, VK_RIGHT) => {}
            (false, false, false, VK_RETURN | VK_SPACE) => self.go(&p),
            (true, false, false, VK_RETURN) => self.open_tab(&p, false),
            (false, false, false, VK_ESCAPE) => {
                self.tree_on = None;
                self.redraw();
            }
            (false, false, false, VK_F2) => if mine {
                self.cmd_at(Cmd::Rename, &p);
            },
            (false, _, false, VK_DELETE) | (true, false, false, VK_D) => if can_go {
                self.cmd_at(Cmd::Delete, &p);
            },
            (true, false, false, VK_X) => if can_go {
                self.cmd_at(Cmd::Cut, &p);
            },
            (true, false, false, VK_C) => if !p.starts_with("::") {
                self.cmd_at(Cmd::Copy, &p);
            },
            (true, false, false, VK_V) => if !p.starts_with("::") {
                self.cmd_at(Cmd::PasteInto, &p);
            },
            (false, false, true, VK_RETURN) => self.cmd_at(Cmd::Properties, &p),
            (false, _, false, VK_APPS) | (false, true, false, VK_F10) => {
                let q = self.hits.iter().find(|h| h.1 == Hit::Node(i)).map(|h| h.0);
                if let Some(q) = q {
                    self.context(q.x + 40.0, q.y + q.h / 2.0, false);
                }
            }
            _ => return None,
        }
        Some(true)
    }

    /// Type to jump, like Explorer: repeat a letter to cycle.
    fn typed_char(&mut self, c: char) {
        if c < ' ' || (c == ' ' && self.typed.is_empty()) || down(VK_CONTROL) {
            return;
        }
        if self.set.type_search && self.tree_on.is_none() {
            return self.acts.push(Act::Type(c));
        }
        if let Some((i, _)) = self.tree_on {
            self.typed.push(c);
            let (n, w) = (self.tree.len(), self.typed.to_lowercase());
            let from = if self.typed.chars().count() == 1 { i + 1 } else { i };
            if let Some(k) = (0..n).map(|k| (from + k) % n).find(|&k| self.tree[k].label.to_lowercase().starts_with(&w)) {
                self.tree_to(k);
            }
            unsafe { SetTimer(Some(self.hwnd), T_TYPE, 900, None) };
            return;
        }
        let same = !self.typed.is_empty() && self.typed.chars().all(|x| x == c);
        self.typed.push(c);
        let t = &self.tabs[self.cur];
        let hit = t.find_prefix(&self.typed, if self.typed.chars().count() == 1 { t.focus + 1 } else { t.focus })
            .or_else(|| if same { t.find_prefix(&c.to_string(), t.focus + 1) } else { None });
        if let Some(p) = hit {
            self.tab().select(p, false, false);
            self.keys = true;
            self.reveal();
            self.sel_changed();
            self.redraw();
        }
        unsafe {
            SetTimer(Some(self.hwnd), T_TYPE, 900, None);
        }
    }

    fn expand_here(&mut self) {
        self.expand_to = Some(self.tabs[self.cur].loc.path.to_lowercase());
        self.expand_more("");
    }
    /// The next step on the way there. `loaded` is what has just been opened.
    fn expand_more(&mut self, loaded: &str) {
        let Some(to) = self.expand_to.clone() else { return };
        let on_way = |n: &Node| {
            let p = n.path.to_lowercase();
            if p == to {
                return 100_000;
            }
            if to.strip_prefix(p.trim_end_matches('\\')).is_some_and(|r| r.starts_with('\\')) {
                return p.len();
            }
            (n.path == THIS_PC && to.as_bytes().get(1) == Some(&b':') || n.path == NETWORK && to.starts_with("\\\\")) as usize
        };
        // Pinned folders are not opened; the place in the tree itself is meant.
        let best = self.tree.iter().enumerate().filter(|(_, n)| !n.pin).map(|(i, n)| (on_way(n), i)).filter(|x| x.0 > 0).max_by_key(|x| x.0);
        let Some((_, i)) = best else { return self.expand_to = None };
        let n = &self.tree[i];
        if n.path.to_lowercase() == to {
            self.expand_to = None;
            self.tree_show(i);
        } else if n.can_open && !n.open {
            self.toggle_node(i);
        } else if n.path == loaded || !n.can_open {
            self.expand_to = None; // hidden, or gone
            self.tree_show(i);
        }
    }

    // ---------------------------------------------------------- window

    fn load_theme(&mut self) {
        self.theme = Theme::new(self.set.dark.unwrap_or_else(shell::dark_mode), shell::accent());
        let d = windows_core::BOOL(self.theme.dark as i32);
        unsafe {
            let _ = DwmSetWindowAttribute(self.hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &d as *const _ as _, 4);
        }
        dark_menus(self.theme.dark);
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<u32> {
        let w = self.client.0 as f32 / self.scale;
        if y < 5.0 && !self.maximized {
            return Some(if x < 8.0 { HTTOPLEFT } else if x > w - 8.0 { HTTOPRIGHT } else { HTTOP });
        }
        match self.target(x, y) {
            Some(Hit::Min) => Some(HTMINBUTTON),
            Some(Hit::Max) => Some(HTMAXBUTTON),
            Some(Hit::Close) => Some(HTCLOSE),
            None if y < crate::ui::TITLE_H => Some(HTCAPTION),
            _ => None,
        }
    }
}

/// Archives that can be unpacked.
pub fn is_packed(e: &str) -> bool {
    matches!(e, ".zip" | ".7z" | ".rar" | ".tar" | ".gz" | ".tgz" | ".bz2" | ".xz" | ".zst" | ".cab" | ".iso")
}

/// Turn "shell:Downloads" and the like into a real path.
pub(crate) fn resolve(p: &str) -> String {
    // Windows has two names for Home.
    if p.to_uppercase().contains("{F874310E-B6B7-47DC-BC84-B9E6B38F5903}") {
        return HOME.into();
    }
    if !p.to_lowercase().starts_with("shell:") {
        return p.into();
    }
    Pidl::parse(p).ok().and_then(|p| p.name(SIGDN_DESKTOPABSOLUTEPARSING)).unwrap_or_else(|| p.into())
}

fn expand_env(s: &str) -> String {
    let mut b = vec![0u16; 4096];
    let n = unsafe { windows::Win32::System::Environment::ExpandEnvironmentStringsW(PCWSTR(wide(s).as_ptr()), Some(&mut b)) } as usize;
    if n == 0 || n > b.len() { s.into() } else { String::from_utf16_lossy(&b[..n - 1]) }
}

/// Whether something exists, without waiting long for a server that is gone.
fn there(p: &str, f: fn(&std::fs::Metadata) -> bool) -> bool {
    let p = p.to_string();
    work::within(1500, move || std::fs::metadata(p).is_ok_and(|m| f(&m))) == Some(true)
}
fn link_target(lnk: &str) -> Option<String> {
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        l.cast::<IPersistFile>().ok()?.Load(PCWSTR(wide(lnk).as_ptr()), STGM_READ).ok()?;
        let mut b = [0u16; 1024];
        l.GetPath(&mut b, std::ptr::null_mut(), 0).ok()?;
        let s = String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0)?]);
        (!s.is_empty()).then_some(s)
    }
}
fn shortcut_folder(lnk: &str) -> Option<String> {
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        l.cast::<IPersistFile>().ok()?.Load(PCWSTR(wide(lnk).as_ptr()), STGM_READ).ok()?;
        let mut b = [0u16; 1024];
        l.GetPath(&mut b, std::ptr::null_mut(), 0).ok()?;
        let p = String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0)?]);
        std::fs::metadata(&p).ok()?.is_dir().then_some(p)
    }
}

/// Ask for dark context menus. Undocumented but stable since Windows 10 1903
/// (uxtheme ordinals 135 and 136); skipped when absent.
fn dark_menus(dark: bool) {
    unsafe {
        let Ok(m) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        if let (Some(set), Some(flush)) = (GetProcAddress(m, PCSTR(135 as _)), GetProcAddress(m, PCSTR(136 as _))) {
            let set: extern "system" fn(i32) -> i32 = std::mem::transmute(set);
            let flush: extern "system" fn() = std::mem::transmute(flush);
            set(if dark { 2 } else { 3 }); // ForceDark / ForceLight
            flush();
        }
    }
}

// -------------------------------------------------------------- deferred actions

fn new_window(p: &str) {
    if let Ok(e) = std::env::current_exe() {
        let _ = std::process::Command::new(e).arg(p).spawn();
    }
}

/// Buttons that are only a picture, in words.
pub fn cmd_name(c: Cmd) -> Option<&'static str> {
    Some(match c {
        Cmd::Back => "Back (Alt+Left arrow)", Cmd::Forward => "Forward (Alt+Right arrow)", Cmd::Up => "Up (Alt+Up arrow)", Cmd::Refresh => "Refresh (F5)", Cmd::NewTab => "Add new tab (Ctrl+T)",
        Cmd::LeftOut => "Folders before these", Cmd::Cut => "Cut (Ctrl+X)", Cmd::Copy => "Copy (Ctrl+C)", Cmd::Paste => "Paste (Ctrl+V)", Cmd::Rename => "Rename (F2)", Cmd::Share => "Share", Cmd::Delete => "Delete (Delete)",
        Cmd::MenuNew => "Create a new item here", Cmd::MenuSort => "Sort and group", Cmd::MenuView => "Layout and view options", Cmd::MenuMore => "See more", Cmd::MenuCloud => "OneDrive options",
        Cmd::DetailsPane => "Details pane (Alt+Shift+P)", Cmd::EndSearch => "Clear search", Cmd::View(View::Details) => "Details view", Cmd::View(View::Large) => "Large icons", Cmd::EmptyBin => "Empty Recycle Bin",
        Cmd::NetSettings => "Open settings",
        _ => return None,
    })
}

fn glyph(c: Cmd) -> &'static str {
    match c {
        Cmd::Backdrop(_) | Cmd::Backgrounds | Cmd::BackSettings => "\u{E771}", Cmd::LockScreen | Cmd::LockSettings => "\u{E72E}", Cmd::BackPause => "\u{E769}", Cmd::BackStop => "\u{E71A}", Cmd::WallpaperEngine => "\u{E7F4}",
        Cmd::OpenTab => "\u{E8A0}", Cmd::OpenWindow | Cmd::NewWindow => "\u{E8A7}", Cmd::OpenPlace => "\u{ED25}", Cmd::RunAs => "\u{E7EF}",
        Cmd::Cut => "\u{E8C6}", Cmd::Copy => "\u{E8C8}", Cmd::Paste | Cmd::PasteInto => "\u{E77F}", Cmd::PasteLink | Cmd::MakeLink => "\u{E71B}", Cmd::CopyPath => "\u{E62F}",
        Cmd::PinHome => "\u{E718}", Cmd::Favourite => "\u{E734}", Cmd::Unfavourite => "\u{E8D9}", Cmd::Unpin => "\u{E77A}", Cmd::Terminal => "\u{E756}", Cmd::Zip => "\u{E7B8}", Cmd::Extract => "\u{E8B7}",
        Cmd::KeepLocal => "\u{E73E}", Cmd::FreeSpace => "\u{E753}", Cmd::CloudLink => "\u{E71B}", Cmd::CloudWeb => "\u{E774}", Cmd::CloudBin => "\u{E74D}", Cmd::Drive(crate::drive::Ask::Sync) => "\u{E895}", Cmd::Drive(crate::drive::Ask::Resume | crate::drive::Ask::Start) => "\u{E768}", Cmd::Drive(crate::drive::Ask::Show) => "\u{E753}", Cmd::Drive(crate::drive::Ask::Confirm) => "\u{E74D}", Cmd::Drive(crate::drive::Ask::Restore) => "\u{E7A7}", Cmd::Properties => "\u{E90F}", Cmd::Refresh => "\u{E72C}", Cmd::Undo => "\u{E7A7}", Cmd::Redo => "\u{E7A6}",
        Cmd::NewFolder => "\u{E8F4}", Cmd::NewText => "\u{E8A5}", Cmd::EmptyBin | Cmd::Delete => "\u{E74D}", Cmd::Rename => "\u{E8AC}", Cmd::SelectAll => "\u{E8B3}",
        _ => "",
    }
}

fn rows(items: Vec<M>) -> Vec<Row> {
    items.into_iter().map(|i| match i {
        M::Sep => Row::sep(),
        M::Item(l, c, on, enabled) => Row::new(l, Kind::Cmd(c)).glyph(glyph(c)).check(on).on(enabled),
        M::Sub(l, v) => Row::new(l, Kind::Sub(rows(v))),
    }).collect()
}

/// Show a menu of ours with the app free to carry on underneath.
fn popup(hwnd: HWND, m: &mut Menu, pt: POINT) -> Option<Kind> {
    let (g, t, log) = with(|a| a.gfx.as_ref().map(|g| (g.sibling(), a.theme, a.timing))).flatten()?;
    menu::show(hwnd, m, pt, g, t, log)
}

fn run_acts(hwnd: HWND) {
    while let Some(a) = with(|a| if a.acts.is_empty() { None } else { Some(a.acts.remove(0)) }).flatten() {
        let note = |r: Result<()>| if let Err(e) = r && e.code() != ERROR_CANCELLED.to_hresult() {
            with(|a| a.tab().note = e.message().trim().to_string());
        };
        match a {
            Act::Menu(m, pt) => if let Some(Kind::Cmd(c)) = popup(hwnd, &mut Menu { rows: rows(m), ..Default::default() }, pt) {
                with(|a| a.cmd(c));
            },
            Act::Rows(rows, pt) => match popup(hwnd, &mut Menu { rows, ..Default::default() }, pt) {
                Some(Kind::Cmd(c)) => drop(with(|a| a.cmd(c))),
                Some(Kind::Path(p)) => drop(with(|a| a.show_item(&p))),
                _ => {}
            },
            Act::MapDrive(on) => {
                let Some((g, t, at)) = with(|a| {
                    // A shared folder that is selected or open is the likely one.
                    let share = |p: &str| p.starts_with(r"\\") && p[2..].trim_end_matches('\\').contains('\\');
                    let sel = a.sel_paths();
                    let at = match &sel[..] {
                        [p] if share(p) => p.clone(),
                        _ => Some(a.tabs[a.cur].loc.path.clone()).filter(|p| share(p)).unwrap_or_default(),
                    };
                    a.gfx.as_ref().map(|g| (g.sibling(), a.theme, at))
                }).flatten() else { continue };
                crate::netdrive::open(hwnd, on, &at, g, t, |drive| {
                    with(|a| a.go(&drive));
                }, |gone| {
                    with(|a| a.leave(gone));
                });
            }
            Act::PathMenu(path, pt) => path_menu(hwnd, &path, pt),
            Act::Context { mut menu, target, file, pt, ext, dir, at } => {
                let Some(tx) = with(|a| a.tx.clone()) else { continue };
                if !matches!(&target, Target::Items(v) if v.is_empty()) {
                    menu.host = Some(Host::start(tx, target, ext, file, dir));
                }
                let got = popup(hwnd, &mut menu, pt);
                match (got, menu.host.take()) {
                    (Some(Kind::Cmd(c)), _) => {
                        with(|a| match at {
                            Some(p) => a.cmd_at(c, &p),
                            None => a.cmd(c),
                        });
                    }
                    (Some(Kind::Ext(id)), Some(h)) => h.run(Req::Run(id)),
                    (Some(Kind::App(i)), Some(h)) => h.run(Req::App(i)),
                    _ => {}
                }
            }
            Act::Dropped { files, to, pt } => {
                let item = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c));
                let mut m = Menu { rows: vec![item("&Copy here", Cmd::CopyHere), item("&Move here", Cmd::MoveHere), item("Create &shortcuts here", Cmd::LinkHere), Row::sep(), Row::new("Cancel", Kind::Path(String::new()))], ..Default::default() };
                let Some(Kind::Cmd(c)) = popup(hwnd, &mut m, pt) else { continue };
                let items: Vec<Pidl> = files.iter().filter_map(|f| Pidl::parse(f).ok()).collect();
                with(|a| match c {
                    Cmd::CopyHere => a.operate(Op::Copy { items, to }, false),
                    Cmd::MoveHere => a.operate(Op::Move { items, to }, false),
                    _ => work::make(a.tx.clone(), to.clone(), false, move || files.iter().map(|f| crate::info::make_link_in(f, &to)).collect()),
                });
            }
            Act::Props(p) => {
                let Some((g, t, log)) = with(|a| a.gfx.as_ref().map(|g| (g.sibling(), a.theme, a.timing))).flatten() else { continue };
                props::open(Some(hwnd), p, g, t, log, false);
            }
            Act::Versions(p) => {
                let Some((g, t, log)) = with(|a| a.gfx.as_ref().map(|g| (g.sibling(), a.theme, a.timing))).flatten() else { continue };
                props::open(Some(hwnd), vec![p], g, t, log, true);
            }
            Act::Places(rows, pt) => if let Some(Kind::Path(p)) = popup(hwnd, &mut Menu { rows, ..Default::default() }, pt) {
                with(|a| if p.starts_with("::") { a.go(&p) } else {
                    a.set_text(E_ADDR, &p);
                    a.go_typed();
                });
            },
            Act::New(p, dir, pt) => {
                let Some(tx) = with(|a| a.tx.clone()) else { continue };
                let mut m = Menu { kind: "new".into(), rows: vec![Row::new("&Folder\tCtrl+Shift+N", Kind::Cmd(Cmd::NewFolder)).glyph(glyph(Cmd::NewFolder)), Row::sep(), Row::new("Loading…", Kind::Note)], ..Default::default() };
                m.host = Some(Host::start(tx, Target::Folder(p), false, None, dir));
                match (popup(hwnd, &mut m, pt), m.host.take()) {
                    (Some(Kind::Cmd(c)), _) => drop(with(|a| a.cmd(c))),
                    (Some(Kind::Ext(id)), Some(h)) => h.run(Req::Run(id)),
                    _ => {}
                }
            }
            Act::Type(c) => {
                let Some(e) = with(|a| a.edits[E_FIND]) else { continue };
                unsafe {
                    let _ = SetFocus(Some(e));
                    let n = GetWindowTextLengthW(e);
                    SendMessageW(e, EM_SETSEL, Some(WPARAM(n as usize)), Some(LPARAM(n as isize)));
                    let _ = PostMessageW(Some(e), WM_CHAR, WPARAM(c as usize), LPARAM(1));
                }
            }
            Act::AskOpen(n) => if let Some((look, tx)) = with(|a| (a.look(), a.tx.clone())) {
                jobs::ask(look, jobs::Dialog { title: format!("Open all {n} items?"), text: "Each of them opens in a window or tab of its own.".into(), buttons: vec![("Open", 1), ("Cancel", 0)], ..Default::default() }, move |b| if b == 1 {
                    tx.send(Msg::OpenAll(false));
                });
            },
            Act::RestoreAll => if let Some((look, tx, p)) = with(|a| {
                let t = &a.tabs[a.cur];
                (a.look(), a.tx.clone(), t.virt.iter().filter(|v| !v.pidl.0.is_null()).map(|v| v.pidl.clone()).collect::<Vec<_>>())
            }) {
                jobs::ask(look, jobs::Dialog { title: "Restore everything in the Recycle Bin?".into(), text: "All items go back to where they were deleted from.".into(), buttons: vec![("Restore all", 1), ("Cancel", 0)], ..Default::default() }, move |b| if b == 1 {
                    let error = shell::invoke_verb(HWND::default(), &p, "undelete").err();
                    tx.send(Msg::OpDone { done: OpDone { undo: vec![], created: vec![], error }, kind: OpKind::Do, rename: false, dir: RECYCLE.into() });
                });
            },
            Act::Drag(p, stand_in) => {
                note(shell::drag(hwnd, &p, stand_in).map(|_| ()));
                with(|a| {
                    a.drag = Drag::None;
                    a.drop_on = None;
                });
            }
            Act::Open(p, dir) => p.iter().for_each(|p| {
                let r = shell::open(hwnd, p, (!dir.is_empty()).then_some(&dir));
                // A device on the network with nothing to open shows what it is.
                match p.name(SIGDN_DESKTOPABSOLUTEPARSING) {
                    Some(n) if r.is_err() && n.starts_with("::") => {
                        with(|a| a.acts.push(Act::Props(vec![n])));
                    }
                    _ => note(r),
                }
            }),
            Act::Verb(p, v) => {
                note(shell::invoke_verb(hwnd, &p, v));
                if v.contains("home") {
                    with(|a| {
                        work::nav(a.tx.clone(), "pins".into(), (false, false));
                        a.reload_all(HOME);
                    });
                }
            }
            Act::Clip(p, cut) => {
                note(shell::clip_set(&p, cut));
                with(|a| a.can_paste = shell::clip_has_files());
            }
            Act::Paste(p, link) => note(shell::paste(hwnd, &p, link)),
            Act::Focus(h) => unsafe {
                if GetFocus() != h {
                    let _ = SetFocus(Some(h));
                }
            },
            Act::Preview(p) => show_preview(hwnd, p),
            Act::EmptyBin => empty_bin(),
            Act::Message(m) => {
                let (title, text) = m.split_once("\n\n").unwrap_or((&m, ""));
                if let Some(look) = with(|a| a.look()) {
                    jobs::ask(look, jobs::Dialog { title: title.into(), text: text.into(), buttons: vec![("OK", 1)], ..Default::default() }, |_| {});
                }
            }
            Act::Full => full_screen(hwnd),
            Act::Ghost(pt) => tabs::ghost(hwnd, pt),
            Act::HandTab(to, pt) => tabs::hand_over(hwnd, to, pt),
            Act::TearTab(pt, off) => tabs::tear_off(hwnd, pt, off),
            Act::MoveWindow => tabs::move_window(hwnd),
            Act::Close => unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
        }
        with(|a| a.redraw());
    }
}

fn clear_clip() {
    unsafe {
        let _ = OleSetClipboard(None::<&IDataObject>);
    }
}

/// Ask, then empty the Recycle Bin on every drive.
fn empty_bin() {
    let Some((look, tx)) = with(|a| (a.look(), a.tx.clone())) else { return };
    let mut q = SHQUERYRBINFO { cbSize: size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    let _ = unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut q) };
    if q.i64NumItems == 0 {
        return with(|a| {
            a.tab().note = "The Recycle Bin is empty.".into();
            a.redraw();
        }).unwrap_or(());
    }
    let title = if q.i64NumItems == 1 { "Permanently delete the item in the Recycle Bin?".into() } else { format!("Permanently delete all {} items in the Recycle Bin?", crate::props::num(q.i64NumItems as u64)) };
    let d = jobs::Dialog { title, text: format!("This frees {} and can't be undone.", engine::format_bytes(q.i64Size as u64)), buttons: vec![("Empty Recycle Bin", 1), ("Cancel", 0)], ..Default::default() };
    jobs::ask(look, d, move |b| if b == 1 {
        let error = unsafe { SHEmptyRecycleBinW(None, None, SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI) }.err();
        tx.send(Msg::OpDone { done: OpDone { undo: vec![], created: vec![], error }, kind: OpKind::Do, rename: false, dir: RECYCLE.into() });
    });
}

/// Drop-down of sub-folders from a breadcrumb arrow.
fn path_menu(hwnd: HWND, path: &str, pt: POINT) {
    let kids: Vec<(String, String)> = if path == NETWORK {
        // Looking takes half a minute; what the tree and list have must do.
        with(|a| {
            let mut v: Vec<(String, String)> = a.tree.iter().filter(|n| n.path.starts_with(r"\\") && !n.path[2..].contains('\\')).map(|n| (n.label.clone(), n.path.clone())).collect();
            for t in a.tabs.iter().filter(|t| t.loc.path == NETWORK) {
                v.extend((0..t.virt.len()).filter(|&i| t.virt[i].folder).map(|i| (t.list.name(i), t.path(i))));
            }
            v.sort();
            v.dedup();
            v
        }).unwrap_or_default()
    } else {
        let p = path.to_string();
        match work::within(3000, move || kids_of(&p)) {
            Some(v) => v,
            None => {
                let _ = popup(hwnd, &mut Menu { rows: vec![Row::new("This place does not answer", Kind::Note)], ..Default::default() }, pt);
                return;
            }
        }
    };
    let v = kids.into_iter().take(500).map(|(n, p)| Row::new(&n.replace('&', "&&"), Kind::Path(p)).glyph("\u{E8B7}")).collect::<Vec<_>>();
    if let Some(Kind::Path(p)) = popup(hwnd, &mut Menu { rows: if v.is_empty() { vec![Row::new("No folders", Kind::Note)] } else { v }, ..Default::default() }, pt) {
        with(|a| a.go(&p));
    }
}

fn kids_of(path: &str) -> Vec<(String, String)> {
    if path.starts_with("::") {
        return Pidl::parse(path).and_then(|p| shell::list_virtual(&p)).map(|(l, v)| v.into_iter().enumerate().filter(|(_, v)| v.folder).map(|(i, v)| (l.name(i), v.parse)).collect()).unwrap_or_default();
    }
    let Ok(l) = engine::list_dir(path, &AtomicBool::new(false), |_| true) else { return vec![] };
    let mut idx: Vec<u32> = (0..l.len() as u32).filter(|&i| l.entries[i as usize].is_dir() && l.entries[i as usize].attrs & engine::ATTR_HIDDEN == 0).collect();
    engine::sort(&l, &mut idx, SortBy::Name, false, &|_| 0, false);
    idx.iter().map(|&i| (l.name(i as usize), shell::join(path, &l.name(i as usize)))).collect()
}

fn full_screen(hwnd: HWND) {
    thread_local!(static WAS: RefCell<Option<WINDOWPLACEMENT>> = const { RefCell::new(None) });
    unsafe {
        let st = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        if let Some(p) = WAS.take() {
            SetWindowLongW(hwnd, GWL_STYLE, (st | WS_OVERLAPPEDWINDOW.0) as i32);
            let _ = SetWindowPlacement(hwnd, &p);
        } else {
            let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            let _ = GetWindowPlacement(hwnd, &mut p);
            WAS.set(Some(p));
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi);
            let q = mi.rcMonitor;
            SetWindowLongW(hwnd, GWL_STYLE, (st & !WS_OVERLAPPEDWINDOW.0) as i32);
            let _ = SetWindowPos(hwnd, None, q.left, q.top, q.right - q.left, q.bottom - q.top, SWP_FRAMECHANGED | SWP_NOZORDER);
        }
    }
}

/// Host the preview handler registered for a file, as Explorer's pane does.
fn show_preview(hwnd: HWND, path: Option<String>) {
    use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
    if let Some(h) = PREVIEW.take() {
        unsafe {
            let _ = h.Unload();
        }
    }
    let Some(path) = path else { return };
    let Some((q, scale)) = with(|a| (a.side_rect, a.scale)) else { return };
    let ext = path.rsplit('\\').next().and_then(|n| n.rfind('.').map(|p| n[p..].to_lowercase())).unwrap_or_default();
    let run = || -> Result<IPreviewHandler> {
        let none = || windows_core::Error::from(E_NOTIMPL);
        let id = shell::preview_clsid(&ext).ok_or_else(none)?;
        let w = wide(&path);
        unsafe {
            let h: IPreviewHandler = CoCreateInstance(&id, None, CLSCTX_LOCAL_SERVER)?;
            if let Ok(i) = h.cast::<IInitializeWithStream>() {
                i.Initialize(&SHCreateStreamOnFileEx(PCWSTR(w.as_ptr()), (STGM_READ | STGM_SHARE_DENY_NONE).0, 0, false, None::<&IStream>)?, STGM_READ.0)?;
            } else if let Ok(i) = h.cast::<IInitializeWithFile>() {
                i.Initialize(PCWSTR(w.as_ptr()), STGM_READ.0)?;
            } else {
                h.cast::<IInitializeWithItem>()?.Initialize(&shell::item_from_path(&path)?, STGM_READ.0)?;
            }
            let k = |v: f32| (v * scale) as i32;
            let rc = RECT { left: k(q.x + 2.0), top: k(q.y), right: k(q.right()), bottom: k(q.bottom()) };
            h.SetWindow(hwnd, &rc)?;
            h.SetRect(&rc)?;
            h.DoPreview()?;
            Ok(h)
        }
    };
    match run() {
        Ok(h) => PREVIEW.set(Some(h)),
        Err(_) => {
            with(|a| a.preview = Preview::Note("No preview available.".into()));
        }
    }
}

// -------------------------------------------------------------- drop target

#[implement(IDropTarget, Agile = false)]
struct Drops {
    hwnd: HWND,
    helper: Option<IDropTargetHelper>,
    data: RefCell<Option<IDataObject>>,
    /// Folder under the pointer, its own shell drop target, and the last effect.
    over: RefCell<Option<(String, IDropTarget)>>,
    effect: std::cell::Cell<DROPEFFECT>,
    right: std::cell::Cell<bool>,
    /// The tab or folder of the tree under the pointer, since when, and whether it was opened for that.
    rest: RefCell<Option<(Hit, std::time::Instant, bool)>>,
}
// Safety: created, registered and called only on the UI thread; OLE marshals
// calls from other processes to the thread that registered the target.
unsafe impl Send for Drops {}
unsafe impl Sync for Drops {}
impl Drops_Impl {
    fn track(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, eff: *mut DROPEFFECT) {
        let mut p = POINT { x: pt.x, y: pt.y };
        let to = with(|a| {
            unsafe {
                let _ = ScreenToClient(a.hwnd, &mut p);
            }
            let (x, y) = (p.x as f32 / a.scale, p.y as f32 / a.scale);
            // Resting on a closed folder of the tree opens it, on a tab shows it.
            let on = match a.target(x, y) {
                Some(Hit::Node(i) | Hit::NodeArrow(i)) => Some(Hit::Node(i)),
                Some(h @ Hit::Tab(_)) => Some(h),
                _ => None,
            };
            let mut rest = self.rest.borrow_mut();
            if rest.as_ref().map(|r| &r.0) != on.as_ref() {
                *rest = on.map(|h| (h, std::time::Instant::now(), false));
            } else if let Some((h, since, done)) = &mut *rest
                && !*done
                && since.elapsed().as_millis() > if matches!(h, Hit::Tab(_)) { 500 } else { 900 }
            {
                *done = true;
                match *h {
                    Hit::Tab(i) if i != a.cur => a.switch(i),
                    Hit::Node(i) if a.tree.get(i).is_some_and(|n| n.can_open && !n.open) => a.toggle_node(i),
                    _ => {}
                }
            }
            drop(rest);
            if matches!(a.target(x, y), Some(Hit::Tree | Hit::Node(_) | Hit::NodeArrow(_))) {
                let i = a.items;
                a.tree_scroll += if y < i.y + 20.0 { -8.0 } else if y > i.y + a.tree_h - 20.0 { 8.0 } else { 0.0 };
                a.redraw();
            }
            // Scroll when hovering near the top or bottom of the list.
            let i = a.items;
            if x > i.x && x < i.right() {
                let d = if y > i.y && y < i.y + 24.0 { -10.0 } else if y > i.bottom() - 24.0 && y < i.bottom() { 10.0 } else { 0.0 };
                if d != 0.0 {
                    let s = (a.tabs[a.cur].scroll + d).max(0.0);
                    a.tab().scroll = s;
                    a.redraw();
                }
            }
            a.drop_target(x, y)
        }).flatten();
        let allowed = unsafe { *eff };
        let same = self.over.borrow().as_ref().map(|o| &o.0) == to.as_ref();
        let to_home = to.as_deref() == Some(HOME);
        if !same {
            self.leave();
            if let (Some(t), Some(d)) = (&to, self.data.borrow().as_ref())
                && let Ok(dt) = Pidl::parse(t).and_then(|p| shell::drop_target(self.hwnd, &p))
            {
                let mut e = allowed;
                if unsafe { dt.DragEnter(d, keys, *pt, &mut e) }.is_ok() {
                    *self.over.borrow_mut() = Some((t.clone(), dt));
                }
            }
            with(|a| {
                a.drop_on = to.filter(|t| *t != a.tabs[a.cur].loc.path);
                a.redraw();
            });
        }
        let mut e = DROPEFFECT_NONE;
        // On Home: folders are pinned there.
        if self.over.borrow().as_ref().is_some_and(|o| o.0 == HOME) || to_home {
            e = if allowed.contains(DROPEFFECT_LINK) && !self.folders().is_empty() { DROPEFFECT_LINK } else { DROPEFFECT_NONE };
        } else if let Some((_, dt)) = &*self.over.borrow() {
            e = allowed;
            if unsafe { dt.DragOver(keys, *pt, &mut e) }.is_err() {
                e = DROPEFFECT_NONE;
            }
        }
        self.effect.set(e);
        unsafe { *eff = e };
    }
    /// The folders among what is dragged.
    fn folders(&self) -> Vec<String> {
        self.data.borrow().as_ref().map_or(vec![], shell::files_of).into_iter().filter(|p| there(p, |m| m.is_dir())).collect()
    }
    fn leave(&self) {
        if let Some((_, dt)) = self.over.borrow_mut().take() {
            unsafe {
                let _ = dt.DragLeave();
            }
        }
    }
}
#[allow(non_snake_case)]
impl IDropTarget_Impl for Drops_Impl {
    fn DragEnter(&self, d: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, eff: *mut DROPEFFECT) -> Result<()> {
        *self.data.borrow_mut() = d.cloned();
        self.right.set(keys.contains(MK_RBUTTON));
        self.track(keys, pt, eff);
        if let (Some(h), Some(d)) = (&self.helper, d.as_ref()) {
            unsafe {
                let _ = h.DragEnter(self.hwnd, d, &POINT { x: pt.x, y: pt.y }, *eff);
            }
        }
        Ok(())
    }
    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, eff: *mut DROPEFFECT) -> Result<()> {
        self.track(keys, pt, eff);
        if let Some(h) = &self.helper {
            unsafe {
                let _ = h.DragOver(&POINT { x: pt.x, y: pt.y }, *eff);
            }
        }
        Ok(())
    }
    fn DragLeave(&self) -> Result<()> {
        self.leave();
        *self.data.borrow_mut() = None;
        with(|a| {
            a.drop_on = None;
            a.redraw();
        });
        if let Some(h) = &self.helper {
            unsafe {
                let _ = h.DragLeave();
            }
        }
        Ok(())
    }
    fn Drop(&self, d: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, eff: *mut DROPEFFECT) -> Result<()> {
        let may = unsafe { *eff };
        self.track(keys, pt, eff);
        let e = self.effect.get();
        let Some(d) = d.as_ref() else { return Ok(()) };
        if let Some(h) = &self.helper {
            unsafe {
                let _ = h.Drop(d, &POINT { x: pt.x, y: pt.y }, e);
            }
        }
        let home = with(|a| {
            let mut p = POINT { x: pt.x, y: pt.y };
            let _ = unsafe { ScreenToClient(a.hwnd, &mut p) };
            a.drop_target(p.x as f32 / a.scale, p.y as f32 / a.scale).as_deref() == Some(HOME)
        }) == Some(true);
        let over = self.over.borrow_mut().take();
        if home {
            let p: Vec<Pidl> = self.folders().iter().filter_map(|f| Pidl::parse(f).ok()).collect();
            unsafe { *eff = DROPEFFECT_NONE };
            with(|a| {
                a.drop_on = None;
                // One at a time, as the entry only exists for one.
                p.into_iter().for_each(|p| a.acts.push(Act::Verb(vec![p], "pintohome")));
            });
            let _ = unsafe { PostMessageW(Some(self.hwnd), WM_WORK, WPARAM(0), LPARAM(0)) };
        } else if let Some((to, dt)) = over {
            let files = shell::files_of(d);
            let plain = there(&to, |m| m.is_dir()) && !shell::is_fonts(&to);
            let zip = !plain && archive::inside(&to).is_some();
            let names = if zip || plain && files.is_empty() { shell::names_of(d) } else { vec![] };
            let cut = e == DROPEFFECT_MOVE;
            // Into the bin: as if by the Delete key, so it can be undone.
            if to == RECYCLE && !files.is_empty() && cut {
                unsafe {
                    let _ = dt.DragLeave();
                    *eff = DROPEFFECT_NONE;
                }
                let items: Vec<Pidl> = files.iter().filter_map(|f| Pidl::parse(f).ok()).collect();
                with(|a| {
                    a.operate(Op::Delete { items, permanent: false }, false);
                    a.drop_on = None;
                });
                return Ok(());
            }
            let stays = names.iter().all(|n| shell::split(n).is_some_and(|(d, _)| d.eq_ignore_ascii_case(&to)));
            if self.right.get() && plain && !files.is_empty() && may.contains(DROPEFFECT_MOVE) {
                unsafe {
                    let _ = dt.DragLeave();
                    *eff = DROPEFFECT_NONE;
                }
                // Asked once the drag has ended; the source is still waiting now.
                with(|a| a.acts.push(Act::Dropped { files, to, pt: POINT { x: pt.x, y: pt.y } }));
                unsafe {
                    let _ = PostMessageW(Some(self.hwnd), WM_WORK, WPARAM(0), LPARAM(0));
                }
            } else if !self.right.get() && (cut || e == DROPEFFECT_COPY) && archive::mine(&names, zip, cut) {
                unsafe {
                    let _ = dt.DragLeave();
                    *eff = DROPEFFECT_NONE;
                }
                if !stays {
                    with(|a| a.operate(Op::Take { items: names, to, cut }, false));
                }
            } else if plain && !files.is_empty() && (e == DROPEFFECT_COPY || e == DROPEFFECT_MOVE) {
                // Run it ourselves so it can be undone.
                unsafe {
                    let _ = dt.DragLeave();
                    *eff = DROPEFFECT_NONE; // the source must not delete anything
                }
                let items: Vec<Pidl> = files.iter().filter_map(|f| Pidl::parse(f).ok()).collect();
                let op = if e == DROPEFFECT_MOVE { Op::Move { items, to } } else { Op::Copy { items, to } };
                with(|a| a.operate(op, false));
            } else {
                unsafe {
                    let _ = dt.Drop(d, keys, *pt, eff);
                }
                with(|a| a.load(a.cur));
            }
        }
        *self.data.borrow_mut() = None;
        with(|a| {
            a.drop_on = None;
            a.redraw();
        });
        Ok(())
    }
}

// -------------------------------------------------------------- window procedure

unsafe extern "system" fn edit_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, id: usize, parent: usize) -> LRESULT {
    unsafe {
        let post = |k: usize| {
            let _ = PostMessageW(Some(HWND(parent as _)), WM_EDIT, WPARAM(id), LPARAM(k as isize));
        };
        let k = VIRTUAL_KEY(wp.0 as u16);
        match m {
            WM_KEYDOWN if matches!(k, VK_RETURN | VK_ESCAPE | VK_TAB) || matches!(k, VK_DOWN | VK_F6) && id == E_FIND || k == VK_F6 && id == E_ADDR => {
                post(wp.0);
                return LRESULT(0);
            }
            WM_KEYDOWN if k == VK_A && GetKeyState(VK_CONTROL.0 as i32) < 0 => {
                SendMessageW(h, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                return LRESULT(0);
            }
            WM_CHAR if matches!(wp.0, 1 | 9 | 13 | 27) => return LRESULT(0),
            WM_GETOBJECT => crate::access::name_box(h, match id {
                E_ADDR => "Address",
                E_FIND => "Search this folder",
                _ => "New name",
            }),
            WM_KILLFOCUS if id != E_FIND => post(0),
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(h, Some(edit_proc), id);
            }
            _ => {}
        }
        DefSubclassProc(h, m, wp, lp)
    }
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(r) = crate::access::message(h, m, wp, lp) {
        return r;
    }
    let r = handle(h, m, wp, lp);
    if m != WM_NCHITTEST && m != WM_PAINT {
        run_acts(h);
    }
    r.unwrap_or_else(|| unsafe { DefWindowProcW(h, m, wp, lp) })
}

/// What Explorer tells every window when it has started.
fn taskbar_created() -> u32 {
    static ID: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *ID.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

fn handle(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    let zero = Some(LRESULT(0));
    let (lx, ly) = ((lp.0 & 0xffff) as i16 as i32, (lp.0 >> 16 & 0xffff) as i16 as i32);
    let at = |a: &App| (lx as f32 / a.scale, ly as f32 / a.scale);
    let at_screen = |a: &App| {
        let mut p = POINT { x: lx, y: ly };
        unsafe {
            let _ = ScreenToClient(a.hwnd, &mut p);
        }
        (p.x as f32 / a.scale, p.y as f32 / a.scale)
    };
    match m {
        WM_NCCALCSIZE if wp.0 != 0 => unsafe {
            // Keep the normal borders but give the caption area to the tab strip.
            let p = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
            let top = p.rgrc[0].top;
            DefWindowProcW(h, m, wp, lp);
            p.rgrc[0].top = top;
            if IsZoomed(h).as_bool() {
                let d = GetDpiForWindow(h);
                p.rgrc[0].top += GetSystemMetricsForDpi(SM_CYFRAME, d) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, d);
            }
            zero
        },
        WM_NCHITTEST => {
            let d = unsafe { DefWindowProcW(h, m, wp, lp) };
            if d.0 as u32 != HTCLIENT {
                return Some(d);
            }
            with(|a| {
                let (x, y) = at_screen(a);
                a.hit_test(x, y)
            }).flatten().map(|v| LRESULT(v as isize)).or(Some(d))
        }
        WM_NCMOUSEMOVE => {
            with(|a| {
                let hh = match wp.0 as u32 { HTMINBUTTON => Some(Hit::Min), HTMAXBUTTON => Some(Hit::Max), HTCLOSE => Some(Hit::Close), _ => None };
                if a.hover != hh {
                    a.hover = hh;
                    a.redraw();
                }
            });
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: h, dwHoverTime: 0 };
            unsafe {
                let _ = TrackMouseEvent(&mut t);
            }
            None
        }
        WM_NCLBUTTONDOWN if matches!(wp.0 as u32, HTMINBUTTON | HTMAXBUTTON | HTCLOSE) => zero,
        WM_NCLBUTTONUP if matches!(wp.0 as u32, HTMINBUTTON | HTMAXBUTTON | HTCLOSE) => {
            let c = match wp.0 as u32 { HTMINBUTTON => SC_MINIMIZE, HTCLOSE => SC_CLOSE, _ if unsafe { IsZoomed(h) }.as_bool() => SC_RESTORE, _ => SC_MAXIMIZE };
            unsafe {
                let _ = PostMessageW(Some(h), WM_SYSCOMMAND, WPARAM(c as usize), LPARAM(0));
            }
            zero
        }
        WM_NCMOUSELEAVE | WM_MOUSELEAVE => {
            with(|a| {
                a.hover = None;
                a.no_tip();
                a.redraw();
            });
            zero
        }
        WM_PAINT => {
            // A paint that arrives while the app is busy is simply repeated.
            if with(|a| a.paint()).is_none() {
                unsafe {
                    let _ = ValidateRect(Some(h), None);
                }
            }
            zero
        }
        WM_ERASEBKGND => Some(LRESULT(1)),
        WM_SIZE => {
            with(|a| {
                a.client = (lx as u16 as u32, ly as u16 as u32);
                a.maximized = wp.0 as u32 == SIZE_MAXIMIZED;
                a.sel_changed();
                a.redraw();
            });
            zero
        }
        WM_DPICHANGED => {
            let q = unsafe { *(lp.0 as *const RECT) };
            with(|a| {
                a.scale = (wp.0 & 0xffff) as f32 / 96.0;
                a.images.clear();
                a.style_edits();
            });
            unsafe {
                let _ = SetWindowPos(h, None, q.left, q.top, q.right - q.left, q.bottom - q.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            zero
        }
        WM_GETMINMAXINFO => {
            let s = unsafe { GetDpiForWindow(h) } as i32;
            unsafe { (*(lp.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: 520 * s / 96, y: 320 * s / 96 } };
            zero
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            with(|a| {
                let (x, y) = at(a);
                a.mouse_down(x, y, m == WM_LBUTTONDBLCLK);
            });
            zero
        }
        WM_LBUTTONUP => {
            with(|a| {
                let (x, y) = at(a);
                a.mouse_up(x, y);
            });
            zero
        }
        WM_MOUSEMOVE => {
            with(|a| {
                let (x, y) = at(a);
                a.mouse_move(x, y);
            });
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
            unsafe {
                let _ = TrackMouseEvent(&mut t);
            }
            zero
        }
        // Mouse taken away in the middle of a drag, for instance by Alt+Tab.
        WM_CAPTURECHANGED => {
            with(|a| a.cancel_tab());
            zero
        }
        WM_MOVING => {
            tabs::moving(h);
            None
        }
        tabs::WM_TAB => {
            with(|a| {
                let (x, _) = at_screen(a);
                let s = (wp.0 != 0).then(|| a.slot(x));
                if a.drop_tab != s {
                    a.drop_tab = s;
                    a.redraw();
                }
            });
            zero
        }
        m if m == taskbar_created() => {
            crate::announce::again(h);
            zero
        }
        WM_COPYDATA => Some(LRESULT(tabs::receive(h, lp) as isize)),
        WM_MBUTTONUP => {
            with(|a| {
                let (x, y) = at(a);
                match a.target(x, y) {
                    Some(Hit::Tab(i) | Hit::TabClose(i)) => a.close_tab(i),
                    Some(Hit::Node(i)) => {
                        let p = a.tree[i].path.clone();
                        a.open_tab(&p, false);
                    }
                    Some(Hit::Crumb(p)) => a.open_tab(&p, false),
                    Some(Hit::Item(p)) => {
                        let t = &a.tabs[a.cur];
                        if let Some(i) = t.at(p).filter(|&i| t.is_folder(i)) {
                            let p = t.path(i);
                            a.open_tab(&p, false);
                        }
                    }
                    _ => {}
                }
            });
            zero
        }
        WM_XBUTTONUP => {
            with(|a| a.travel(wp.0 >> 16 & 1 != 0));
            Some(LRESULT(1))
        }
        WM_RBUTTONUP => {
            with(|a| {
                let (x, y) = at(a);
                a.context(x, y, false);
            });
            zero
        }
        WM_MOUSEWHEEL => {
            with(|a| {
                let (x, y) = at_screen(a);
                a.wheel((wp.0 >> 16) as i16 as i32, x, y, false);
            });
            zero
        }
        WM_MOUSEHWHEEL => {
            with(|a| {
                let (x, y) = at_screen(a);
                a.wheel(-((wp.0 >> 16) as i16 as i32), x, y, true);
            });
            zero
        }
        WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
            let id = with(|a| {
                let mut p = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut p);
                    let _ = ScreenToClient(h, &mut p);
                }
                match a.target(p.x as f32 / a.scale, p.y as f32 / a.scale) {
                    Some(Hit::TreeEdge | Hit::SideEdge | Hit::ColumnEdge(_)) => IDC_SIZEWE,
                    Some(Hit::Address) => IDC_IBEAM,
                    _ => IDC_ARROW,
                }
            })?;
            if HWND(wp.0 as _) != h {
                return None; // the text boxes set their own
            }
            unsafe { SetCursor(LoadCursorW(None, id).ok()) };
            Some(LRESULT(1))
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => with(|a| a.key(VIRTUAL_KEY(wp.0 as u16))).filter(|x| *x).map(|_| LRESULT(0)),
        WM_CHAR => {
            with(|a| if let Some(c) = char::from_u32(wp.0 as u32) {
                a.typed_char(c);
            });
            zero
        }
        WM_SYSCHAR if matches!(wp.0 as u8, b'd' | b'D' | b'p' | b'P' | 13) => zero, // no beep
        WM_COMMAND if (wp.0 >> 16) as u32 == EN_CHANGE && wp.0 & 0xffff == E_FIND => {
            // Ignored while the app itself is setting the text (it is borrowed then).
            with(|a| unsafe { SetTimer(Some(a.hwnd), T_SEARCH, 300, None) });
            zero
        }
        WM_EDIT => {
            with(|a| a.edit_event(wp.0, lp.0 as usize));
            zero
        }
        WM_TIMER => {
            unsafe {
                let _ = KillTimer(Some(h), wp.0);
            }
            with(|a| match wp.0 {
                T_SEARCH => a.search_now(),
                T_TYPE => a.typed.clear(),
                T_TIP => {
                    a.tip = a.tip_for();
                    a.more_tip();
                    a.redraw();
                }
                T_PREVIEW => a.want_preview(),
                T_RENAME => if let Some(p) = a.rename_soon.take()
                    && a.sel_paths() == [p]
                    && a.drag == Drag::None
                    && unsafe { GetForegroundWindow() } == a.hwnd
                {
                    a.start_rename();
                    a.pump();
                },
                T_LISTEN => a.listen(),
                T_DRIVES => {
                    a.reload_all(THIS_PC);
                    // The tree only when a drive came or went.
                    let now = unsafe { windows::Win32::Storage::FileSystem::GetLogicalDrives() };
                    if std::mem::replace(&mut a.letters, now) != now {
                        a.refresh_drives();
                    }
                }
                _ => {}
            });
            zero
        }
        WM_CTLCOLOREDIT => with(|a| {
            let c = |v: u32| COLORREF((v & 0xff) << 16 | v & 0xff00 | (v >> 16) & 0xff);
            unsafe {
                let dc = HDC(wp.0 as _);
                SetTextColor(dc, c(a.theme.text));
                SetBkColor(dc, c(a.theme.field));
            }
            LRESULT(a.brush.0 as isize)
        }),
        WM_WORK => {
            with(|a| a.pump());
            zero
        }
        WM_ACTIVATE => {
            if wp.0 & 0xffff == 0 {
                menu::cancel();
            }
            with(|a| {
                (a.woke, a.rename_soon) = (std::time::Instant::now(), None);
                a.can_paste = shell::clip_has_files();
                a.redraw();
            });
            None
        }
        WM_APPCOMMAND => {
            // Keys of their own on many keyboards.
            let c = match APPCOMMAND_ID((lp.0 >> 16) as u32 & 0xfff) {
                APPCOMMAND_BROWSER_BACKWARD => Cmd::Back,
                APPCOMMAND_BROWSER_FORWARD => Cmd::Forward,
                APPCOMMAND_BROWSER_REFRESH => Cmd::Refresh,
                APPCOMMAND_BROWSER_SEARCH | APPCOMMAND_FIND => {
                    with(|a| a.acts.push(Act::Focus(a.edits[E_FIND])));
                    return Some(LRESULT(1));
                }
                APPCOMMAND_NEW => Cmd::NewWindow,
                APPCOMMAND_COPY => Cmd::Copy,
                APPCOMMAND_CUT => Cmd::Cut,
                APPCOMMAND_PASTE => Cmd::Paste,
                APPCOMMAND_UNDO => Cmd::Undo,
                APPCOMMAND_REDO => Cmd::Redo,
                _ => return None,
            };
            with(|a| a.cmd(c));
            Some(LRESULT(1))
        }
        WM_SETFOCUS => zero,
        WM_DEVICECHANGE => {
            unsafe {
                SetTimer(Some(h), T_DRIVES, 400, None);
            }
            None
        }
        WM_DRIVES => {
            // Many can come at once: one look after they stop.
            unsafe {
                let l = SHChangeNotification_Lock(HANDLE(wp.0 as _), lp.0 as u32, None, None);
                let _ = SHChangeNotification_Unlock(HANDLE(l.0));
                SetTimer(Some(h), T_DRIVES, 400, None);
            }
            zero
        }
        WM_SETTINGCHANGE => {
            with(|a| {
                a.load_theme();
                a.style_edits();
                a.redraw();
            });
            None
        }
        WM_CLOSE => {
            save(h);
            show_preview(h, None);
            unsafe {
                let _ = RevokeDragDrop(h);
                let _ = DestroyWindow(h);
            }
            zero
        }
        WM_ENDSESSION => {
            if wp.0 != 0 {
                save(h); // signing out or shutting down
                if shell::explorer_setting("PersistBrowsers") == Some(1)
                    && let Some(p) = with(|a| {
                        // The tab in front opens last, so it is in front again.
                        let mut v: Vec<String> = a.tabs.iter().map(|t| t.loc.path.clone()).collect();
                        let front = v.remove(a.cur);
                        v.push(front);
                        v
                    })
                {
                    crate::replace::open_again(&p);
                }
            }
            zero
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            zero
        }
        _ => None,
    }
}

// -------------------------------------------------------------- settings file

/// The way a column goes at the first click: newest and largest first.
fn starts_down(s: SortBy) -> bool {
    matches!(s, SortBy::Modified | SortBy::Size | SortBy::Created) || matches!(s, SortBy::Prop(i) if Col::Prop(i).starts_desc())
}

fn settings_path() -> Option<std::path::PathBuf> {
    Some(std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("SwiftExplorer").join("settings.txt"))
}

pub fn load_settings(text: &str) -> (Settings, Option<[i32; 5]>) {
    let adv = |n: &str, d: u32| shell::explorer_setting(n).unwrap_or(d);
    let mut s = Settings {
        nav_pane: true, nav_w: 230.0, side: Side::None, side_w: 320.0, compact: adv("UseCompactMode", 0) == 1, hidden: adv("Hidden", 2) == 1, superhidden: adv("ShowSuperHidden", 0) == 1,
        ext: adv("HideFileExt", 1) == 0, fast_index: false, checks: adv("AutoCheckSelect", 0) == 1, one_click: shell::one_click(), icons_only: adv("IconsOnly", 0) == 1, tips: adv("ShowInfoTip", 1) == 1, status: adv("ShowStatusBar", 1) == 1, full_path: shell::full_path(), type_search: adv("TypeAhead", 0) == 1, start_pc: adv("LaunchTo", 2) == 1, nav_libraries: false, nav_network: true, nav_pc: true, nav_follow: adv("NavPaneExpandToCurrentFolder", 0) == 1, dark: None, col_w: Col::default_widths(), name_set: false, looks: HashMap::new(),
    };
    let mut place = None;
    for l in text.lines() {
        let Some((k, v)) = l.split_once('=') else { continue };
        let on = v == "1";
        match k {
            "nav_pane" => s.nav_pane = on,
            "nav_w" => s.nav_w = v.parse().unwrap_or(s.nav_w),
            "side" => s.side = match v { "details" => Side::Details, "preview" => Side::Preview, _ => Side::None },
            "side_w" => s.side_w = v.parse().unwrap_or(s.side_w),
            "compact" => s.compact = on,
            "hidden" => s.hidden = on,
            "ext" => s.ext = on,
            "fast_index" => s.fast_index = on,
            "protected" => s.superhidden = on,
            "checks" => s.checks = on,
            "one_click" => s.one_click = on,
            "start_pc" => s.start_pc = on,
            "nav_libraries" => s.nav_libraries = on,
            "nav_network" => s.nav_network = on,
            "nav_pc" => s.nav_pc = on,
            "nav_follow" => s.nav_follow = on,
            "name_set" => s.name_set = on,
            "theme" => s.dark = match v { "dark" => Some(true), "light" => Some(false), _ => None },
            "cols" => v.split(',').zip(s.col_w.iter_mut()).for_each(|(a, b)| *b = a.parse::<f32>().unwrap_or(*b).clamp(48.0, 1200.0)),
            "window" => {
                let n: Vec<i32> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                place = n.try_into().ok();
            }
            "look" => {
                if let Some(l) = Look::parse(v)
                    && let Some(path) = v.splitn(5, ',').nth(4)
                {
                    s.looks.insert(path.into(), l);
                }
            }
            _ => {}
        }
    }
    (s, place)
}

pub fn settings_text(s: &Settings, place: [i32; 5]) -> String {
    let b = |v: bool| v as u8;
    let side = match s.side { Side::None => "none", Side::Details => "details", Side::Preview => "preview" };
    let join = |v: Vec<String>| v.join(",");
    let mut t = format!(
        "nav_pane={}\nnav_w={}\nside={side}\nside_w={}\ncompact={}\nhidden={}\next={}\nfast_index={}\ntheme={}\ncols={}\nwindow={}\n",
        b(s.nav_pane), s.nav_w, s.side_w, b(s.compact), b(s.hidden), b(s.ext), b(s.fast_index), match s.dark { Some(true) => "dark", Some(false) => "light", None => "auto" }, join(s.col_w.iter().map(|x| x.to_string()).collect()), join(place.iter().map(|x| x.to_string()).collect())
    );
    for (k, v) in [("protected", s.superhidden), ("checks", s.checks), ("one_click", s.one_click), ("start_pc", s.start_pc), ("nav_libraries", s.nav_libraries), ("nav_network", s.nav_network), ("nav_pc", s.nav_pc), ("nav_follow", s.nav_follow), ("name_set", s.name_set)] {
        t += &format!("{k}={}\n", b(v));
    }
    for (p, l) in &s.looks {
        t += &format!("look={},{p}\n", l.text());
    }
    t
}

fn save(h: HWND) {
    let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    unsafe {
        let _ = GetWindowPlacement(h, &mut p);
    }
    let q = p.rcNormalPosition;
    let text = with(|a| (a.was.clone(), settings_text(&a.set, [q.left, q.top, q.right - q.left, q.bottom - q.top, (p.showCmd == SW_SHOWMAXIMIZED.0 as u32) as i32])));
    if let (Some(f), Some((was, now))) = (settings_path(), text) {
        let _ = std::fs::create_dir_all(f.parent().unwrap());
        // Another window may have saved since this one started.
        let t = merge_settings(&was, &now, &std::fs::read_to_string(&f).unwrap_or_default());
        let new = f.with_extension(format!("{}.tmp", std::process::id()));
        if std::fs::write(&new, t).and_then(|_| std::fs::rename(&new, &f)).is_err() {
            let _ = std::fs::remove_file(&new);
        }
    }
}
/// What is in the file now, with what changed from `was` to `now` put in.
fn merge_settings(was: &str, now: &str, file: &str) -> String {
    // Each folder with its own view has a line of its own.
    fn key(l: &str) -> &str {
        if l.starts_with("look=") { l.splitn(5, ',').nth(4).unwrap_or(l) } else { l.split('=').next().unwrap_or(l) }
    }
    let lines = |t: &str| t.lines().filter(|l| l.contains('=')).map(|l| (key(l).to_string(), l.to_string())).collect::<Vec<_>>();
    let (was, now, file) = (lines(was).into_iter().collect::<HashMap<_, _>>(), lines(now), lines(file));
    let there: HashMap<&String, &String> = file.iter().map(|x| (&x.0, &x.1)).collect();
    let ours: HashSet<&String> = now.iter().map(|x| &x.0).collect();
    let mut out: Vec<&String> = now.iter().filter_map(|(k, l)| match (was.get(k) == Some(l), there.get(k)) {
        (true, Some(t)) => Some(*t),
        // Unchanged here and gone from the file: another window dropped it.
        (true, None) if l.starts_with("look=") && !file.is_empty() => None,
        _ => Some(l),
    }).collect();
    out.extend(file.iter().filter(|(k, _)| !ours.contains(k) && !was.contains_key(k)).map(|x| &x.1));
    out.iter().map(|l| format!("{l}\n")).collect()
}

// -------------------------------------------------------------- start

// ---------------------------------------------------------------- for other programs

/// What the window shows, as `announce` tells it.
pub(crate) struct Seen {
    pub path: String,
    pub title: String,
    pub loading: bool,
    pub focus: Option<i32>,
}
pub(crate) fn seen() -> Option<Seen> {
    with(|a| {
        let t = &a.tabs[a.cur];
        Seen { path: t.loc.path.clone(), title: t.title.clone(), loading: t.loading, focus: (t.focus < t.order.len()).then_some(t.focus as i32) }
    })
}
/// The place on screen, if it is another one.
pub(crate) fn moved_from(was: &str) -> Option<String> {
    with(|a| Some(&a.tabs.get(a.cur)?.loc.path).filter(|p| *p != was).cloned()).flatten()
}
pub(crate) fn items(selected: bool) -> Vec<String> {
    with(|a| {
        let t = &a.tabs[a.cur];
        t.order.iter().map(|&i| i as usize).filter(|&i| !selected || t.sel[i]).map(|i| t.path(i)).collect()
    }).unwrap_or_default()
}
/// Do something to the window from outside, and what follows from it.
fn from_outside(f: impl FnOnce(&mut App)) -> bool {
    let Some(h) = with(|a| {
        f(a);
        a.redraw();
        a.hwnd
    }) else { return false };
    let _ = unsafe { PostMessageW(Some(h), WM_NULL, WPARAM(0), LPARAM(0)) }; // runs what is queued
    true
}
pub(crate) fn browse(path: &str) {
    from_outside(|a| a.go(path));
}
pub(crate) fn history(way: i32) {
    from_outside(|a| a.cmd(match way { -1 => Cmd::Back, 1 => Cmd::Forward, _ => Cmd::Refresh }));
}
/// Select by name, or take the selection away. A folder still being read does it when it is there.
pub(crate) fn choose(names: Vec<String>, on: bool, only: bool) -> bool {
    from_outside(|a| {
        let t = a.tab();
        if t.loading {
            if on {
                match &mut t.pending {
                    Some((v, _)) if !only => v.extend(names),
                    p => *p = Some((names, false)),
                }
            }
            return;
        }
        if only {
            t.clear_sel();
        }
        let want: HashSet<String> = names.iter().map(|n| n.to_lowercase()).collect();
        for p in 0..t.order.len() {
            if want.contains(&t.list.name(t.order[p] as usize).to_lowercase()) {
                t.set(p, on);
                if on {
                    (t.focus, t.anchor) = (p, p);
                }
            }
        }
        a.reveal();
        a.sel_changed();
    })
}

/// Accept what other programs pass to explorer.exe: `/select,C:\\a.txt`,
/// `/e,C:\\folder`, `/root,C:\\folder`. Returns the name to select.
pub(crate) fn explorer_args(a: &mut Vec<String>) -> Option<String> {
    if !a.first()?.starts_with('/') {
        return None;
    }
    // An unquoted path with spaces arrives in pieces.
    let all = a.join(" ");
    a.clear();
    let (mut select, mut path) = (false, String::new());
    for p in all.split(',') {
        match p.trim().to_lowercase().as_str() {
            "/select" => select = true,
            "/e" | "/n" | "/root" | "/separate" | "" => {}
            _ if path.is_empty() => path = p.trim().trim_matches('"').into(),
            _ => path += &format!(",{p}"),
        }
    }
    if path.is_empty() {
        return None;
    }
    if select && let Some((d, n)) = shell::split(&path) {
        a.push(d);
        return Some(n);
    }
    a.push(path);
    None
}

/// A new window stays on its screen, however small that is.
fn fit(h: HWND) {
    unsafe {
        let (mut r, mut m) = (RECT::default(), MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() });
        if GetWindowRect(h, &mut r).is_err() || !GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut m).as_bool() {
            return;
        }
        let k = m.rcWork;
        if r.right <= k.right && r.bottom <= k.bottom {
            return;
        }
        // With a little room around it, as Explorer leaves.
        let (w, t) = ((r.right - r.left).min((k.right - k.left) * 9 / 10), (r.bottom - r.top).min((k.bottom - k.top) * 9 / 10));
        let _ = SetWindowPos(h, None, r.left.min(k.right - w).max(k.left), r.top.min(k.bottom - t).max(k.top), w, t, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

pub fn run(mut start: Vec<String>, timing: bool) -> Result<()> {
    let started = std::time::Instant::now();
    engine::expose_placeholders();
    shell::com_init();
    let text = settings_path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    let (set, mut place) = load_settings(&text);
    let was = settings_text(&set, [0; 5]);
    // A tab dragged out of another window: where to appear, and the tab.
    let mut torn = None;
    if start.first().is_some_and(|a| a == "--tab") && start.len() == 3 {
        torn = start.pop();
        let n: Vec<i32> = start[1].split(',').filter_map(|v| v.parse().ok()).collect();
        if let [x, y, w, h] = n[..] {
            place = Some([x, y, w, h, 0]);
        }
        start.clear();
    }
    // Opened by Windows in Explorer's place; may turn out not to be for us.
    let mut find = None;
    let asked = start.first().is_some_and(|a| a == "--open");
    if start.first().is_some_and(|a| a == "--open") {
        // Asked by a program with administrator rights, which the window must not get.
        if crate::files::raised() && crate::helper::pass_on(start.get(1).map_or("", |s| s)) {
            return Ok(());
        }
        let Some(ask) = crate::handover::opened(start.get(1).map_or("", |s| s)) else { return Ok(()) };
        start = vec![ask.path];
        find = ask.find;
    } else if start.first().is_some_and(|a| a == "--show") {
        start.remove(0);
    }
    let select = explorer_args(&mut start);
    let standing_in = crate::replace::is_on();
    if standing_in {
        // The same button on the taskbar as Explorer's windows, with its menu.
        let _ = unsafe { SetCurrentProcessExplicitAppUserModelID(w!("Microsoft.Windows.Explorer")) };
    }
    unsafe {
        let inst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: inst.into(),
            hIcon: shell::app_icon(false),
            hIconSm: shell::app_icon(true),
            lpszClassName: w!("SwiftExplorer"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("SwiftExplorer"), w!("SwiftExplorer"), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, CW_USEDEFAULT, CW_USEDEFAULT, 1280, 800, None, None, Some(inst.into()), None)?;
        fit(hwnd);
        let step = |s: &str| if timing { println!("  {s}: {:.0} ms", started.elapsed().as_secs_f64() * 1000.0) };
        step("window");
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Tx::new(tx, hwnd);
        let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
        let mut c = RECT::default();
        GetClientRect(hwnd, &mut c)?;
        let mut app = App {
            hwnd, gfx: Some(Gfx::new()?), theme: Theme::new(false, 0), scale, client: (c.right as u32, c.bottom as u32), maximized: false, tabs: vec![], cur: 0, tree: vec![], tree_scroll: 0.0, tree_h: 0.0, set,
            hits: vec![], hover: None, images: HashMap::new(), images_wanted: 0, pool: Pool::new(tx.clone()), content: R::default(), items: r(0.0, 0.0, 800.0, 600.0), bar: None, pan_bar: None, band: None, drag: Drag::None, keys: false,
            can_paste: false, cut: HashSet::new(), drop_on: None, drop_tab: None, addr_open: false, addr_rect: R::default(), renaming: None, left_out: 0, spilled: vec![], facts: Default::default(), press: (0.0, 0.0), recent: vec![], tree_on: None, expand_to: None, open_all: None, renaming_node: None, moved: None, name_rect: None, again: false, rename_soon: None, woke: std::time::Instant::now(), tree_watch: Default::default(), was, side_rect: R::default(), preview: Preview::None, preview_path: String::new(), preview_bmp: None, pages: HashMap::new(), side_scroll: 0.0, preview_token: 0, drive: None, drive_near: None, tx, rx, acts: vec![], edits: [HWND::default(); 4], edit_sel: None,
            font: HFONT::default(), brush: HBRUSH::default(), next_id: 0, typed: String::new(), undo: vec![], redo: vec![], wheel: 0, states_asked: HashSet::new(), started, timing, timed: timing, running: 0, last_op: std::time::Instant::now(), undo_later: false,
            props_want: vec![], props_busy: false, filter_menu: None, filter_after: None, closed: vec![], hidden_net: false, tip: None, status: String::new(), letters: 0, at: (0.0, 0.0),
        };
        step("graphics");
        app.load_theme();
        app.make_edits();
        app.build_tree();
        step("controls");
        let torn = torn.is_some_and(|t| app.take_tab(&t, 0));
        for p in if torn { vec![] } else if start.is_empty() { vec![if app.set.start_pc { THIS_PC } else { HOME }.to_string()] } else { start } {
            app.open_tab(&p, true);
        }
        if select.is_some() {
            app.tab().pending = select.map(|n| (vec![n], false));
        }
        if let Some(q) = find {
            app.set_text(E_FIND, &q);
            app.tab().query = q;
            app.start_search(app.cur);
        }
        APP.set(Some(app));
        step("first load requested");
        let helper: Option<IDropTargetHelper> = CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok();
        let dt: IDropTarget = Drops { hwnd, helper, data: Default::default(), over: Default::default(), rest: Default::default(), effect: std::cell::Cell::new(DROPEFFECT_NONE), right: Default::default() }.into();
        let _ = RegisterDragDrop(hwnd, &dt);
        let mut show = SW_SHOWDEFAULT; // honours the launcher, e.g. "minimised" on a shortcut
        // Not exactly over a window that is there already.
        if let Some([x, y, w, h, 0]) = &mut place && !torn {
            let step = GetSystemMetricsForDpi(SM_CYCAPTION, GetDpiForWindow(hwnd)) + GetSystemMetricsForDpi(SM_CYSIZEFRAME, GetDpiForWindow(hwnd));
            let mut taken = vec![];
            let mut o = HWND::default();
            while let Ok(n) = FindWindowExW(None, Some(o).filter(|o| !o.is_invalid()), w!("SwiftExplorer"), None) {
                o = n;
                let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                if n != hwnd && IsWindowVisible(n).as_bool() && GetWindowPlacement(n, &mut p).is_ok() {
                    taken.push((p.rcNormalPosition.left, p.rcNormalPosition.top));
                }
            }
            let (x0, y0) = (*x, *y);
            while taken.contains(&(*x, *y)) {
                (*x, *y) = (*x + step, *y + step);
            }
            // Back to where the row began once there is no more room.
            let rc = RECT { left: *x, top: *y, right: *x + *w, bottom: *y + *h };
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if (*x, *y) != (x0, y0) && GetMonitorInfoW(MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() && (rc.right > mi.rcWork.right || rc.bottom > mi.rcWork.bottom) {
                (*x, *y) = (mi.rcWork.left + step, mi.rcWork.top + step);
            }
        }
        if let Some([x, y, w, h, max]) = place {
            let rc = RECT { left: x, top: y, right: x + w, bottom: y + h };
            // Ignore a saved place on a monitor that is gone.
            if w > 200 && h > 200 && !MonitorFromRect(&rc, MONITOR_DEFAULTTONULL).is_invalid() {
                let p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, showCmd: SW_HIDE.0 as u32, rcNormalPosition: rc, ..Default::default() };
                let _ = SetWindowPlacement(hwnd, &p);
                if max == 1 {
                    show = SW_SHOWMAXIMIZED;
                }
            }
        }
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
        step("before show");
        let _ = ShowWindow(hwnd, show);
        SetTimer(Some(hwnd), T_LISTEN, 1500, None);
        let _ = UpdateWindow(hwnd);
        step("first frame on screen");
        // Explorer's window comes to the front whoever asked for it.
        if asked && !IsIconic(hwnd).as_bool() && GetForegroundWindow() != hwnd {
            crate::helper::touch();
            let _ = SetForegroundWindow(hwnd);
        }
        if let Some((g, back)) = with(|a| a.gfx.as_ref().map(|g| (g.sibling(), a.theme.bar))).flatten() {
            menu::warm(hwnd, &g, back);
        }
        step("menus ready");
        if standing_in {
            crate::announce::start(hwnd);
        }
        std::thread::spawn(crate::replace::refresh);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            crate::announce::follow();
        }
        crate::announce::stop();
        APP.set(None);
        menu::finish();
        // Copies in progress keep their own windows and are not cut short.
        while crate::files::BUSY.load(std::sync::atomic::Ordering::Relaxed) > 0 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn takes_explorers_arguments() {
        let t = |a: &[&str]| {
            let mut v: Vec<String> = a.iter().map(|s| s.to_string()).collect();
            let s = explorer_args(&mut v);
            (v.join("|"), s)
        };
        assert_eq!(t(&[r"C:\a b"]), (r"C:\a b".into(), None));
        assert_eq!(t(&[r"/select,C:\a b\c, d.txt"]), (r"C:\a b".into(), Some("c, d.txt".into())).clone());
        assert_eq!(t(&["/select,", r"C:\a", "b.txt"]), (r"C:\".into(), Some("a b.txt".into())));
        assert_eq!(t(&[r"/e,/root,D:\x"]), (r"D:\x".into(), None));
        assert_eq!(t(&["/e"]), (String::new(), None));
    }
    #[test]
    fn settings_round_trip() {
        let (mut s, _) = load_settings("");
        s.side = Side::Preview;
        (s.col_w[0], s.name_set) = (333.0, true);
        s.looks.insert("c:\\a, b=c".into(), Look { cols: Some(vec![Col::Name, Col::Prop(columns::at("System.Title")), Col::Size]), view: View::Tiles, sort: SortBy::Prop(3), desc: true, then: Some((SortBy::Size, true)), group: GroupBy::Prop(0) });
        let (t, p) = load_settings(&settings_text(&s, [1, 2, 3, 4, 1]));
        assert_eq!(p, Some([1, 2, 3, 4, 1]));
        assert!(t.side == Side::Preview && t.col_w[0] == 333.0 && t.name_set);
        assert_eq!(t.looks, s.looks);
        // Two windows each keep what the other changed.
        let was = settings_text(&s, [0; 5]);
        let mut other = load_settings(&was).0;
        other.nav_w = 222.0;
        other.looks.insert("d:\\new".into(), Look { cols: None, view: View::List, sort: SortBy::Name, desc: false, then: None, group: GroupBy::None });
        let file = merge_settings(&was, &settings_text(&other, [1; 5]), &was);
        s.compact = !s.compact;
        s.looks.remove("c:\\a, b=c");
        let end = load_settings(&merge_settings(&was, &settings_text(&s, [2; 5]), &file));
        assert!(end.0.nav_w == 222.0 && end.0.compact == s.compact && end.1 == Some([2; 5]));
        assert!(end.0.looks.contains_key("d:\\new") && !end.0.looks.contains_key("c:\\a, b=c"));
        assert_eq!(merge_settings(&was, &was, ""), was);
        let (_, p) = load_settings("window=1,2\nlook=bad\ncols=x,y\n\0garbage");
        assert_eq!(p, None);
    }
}
