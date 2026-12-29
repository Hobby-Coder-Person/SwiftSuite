//! Application state, commands and input.
//!
//! The window procedure borrows the app only while changing state. Anything that
//! can run a nested message loop (menus, drags, shell verbs) is queued as an
//! `Act` and run after the borrow ends.
use crate::archive;
use crate::cloud::{self, CloudState};
use crate::columns;
use crate::engine::{self, DIR_SIZED, SortBy, wide};
use crate::exts::{Host, Req, Target};
use crate::gfx::{Gfx, R, Theme, r};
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

mod acts;
mod commands;
mod drops;
mod edits;
mod input;
mod menus;
mod navigate;
mod outside;
mod settings;
pub mod tabs;
mod tree;
mod view;

pub use acts::*;
use drops::*;
pub use menus::*;
pub(crate) use outside::*;
pub use settings::*;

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
/// The name box not in use, see [`App::pick_name_box`].
const E_OTHER: usize = 0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cmd {
    NewTab,
    CloseTab,
    NewWindow,
    Back,
    Forward,
    Up,
    Refresh,
    EndSearch,
    MenuNew,
    MenuSort,
    MenuView,
    MenuMore,
    MenuCloud,
    MenuColumns,
    NewFolder,
    NewText,
    Cut,
    Copy,
    CopyPath,
    Paste,
    PasteLink,
    Rename,
    Share,
    Delete,
    DeleteForever,
    Undo,
    Redo,
    SelectAll,
    SelectNone,
    Invert,
    Properties,
    OpenSel,
    OpenTab,
    EmptyBin,
    View(View),
    Sort(SortBy),
    SortThen(SortBy),
    Asc,
    Desc,
    Group(GroupBy),
    DetailsPane,
    PreviewPane,
    NavPane,
    Compact,
    Hidden,
    Extensions,
    FastIndex,
    Sizes,
    KeepLocal,
    FreeSpace,
    CloudLink,
    CloudWeb,
    CloudBin,
    Drive(crate::drive::Ask),
    Terminal,
    PinHome,
    Unpin,
    FullScreen,
    OpenWindow,
    OpenPlace,
    RunAs,
    MakeLink,
    Zip,
    Extract,
    PasteInto,
    CopyHere,
    MoveHere,
    LinkHere,
    /// Show or hide a column; make it, or all of them, as wide as needed.
    Column(Col),
    Fit(Col),
    FitAll,
    UsualColumns,
    /// An entry of `filter_menu`.
    Filter(u16),
    NoFilter,
    CloseOne(usize),
    CloseOthers(usize),
    CloseRight(usize),
    Duplicate(usize),
    Reopen,
    CheckBoxes,
    SingleClick,
    StartPc,
    Protected,
    NavLibraries,
    NavNetwork,
    NavPc,
    NavFollow,
    MapDrive,
    UnmapDrive,
    AddPlace,
    NetSettings,
    NetCentre,
    RemoteDesktop,
    Printers,
    DefaultApp,
    /// Make the selection the background of one screen or of all.
    /// What Windows' own menu of the selection has under this name.
    Verb(&'static str),
    RestoreAll,
    Pack(&'static str),
    Versions,
    /// So many steps through the places seen in this tab.
    Jump(i16),
    LeftOut,
    Typed,
    ForgetTyped,
    CopyAddress,
    EditAddress,
    Fold(usize),
    FoldAll(bool),
    MenuSearch,
    Narrow(&'static str, &'static str),
    InFiles,
    Flat(bool),
    Recent(u8),
    ForgetSearches,
    Favourite,
    Unfavourite,
    ClearHistory,
    Backdrop(Option<u8>),
    LockScreen,
    Fit6(u8),
    BackStop,
    BackPause,
    Backgrounds,
    BackSettings,
    LockSettings,
    WallpaperEngine,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Hit {
    Tab(usize),
    TabClose(usize),
    Min,
    Max,
    Close,
    Address,
    Crumb(String),
    CrumbMenu(String),
    Cmd(Cmd),
    Tree,
    Node(usize),
    NodeArrow(usize),
    TreeEdge,
    Body,
    Item(usize),
    Group(usize),
    GroupArrow(usize),
    Header,
    Column(Col),
    ColumnEdge(Col),
    ColumnFilter(Col),
    Check(usize),
    ScrollBar,
    PanBar,
    Side,
    SideEdge,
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
    Item {
        x: f32,
        y: f32,
        path: String,
        single: bool,
    },
    Band {
        x: f32,
        y: f32,
        base: Vec<bool>,
    },
    Scroll {
        grab: f32,
    },
    Pan {
        grab: f32,
    },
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
    Context {
        menu: Menu,
        target: Target,
        file: Option<String>,
        pt: POINT,
        ext: bool,
        dir: String,
        at: Option<String>,
    },
    /// Files dropped with the right button: ask what to do with them.
    Dropped {
        files: Vec<String>,
        to: String,
        pt: POINT,
    },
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
    /// How deep the folder last right-clicked in the tree is. A pinned folder
    /// is also further down, and only one of the two gets the name box.
    pub node_depth: usize,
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
        if t.virt.is_empty()
            && !t.list.entries[i].is_dir()
            && (!self.set.ext || l.ends_with(".lnk") || l.ends_with(".url"))
            && let Some(p) = n.rfind('.')
            && p > 0
        {
            return n[..p].to_string();
        }
        n
    }

    // ---------------------------------------------------------- navigation
    fn pump(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            self.message(m);
        }
        self.redraw();
        if self.timing && self.timed && !self.tabs[self.cur].loading {
            self.timed = false;
            self.paint();
            println!(
                "{} items ready {:.1} ms",
                self.tabs[self.cur].order.len(),
                self.started.elapsed().as_secs_f64() * 1000.0
            );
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
                t.waiting.clear();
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
            Msg::Waiting { tab, generation, text } => {
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab && t.generation == generation && t.loading) {
                    t.waiting = text;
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
                (0..self.tabs.len())
                    .filter(|&i| self.tabs[i].loc.path == HOME)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .for_each(|i| self.load(i));
            }
            Msg::Unpacked { path, result } => {
                self.tab().note.clear();
                match result {
                    Ok(Some(p)) if p.to_lowercase().ends_with(".zip") => self.go(&p),
                    Ok(Some(p)) => {
                        if let Ok(p) = Pidl::parse(&p) {
                            self.acts.push(Act::Open(vec![p], String::new()));
                        }
                    }
                    Ok(None) => {
                        if let Ok(p) = Pidl::parse(&path) {
                            self.acts.push(Act::Open(vec![p], String::new()));
                        }
                    }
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
                if last
                    && i == self.cur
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
                if let Some(i) =
                    self.tabs.iter().position(|t| t.id == tab && t.loc.path == path && !t.searching && !t.loading)
                {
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
                                l.entries[i].tag =
                                    if cloud::is_cloud_tag(l.entries[i].tag) { l.entries[i].tag } else { DIR_SIZED };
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
            Msg::Preview { token, path, what } => {
                if token == self.preview_token {
                    if path != self.preview_path {
                        self.side_scroll = 0.0;
                    }
                    let host = matches!(what, Preview::Handler);
                    self.preview_bmp = None;
                    self.pages.clear();
                    self.preview = what;
                    self.preview_path = path.clone();
                    self.acts.push(Act::Preview(host.then_some(path)));
                }
            }
            Msg::Page { token, page, image } => {
                if token == self.preview_token
                    && let Some(b) = image.and_then(|i| self.g().bitmap(&i))
                    && let Some(p) = self.pages.get_mut(&page)
                {
                    p.1 = Some(b);
                }
            }
            Msg::Facts(p, v) => {
                if self.facts.0 == p {
                    self.facts.1 = v;
                }
            }
            Msg::Drives => {
                self.reload_all(THIS_PC);
                self.refresh_drives();
            }
            Msg::OpenAll(tab) => {
                self.open_all = Some(tab);
                self.open_items(tab);
                self.open_all = None;
            }
            Msg::TreeChanged(p) => {
                if self.tree.iter().any(|n| n.open && n.path == p) {
                    work::nav(self.tx.clone(), p, (self.set.hidden, self.set.superhidden));
                }
            }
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
                    let extra = if ours.len() > 1 && !ours[ours.len() - 1].contains(':') {
                        format!("\n{}", ours[ours.len() - 1])
                    } else {
                        String::new()
                    };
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
                        if matches!(kind, OpKind::Do | OpKind::Rename) {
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
                let names: Vec<String> = done
                    .created
                    .iter()
                    .filter_map(|p| shell::split(p))
                    .filter(|(d, _)| d.eq_ignore_ascii_case(&dir))
                    .map(|x| x.1)
                    .collect();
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
                        // since picked something else, perhaps to delete it. After a
                        // new name even a click on nothing counts, as that is how
                        // many people finish typing one.
                        let none = kind != OpKind::Rename && self.tabs[i].sel_count == 0;
                        if rename || !self.tabs[i].chosen || none {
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
        if self.facts.0 == p
            || t.is_folder(i)
            || t.zip_here().is_some()
            || p.starts_with("::")
            || t.virt.get(i).is_some_and(|v| !v.is_fs)
        {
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
            return note(
                self,
                if sel.is_empty() { "Select a file or folder to preview." } else { "Select one item to preview." },
            );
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
        if (t.in_sync || s != CloudState::None)
            && let Some((s, text)) =
                self.drive.as_ref().filter(|d| !d.marks.is_empty()).and_then(|d| d.mark(&t.path(i)))
        {
            return (*s, text.clone());
        }
        (s, s.label().into())
    }
    /// Ask Windows to say when drives change.
    fn listen(&mut self) {
        self.letters = unsafe { windows::Win32::Storage::FileSystem::GetLogicalDrives() };
        let how = SHCNRF_ShellLevel | SHCNRF_InterruptLevel | SHCNRF_NewDelivery;
        let drives = SHCNE_DRIVEADD
            | SHCNE_DRIVEREMOVED
            | SHCNE_MEDIAINSERTED
            | SHCNE_MEDIAREMOVED
            | SHCNE_NETSHARE
            | SHCNE_NETUNSHARE
            | SHCNE_RENAMEFOLDER;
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
    fn load_theme(&mut self) {
        self.theme = Theme::new(self.set.dark.unwrap_or_else(shell::dark_mode), shell::accent());
        let d = windows_core::BOOL(self.theme.dark as i32);
        unsafe {
            let _ = DwmSetWindowAttribute(self.hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &d as *const _ as _, 4);
        }
        dark_menus(self.theme.dark);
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
            })
            .flatten()
            .map(|v| LRESULT(v as isize))
            .or(Some(d))
        }
        WM_NCMOUSEMOVE => {
            with(|a| {
                let hh = match wp.0 as u32 {
                    HTMINBUTTON => Some(Hit::Min),
                    HTMAXBUTTON => Some(Hit::Max),
                    HTCLOSE => Some(Hit::Close),
                    _ => None,
                };
                if a.hover != hh {
                    a.hover = hh;
                    a.redraw();
                }
            });
            let mut t = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE | TME_NONCLIENT,
                hwndTrack: h,
                dwHoverTime: 0,
            };
            unsafe {
                let _ = TrackMouseEvent(&mut t);
            }
            None
        }
        WM_NCLBUTTONDOWN if matches!(wp.0 as u32, HTMINBUTTON | HTMAXBUTTON | HTCLOSE) => zero,
        WM_NCLBUTTONUP if matches!(wp.0 as u32, HTMINBUTTON | HTMAXBUTTON | HTCLOSE) => {
            let c = match wp.0 as u32 {
                HTMINBUTTON => SC_MINIMIZE,
                HTCLOSE => SC_CLOSE,
                _ if unsafe { IsZoomed(h) }.as_bool() => SC_RESTORE,
                _ => SC_MAXIMIZE,
            };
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
                let _ = SetWindowPos(
                    h,
                    None,
                    q.left,
                    q.top,
                    q.right - q.left,
                    q.bottom - q.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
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
            let mut t = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: h,
                dwHoverTime: 0,
            };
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
            with(|a| {
                if let Some(c) = char::from_u32(wp.0 as u32) {
                    a.typed_char(c);
                }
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
                T_RENAME => {
                    if let Some(p) = a.rename_soon.take()
                        && a.sel_paths() == [p]
                        && a.drag == Drag::None
                        && unsafe { GetForegroundWindow() } == a.hwnd
                    {
                        a.start_rename();
                        a.pump();
                    }
                }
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

/// A new window stays on its screen, however small that is.
fn fit(h: HWND) {
    unsafe {
        let (mut r, mut m) =
            (RECT::default(), MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() });
        if GetWindowRect(h, &mut r).is_err()
            || !GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut m).as_bool()
        {
            return;
        }
        let k = m.rcWork;
        if r.right <= k.right && r.bottom <= k.bottom {
            return;
        }
        // With a little room around it, as Explorer leaves.
        let (w, t) =
            ((r.right - r.left).min((k.right - k.left) * 9 / 10), (r.bottom - r.top).min((k.bottom - k.top) * 9 / 10));
        let _ = SetWindowPos(
            h,
            None,
            r.left.min(k.right - w).max(k.left),
            r.top.min(k.bottom - t).max(k.top),
            w,
            t,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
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
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("SwiftExplorer"),
            w!("SwiftExplorer"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1280,
            800,
            None,
            None,
            Some(inst.into()),
            None,
        )?;
        fit(hwnd);
        let step = |s: &str| {
            if timing {
                println!("  {s}: {:.0} ms", started.elapsed().as_secs_f64() * 1000.0)
            }
        };
        step("window");
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Tx::new(tx, hwnd);
        let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
        let mut c = RECT::default();
        GetClientRect(hwnd, &mut c)?;
        let mut app = App {
            hwnd,
            gfx: Some(Gfx::new()?),
            theme: Theme::new(false, 0),
            scale,
            client: (c.right as u32, c.bottom as u32),
            maximized: false,
            tabs: vec![],
            cur: 0,
            tree: vec![],
            tree_scroll: 0.0,
            tree_h: 0.0,
            set,
            hits: vec![],
            hover: None,
            images: HashMap::new(),
            images_wanted: 0,
            pool: Pool::new(tx.clone()),
            content: R::default(),
            items: r(0.0, 0.0, 800.0, 600.0),
            bar: None,
            pan_bar: None,
            band: None,
            drag: Drag::None,
            keys: false,
            can_paste: false,
            cut: HashSet::new(),
            drop_on: None,
            drop_tab: None,
            addr_open: false,
            addr_rect: R::default(),
            renaming: None,
            left_out: 0,
            spilled: vec![],
            facts: Default::default(),
            press: (0.0, 0.0),
            recent: vec![],
            tree_on: None,
            expand_to: None,
            open_all: None,
            renaming_node: None,
            node_depth: 0,
            moved: None,
            name_rect: None,
            again: false,
            rename_soon: None,
            woke: std::time::Instant::now(),
            tree_watch: Default::default(),
            was,
            side_rect: R::default(),
            preview: Preview::None,
            preview_path: String::new(),
            preview_bmp: None,
            pages: HashMap::new(),
            side_scroll: 0.0,
            preview_token: 0,
            drive: None,
            drive_near: None,
            tx,
            rx,
            acts: vec![],
            edits: [HWND::default(); 4],
            edit_sel: None,
            font: HFONT::default(),
            brush: HBRUSH::default(),
            next_id: 0,
            typed: String::new(),
            undo: vec![],
            redo: vec![],
            wheel: 0,
            states_asked: HashSet::new(),
            started,
            timing,
            timed: timing,
            running: 0,
            last_op: std::time::Instant::now(),
            undo_later: false,
            props_want: vec![],
            props_busy: false,
            filter_menu: None,
            filter_after: None,
            closed: vec![],
            hidden_net: false,
            tip: None,
            status: String::new(),
            letters: 0,
            at: (0.0, 0.0),
        };
        step("graphics");
        app.load_theme();
        app.make_edits();
        app.build_tree();
        step("controls");
        let torn = torn.is_some_and(|t| app.take_tab(&t, 0));
        for p in if torn {
            vec![]
        } else if start.is_empty() {
            vec![if app.set.start_pc { THIS_PC } else { HOME }.to_string()]
        } else {
            start
        } {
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
        let dt: IDropTarget = Drops::new(hwnd).into();
        let _ = RegisterDragDrop(hwnd, &dt);
        let mut show = SW_SHOWDEFAULT; // honours the launcher, e.g. "minimised" on a shortcut
        // Not exactly over a window that is there already.
        if let Some([x, y, w, h, 0]) = &mut place
            && !torn
        {
            let step = GetSystemMetricsForDpi(SM_CYCAPTION, GetDpiForWindow(hwnd))
                + GetSystemMetricsForDpi(SM_CYSIZEFRAME, GetDpiForWindow(hwnd));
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
            if (*x, *y) != (x0, y0)
                && GetMonitorInfoW(MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool()
                && (rc.right > mi.rcWork.right || rc.bottom > mi.rcWork.bottom)
            {
                (*x, *y) = (mi.rcWork.left + step, mi.rcWork.top + step);
            }
        }
        if let Some([x, y, w, h, max]) = place {
            let rc = RECT { left: x, top: y, right: x + w, bottom: y + h };
            // Ignore a saved place on a monitor that is gone.
            if w > 200 && h > 200 && !MonitorFromRect(&rc, MONITOR_DEFAULTTONULL).is_invalid() {
                let p = WINDOWPLACEMENT {
                    length: size_of::<WINDOWPLACEMENT>() as u32,
                    showCmd: SW_HIDE.0 as u32,
                    rcNormalPosition: rc,
                    ..Default::default()
                };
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
        s.looks.insert(
            "c:\\a, b=c".into(),
            Look {
                cols: Some(vec![Col::Name, Col::Prop(columns::at("System.Title")), Col::Size]),
                view: View::Tiles,
                sort: SortBy::Prop(3),
                desc: true,
                then: Some((SortBy::Size, true)),
                group: GroupBy::Prop(0),
            },
        );
        let (t, p) = load_settings(&settings_text(&s, [1, 2, 3, 4, 1]));
        assert_eq!(p, Some([1, 2, 3, 4, 1]));
        assert!(t.side == Side::Preview && t.col_w[0] == 333.0 && t.name_set);
        assert_eq!(t.looks, s.looks);
        // Two windows each keep what the other changed.
        let was = settings_text(&s, [0; 5]);
        let mut other = load_settings(&was).0;
        other.nav_w = 222.0;
        other.looks.insert(
            "d:\\new".into(),
            Look { cols: None, view: View::List, sort: SortBy::Name, desc: false, then: None, group: GroupBy::None },
        );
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
