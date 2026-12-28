//! Application state, commands and input.
//!
//! The window procedure borrows the app only while changing state. Anything that
//! can run a nested message loop (menus, drags, shell verbs) is queued as an
//! `Act` and run after the borrow ends.
use crate::cloud::{self, CloudState};
use crate::engine::{self, DIR_SIZED, SortBy, wide};
use crate::gfx::{Gfx, R, Theme, r};
use crate::exts::{Host, Req, Target};
use crate::jobs;
use crate::menu::{self, Kind, Menu, Row, Slot, Tool};
use crate::model::*;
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
const T_SEARCH: usize = 1;
const T_PREVIEW: usize = 2;
const T_TYPE: usize = 3;
const E_ADDR: usize = 1;
const E_FIND: usize = 2;
const E_NAME: usize = 3;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cmd {
    NewTab, CloseTab, NewWindow, Back, Forward, Up, Refresh, EndSearch,
    MenuNew, MenuSort, MenuView, MenuMore, MenuCloud, MenuColumns,
    NewFolder, NewText, Cut, Copy, CopyPath, Paste, PasteLink, Rename, Share, Delete, DeleteForever,
    Undo, Redo, SelectAll, SelectNone, Invert, Properties, OpenSel, OpenTab, EmptyBin,
    View(View), Sort(SortBy), Asc, Desc, Group(GroupBy),
    DetailsPane, PreviewPane, NavPane, Compact, Hidden, Extensions, FastIndex, Sizes,
    KeepLocal, FreeSpace, CloudLink, CloudWeb, Terminal, PinHome, Unpin, FullScreen,
    OpenWindow, OpenPlace, RunAs, MakeLink, Zip, Extract, PasteInto, CopyHere, MoveHere, LinkHere,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Hit {
    Tab(usize), TabClose(usize), Min, Max, Close, Address, Crumb(String), CrumbMenu(String), Cmd(Cmd),
    Tree, Node(usize), NodeArrow(usize), TreeEdge, Body, Item(usize), Group(usize), Header, Column(Col), ColumnEdge(Col),
    ScrollBar, Side, SideEdge,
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
    /// Settings file only: force dark or light instead of following Windows.
    pub dark: Option<bool>,
    pub col_w: [f32; 7],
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
    Item { x: f32, y: f32, pos: usize, single: bool },
    Band { x: f32, y: f32, base: Vec<bool> },
    Scroll { grab: f32 },
    Tree,
    Side,
    Column(Col, f32),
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
}

enum M {
    Item(&'static str, Cmd, bool, bool),
    Sep,
    Sub(&'static str, Vec<M>),
}
enum Act {
    Menu(Vec<M>, POINT),
    PathMenu(String, POINT),
    /// A right-click menu. Commands act on `at` when given, else on the selection.
    Context { menu: Menu, target: Target, file: Option<String>, pt: POINT, ext: bool, dir: String, at: Option<String> },
    /// Files dropped with the right button: ask what to do with them.
    Dropped { files: Vec<String>, to: String, pt: POINT },
    Props(Vec<String>),
    Drag(Vec<Pidl>),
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
    pub renaming: Option<usize>,
    pub side_rect: R,
    pub preview: Preview,
    pub preview_path: String,
    pub preview_bmp: Option<ID2D1Bitmap>,
    pub side_scroll: f32,
    preview_token: u64,
    pub drive: Option<crate::drive::Status>,
    drive_want: Arc<AtomicBool>,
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
        let mut l = Look { view: View::Details, sort: SortBy::Name, desc: false, group: GroupBy::None };
        // Defaults from Explorer's own FolderTypes table.
        if path == HOME {
            l = Look { sort: SortBy::Modified, desc: true, ..l }; // recent files, newest first
        } else if path == THIS_PC {
            l.view = View::Tiles;
        } else if is(&FOLDERID_Downloads) {
            l = Look { sort: SortBy::Modified, desc: true, group: GroupBy::Modified, ..l };
        } else if is(&FOLDERID_Pictures) || is(&FOLDERID_Videos) {
            l.view = View::Large;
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
            let _ = SetWindowTextW(self.hwnd, PCWSTR(wide(&t).as_ptr()));
        }
        self.sel_changed();
        self.redraw();
    }

    fn close_tab(&mut self, i: usize) {
        self.tabs[i].cancel.store(true, Relaxed);
        self.tabs[i].watch.store(true, Relaxed);
        if self.tabs.len() == 1 {
            self.acts.push(Act::Close);
            return;
        }
        self.tabs.remove(i);
        let c = if self.cur > i || self.cur == self.tabs.len() { self.cur - 1 } else { self.cur };
        self.switch(c);
    }

    pub fn go(&mut self, path: &str) {
        let loc = Loc::new(&resolve(path));
        let look = self.look_for(&loc.path);
        let t = self.tab();
        if t.loc.path.eq_ignore_ascii_case(&loc.path) && !t.searching {
            let c = self.cur;
            return self.load(c);
        }
        let from = std::mem::replace(&mut t.loc, loc);
        // Going up selects the folder we came out of.
        if t.loc.path.len() < from.path.len() && from.path.to_lowercase().starts_with(&t.loc.path.to_lowercase()) {
            let rest = from.path[t.loc.path.len()..].trim_start_matches('\\');
            t.pending = rest.split('\\').next().map(|n| (vec![n.to_string()], false));
        }
        t.back.push(from);
        t.fwd.clear();
        t.look = look;
        self.arrive();
    }

    fn arrive(&mut self) {
        (self.started, self.timed) = (std::time::Instant::now(), true);
        let t = self.tab();
        t.query.clear();
        t.searching = false;
        t.title = t.loc.title();
        t.scroll = 0.0;
        t.note.clear();
        t.error = None;
        t.sizes = false;
        t.folder_states.clear();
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
    }

    fn travel(&mut self, back: bool) {
        let t = self.tab();
        let Some(l) = (if back { t.back.pop() } else { t.fwd.pop() }) else { return };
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
        t.loading = true;
        if t.searching {
            return self.start_search(i);
        }
        work::load(tx, t.id, t.generation, t.loc.clone(), t.cancel.clone());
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
        t.scroll = 0.0;
        t.arrange(hidden, false);
        t.sel.clear();
        t.sel_count = 0;
        work::search(tx, t.id, t.generation, t.loc.path.clone(), t.query.clone(), hidden, fast, t.cancel.clone());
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
                t.loading = false;
                match result {
                    Ok(l) => {
                        t.error = None;
                        t.loading = l.partial;
                        t.in_sync = l.sync;
                        t.loc.fs = l.fs;
                        t.adopt(l.list, l.virt, hidden, superhidden);
                        if !l.partial {
                            let start = t.pending.take();
                            if l.fs {
                                t.watch.store(true, Relaxed);
                                t.watch = Arc::new(AtomicBool::new(false));
                                work::watch(self.tx.clone(), t.id, t.loc.path.clone(), t.watch.clone());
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
                            }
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
                if let Ok(p) = Pidl::parse(&path) {
                    self.acts.push(Act::Open(vec![p], String::new()));
                }
                if let Some(b) = self.tabs[i].back.pop() {
                    self.tabs[i].loc = b;
                } else if let Some((d, _)) = shell::split(&path) {
                    self.tabs[i].loc = Loc::new(&d);
                }
                if i == self.cur { self.arrive() } else { self.load(i) }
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
                        let sel: Vec<String> = t.selected().into_iter().map(|i| t.list.name(i)).collect();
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
                        let _ = sel; // indices are unchanged, so selection still applies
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
                self.preview = what;
                self.preview_path = path.clone();
                self.acts.push(Act::Preview(host.then_some(path)));
            },
            Msg::Nav { under, items } => self.nav_loaded(&under, items),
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
                for i in 0..self.tabs.len() {
                    if self.tabs[i].loc.path.eq_ignore_ascii_case(&dir) && !names.is_empty() {
                        self.tabs[i].pending = Some((names.clone(), rename && i == self.cur));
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
        let mut add = |label: &str, path: &str, gap: bool, can_open: bool| v.push(Node { label: label.into(), path: path.into(), depth: 0, open: false, can_open, gap });
        add("Home", HOME, false, false);
        let mut gap = true;
        for k in ["OneDriveConsumer", "OneDriveCommercial", "OneDrive"] {
            if let Ok(p) = std::env::var(k)
                && !p.is_empty()
            {
                let label = p.rsplit('\\').next().unwrap_or("OneDrive").to_string();
                add(&label, &p, gap, true);
                gap = false;
            }
        }
        add("This PC", THIS_PC, true, true);
        add("Network", NETWORK, false, false);
        add("Recycle Bin", RECYCLE, false, false);
        let mut seen = HashSet::new();
        v.retain(|n| seen.insert(n.path.to_lowercase()));
        self.tree = v;
        work::nav(self.tx.clone(), "pins".into());
        let i = self.tree.iter().position(|n| n.path == THIS_PC).unwrap();
        self.toggle_node(i);
    }

    fn toggle_node(&mut self, i: usize) {
        let d = self.tree[i].depth;
        if self.tree[i].open {
            let n = self.tree[i + 1..].iter().take_while(|n| n.depth > d).count();
            self.tree.drain(i + 1..i + 1 + n);
            self.tree[i].open = false;
        } else {
            self.tree[i].open = true;
            work::nav(self.tx.clone(), self.tree[i].path.clone());
        }
        self.redraw();
    }

    fn nav_loaded(&mut self, under: &str, items: Vec<work::NavItem>) {
        let node = |i: work::NavItem, depth, can_open| Node { label: i.label, path: i.path, depth, open: false, can_open, gap: false };
        if under == "pins" {
            let mut v: Vec<Node> = items.into_iter().map(|i| node(i, 0, false)).collect();
            if let Some(f) = v.first_mut() {
                f.gap = true;
            }
            self.tree.splice(1..1, v);
            return;
        }
        let Some(i) = self.tree.iter().position(|n| n.open && n.path == under) else { return };
        let d = self.tree[i].depth;
        if self.tree.get(i + 1).is_some_and(|n| n.depth > d) {
            return;
        }
        if items.is_empty() {
            self.tree[i].can_open = false;
        }
        self.tree.splice(i + 1..i + 1, items.into_iter().map(|x| node(x, d + 1, true)));
    }

    // ---------------------------------------------------------- selection helpers

    fn layout(&self) -> Layout {
        layout(&self.tabs[self.cur], self.items.w, self.items.h, self.set.compact)
    }

    fn reveal(&mut self) {
        let l = self.layout();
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
        if self.set.side == Side::Preview {
            unsafe {
                SetTimer(Some(self.hwnd), T_PREVIEW, 180, None);
            }
        }
    }

    fn want_preview(&mut self) {
        self.preview_token += 1;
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
    fn in_drive(&self, p: &str) -> bool {
        self.drive.as_ref().is_some_and(|d| d.covers(p))
    }

    /// Follow SwiftDrive while a synced folder is on screen.
    pub fn watch_drive(&mut self) {
        let on = self.tabs[self.cur].in_sync;
        if on && !self.drive_want.load(Relaxed) {
            // A new flag each time, so that an old follower still going stays stopped.
            self.drive_want = Arc::new(AtomicBool::new(true));
            work::follow_drive(self.tx.clone(), self.drive_want.clone());
        } else if !on {
            self.drive_want.store(false, Relaxed);
        }
    }

    fn sel_paths(&self) -> Vec<String> {
        let t = &self.tabs[self.cur];
        t.selected().into_iter().map(|i| t.path(i)).collect()
    }

    fn sel_pidls(&self) -> Vec<Pidl> {
        let t = &self.tabs[self.cur];
        let s = t.selected();
        if !t.virt.is_empty() {
            return s.into_iter().filter_map(|i| t.virt.get(i).map(|v| v.pidl.clone())).collect();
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

    fn open_items(&mut self, new_tab: bool) {
        let t = &self.tabs[self.cur];
        let sel = t.selected();
        let folder = |i: usize| t.is_folder(i) && !t.path(i).to_lowercase().ends_with(".zip");
        if let [i] = sel[..]
            && (folder(i) || t.virt.get(i).is_some_and(|v| v.folder))
        {
            let p = t.path(i);
            return if new_tab { self.open_tab(&p, false) } else { self.go(&p) };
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
                && let Some(target) = shortcut_folder(&t.path(i))
            {
                return self.go(&target);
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
        self.reveal();
        self.redraw();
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
            Op::Copy { to, .. } | Op::Move { to, .. } => to.clone(),
            _ => self.tabs[self.cur].loc.path.clone(),
        };
        self.begin(op, OpKind::Do, rename, dir);
    }
    fn begin(&mut self, op: Op, kind: OpKind, rename: bool, dir: String) {
        self.running += 1;
        self.last_op = std::time::Instant::now();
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
        v.extend([
            M::Sep, M::Item("Ascending", Cmd::Asc, !look.desc, true), M::Item("Descending", Cmd::Desc, look.desc, true), M::Sep,
            M::Sub("Group by", vec![g("(None)", GroupBy::None), g("Name", GroupBy::Name), g("Date modified", GroupBy::Modified), g("Type", GroupBy::Type), g("Size", GroupBy::Size)]),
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
            ]),
        ]);
        v
    }

    pub fn cmd(&mut self, c: Cmd) {
        let t = &self.tabs[self.cur];
        let (fs, dir, has) = (t.loc.fs && !t.searching, t.loc.path.clone(), t.sel_count > 0);
        let real = t.loc.fs;
        match c {
            Cmd::NewTab => self.open_tab(HOME, true),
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
                self.acts.push(Act::Menu(vec![M::Item("Folder\tCtrl+Shift+N", Cmd::NewFolder, false, fs), M::Item("Text document", Cmd::NewText, false, fs)], p));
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
                let mut m = vec![M::Item("Always keep on this device", Cmd::KeepLocal, false, has), M::Item("Free up space", Cmd::FreeSpace, false, has)];
                if self.in_drive(&self.tabs[self.cur].loc.path) {
                    let one = self.tabs[self.cur].sel_count == 1;
                    m.extend([M::Sep, M::Item("Copy OneDrive link", Cmd::CloudLink, false, one), M::Item("View online", Cmd::CloudWeb, false, one)]);
                }
                self.acts.push(Act::Menu(m, p));
            }
            Cmd::MenuMore => {
                let p = self.below(c);
                let local = real && dir.as_bytes().get(1) == Some(&b':');
                let v = vec![
                    M::Item("Undo\tCtrl+Z", Cmd::Undo, false, !self.undo.is_empty()), M::Item("Redo\tCtrl+Y", Cmd::Redo, false, !self.redo.is_empty()), M::Sep,
                    M::Item("Copy as path\tCtrl+Shift+C", Cmd::CopyPath, false, true), M::Item("Paste shortcut", Cmd::PasteLink, false, self.can_paste && fs), M::Item("Open in Terminal", Cmd::Terminal, false, real),
                    M::Item("Pin to Home", Cmd::PinHome, false, real), M::Sep,
                    M::Item("Select all\tCtrl+A", Cmd::SelectAll, false, true), M::Item("Select none", Cmd::SelectNone, false, has), M::Item("Invert selection", Cmd::Invert, false, true), M::Sep,
                    M::Item("Show folder sizes (administrator)", Cmd::Sizes, self.tabs[self.cur].sizes, local && fs), M::Item("Fast index search (administrator)", Cmd::FastIndex, self.set.fast_index, true), M::Sep,
                    M::Item("New window\tCtrl+N", Cmd::NewWindow, false, true), M::Item("Properties\tAlt+Enter", Cmd::Properties, false, true),
                ];
                self.acts.push(Act::Menu(v, p));
            }
            Cmd::MenuColumns => {}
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
            Cmd::Paste if fs => match shell::clip_files() {
                Some((f, cut)) => {
                    let items: Vec<Pidl> = f.iter().filter_map(|p| Pidl::parse(p).ok()).collect();
                    self.cut.clear();
                    self.operate(if cut { Op::Move { items, to: dir } } else { Op::Copy { items, to: dir } }, false);
                    if cut {
                        unsafe {
                            let _ = OleSetClipboard(None::<&IDataObject>);
                        }
                    }
                }
                None => if let Ok(p) = Pidl::parse(&dir) {
                    self.acts.push(Act::Paste(p, false));
                },
            },
            Cmd::PasteLink if fs => if let Ok(p) = Pidl::parse(&dir) {
                self.acts.push(Act::Paste(p, true));
            },
            Cmd::Rename if has => self.start_rename(),
            Cmd::Share if has => self.verb("Windows.ModernShare"),
            Cmd::Delete | Cmd::DeleteForever if has => {
                let permanent = c == Cmd::DeleteForever || self.tabs[self.cur].loc.path == RECYCLE;
                let items = self.sel_pidls();
                self.operate(Op::Delete { items, permanent }, false);
            }
            // Meant for what is just being done, not for the step before it.
            Cmd::Undo if self.running > 0 && self.last_op.elapsed().as_secs() < 5 => self.undo_later = true,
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
            Cmd::OpenPlace if has => self.sel_paths().into_iter().for_each(|p| if let Some((d, n)) = shell::split(&p) {
                self.open_tab(&d, true);
                self.tab().pending = Some((vec![n], false));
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
            Cmd::Extract if has && real => {
                let p = self.sel_paths();
                self.tab().note = "Extracting…".into();
                work::make(self.tx.clone(), dir, false, move || p.iter().map(|p| crate::info::unzip(p)).collect());
            }
            Cmd::Unpin if has => self.verb("unpinfromhome"),
            Cmd::OpenSel => self.open_items(false),
            Cmd::OpenTab => self.open_items(true),
            Cmd::EmptyBin => self.acts.push(Act::EmptyBin),
            Cmd::View(v) => self.relook(|l| l.view = v),
            Cmd::Sort(s) => self.relook(|l| {
                l.desc = if l.sort == s { !l.desc } else { matches!(s, SortBy::Modified | SortBy::Size | SortBy::Created) };
                l.sort = s;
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
            Cmd::CloudLink | Cmd::CloudWeb => {
                if let [p] = &self.sel_paths()[..] {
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
        if matches!(c, Cmd::SelectAll | Cmd::SelectNone | Cmd::Invert) {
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
            Cmd::PinHome | Cmd::Unpin => if let Ok(d) = pidl {
                self.acts.push(Act::Verb(vec![d], if c == Cmd::PinHome { "pintohome" } else { "unpinfromhome" }));
            },
            Cmd::Copy | Cmd::Cut => if let Ok(d) = pidl {
                self.acts.push(Act::Clip(vec![d], c == Cmd::Cut));
            },
            Cmd::PasteInto => match shell::clip_files() {
                Some((f, cut)) => {
                    let items: Vec<Pidl> = f.iter().filter_map(|p| Pidl::parse(p).ok()).collect();
                    let to = p.to_string();
                    self.cut.clear();
                    self.operate(if cut { Op::Move { items, to } } else { Op::Copy { items, to } }, false);
                }
                None => if let Ok(d) = pidl {
                    self.acts.push(Act::Paste(d, false));
                },
            },
            _ => self.cmd(c),
        }
    }

    fn pinned(&self, p: &str) -> bool {
        self.tree.iter().take_while(|n| n.path != THIS_PC).any(|n| n.depth == 0 && n.path.eq_ignore_ascii_case(p))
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
        let on_disk = path.as_bytes().get(1) == Some(&b':') || path.starts_with("\\\\");
        let drive = path.len() == 3;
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
                v.push(if self.pinned(&path) { item("Unpin from Home", Cmd::Unpin) } else { item("Pin to &Home", Cmd::PinHome) });
                v.push(item("Open in Terminal", Cmd::Terminal));
            }
        }
        let file = (one && !dirs && on_disk && !bin && ext != ".lnk").then(|| path.clone());
        if file.is_some() {
            if matches!(ext.as_str(), ".exe" | ".bat" | ".cmd" | ".msi" | ".msc" | ".cpl") {
                v.push(item("Run as &administrator", Cmd::RunAs));
            } else {
                v.push(Row::new("Open wit&h", Kind::Sub(vec![Row::new("Loading…", Kind::Note)])).glyph("\u{E7AC}").slot(Slot::OpenWith));
            }
        }
        if t.searching || t.loc.path == HOME {
            v.push(item("Open file locat&ion", Cmd::OpenPlace));
        }
        if fs && !drive {
            v.push(Row::sep());
            let packed = |e: &str| matches!(e, ".zip" | ".7z" | ".rar" | ".tar" | ".gz" | ".tgz" | ".bz2" | ".xz" | ".zst" | ".cab" | ".iso");
            if sel.iter().all(|&i| !t.is_folder(i) && packed(&t.list.ext(i))) {
                v.push(item("E&xtract all", Cmd::Extract));
            }
            v.push(item("Compress to &ZIP file", Cmd::Zip).on(!t.searching));
            v.push(item("Create &shortcut", Cmd::MakeLink));
        }
        if on_disk && !bin {
            v.push(item("Copy &as path\tCtrl+Shift+C", Cmd::CopyPath));
        }
        if t.in_sync {
            v.extend([Row::sep(), item("Always &keep on this device", Cmd::KeepLocal), item("&Free up space", Cmd::FreeSpace)]);
            if one && self.in_drive(&t.path(sel[0])) {
                v.extend([item("Copy OneDrive &link", Cmd::CloudLink), item("View onl&ine", Cmd::CloudWeb)]);
            }
        }
        v.extend([Row::sep(), item("P&roperties\tAlt+Enter", Cmd::Properties)]);
        let tools: Vec<Tool> = vec![
            ("\u{E8C6}", "Cut", Cmd::Cut, !drive), ("\u{E8C8}", "Copy", Cmd::Copy, !bin), ("\u{E8AC}", "Rename", Cmd::Rename, !bin),
            ("\u{E72D}", "Share", Cmd::Share, !dirs && on_disk && !bin), ("\u{E74D}", "Delete", Cmd::Delete, !drive),
        ];
        let kind = if bin { "bin".into() } else if !one { "many".into() } else if drive { "drive".into() } else if dirs { "folder".into() } else { ext };
        // Every other command acts on the selection, which is this same folder.
        (Menu { tools, rows: v, host: None, kind }, file, at)
    }

    fn folder_menu(&self, p: &str) -> Menu {
        let on_disk = !p.starts_with("::");
        let item = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c)).glyph(glyph(c));
        let mut v = vec![item("&Open", Cmd::OpenSel).glyph("\u{E838}"), item("Open in new &tab", Cmd::OpenTab), item("Open in new &window", Cmd::OpenWindow)];
        if p == RECYCLE {
            v.extend([Row::sep(), item("&Empty Recycle Bin", Cmd::EmptyBin)]);
        }
        if on_disk {
            v.extend([
                Row::sep(), if self.pinned(p) { item("Unpin from Home", Cmd::Unpin) } else { item("Pin to &Home", Cmd::PinHome) }, item("&Copy", Cmd::Copy), item("&Paste into folder", Cmd::PasteInto).on(self.can_paste),
                item("Copy &as path", Cmd::CopyPath), item("Open in Terminal", Cmd::Terminal), Row::sep(), item("P&roperties", Cmd::Properties),
            ]);
        }
        Menu { rows: v, kind: if p.len() == 3 { "drive".into() } else if on_disk { "node".into() } else { "place".into() }, ..Default::default() }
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
        unsafe {
            let _ = ShowWindow(self.edits[E_ADDR], SW_HIDE);
            let _ = ShowWindow(self.edits[E_NAME], SW_HIDE);
        }
        self.redraw();
    }

    fn start_rename(&mut self) {
        let t = &self.tabs[self.cur];
        let Some(i) = t.at(t.focus).filter(|&i| t.sel[i]).or_else(|| t.selected().first().copied()) else { return };
        let pos = t.order.iter().position(|&k| k as usize == i).unwrap();
        let name = self.display_name(i);
        let dir = t.is_folder(i);
        self.tab().focus = pos;
        self.reveal();
        self.renaming = Some(pos);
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
        let Some(pos) = self.renaming else { return };
        let new = self.get_text(E_NAME).trim().trim_end_matches('.').to_string();
        self.end_edits();
        self.acts.push(Act::Focus(self.hwnd));
        let t = &self.tabs[self.cur];
        let Some(i) = t.at(pos) else { return };
        let shown = self.display_name(i);
        if !new.is_empty() && new != shown {
            if let Some(bad) = new.chars().find(|c| "\\/:*?\"<>|".contains(*c)) {
                self.acts.push(Act::Message(format!("A file name can't contain {bad}\n\nThese characters aren't allowed: \\ / : * ? \" < > |")));
                return;
            }
            let full = t.list.leaf(i);
            let suffix = full[shown.len().min(full.len())..].to_string(); // hidden extension, if any
            let sel = t.selected();
            let items: Vec<(Pidl, String)> = if sel.len() > 1 && t.sel[i] {
                // Several items: "name (1)", "name (2)", each keeping its extension.
                let stem = new.rfind('.').filter(|&p| self.set.ext && p > 0 && !t.is_folder(i)).map_or(new.as_str(), |p| &new[..p]).to_string();
                let paths: Vec<(usize, Pidl)> = sel.iter().copied().zip(self.sel_pidls()).collect();
                paths.into_iter().enumerate().map(|(k, (j, p))| (p, format!("{stem} ({}){}", k + 1, String::from_utf16_lossy(t.list.ext16(j))))).collect()
            } else {
                Pidl::parse(&t.path(i)).ok().or_else(|| t.virt.get(i).map(|v| v.pidl.clone())).map(|p| (p, format!("{new}{suffix}"))).into_iter().collect()
            };
            let one = items.len() == 1;
            self.operate(Op::Rename(items), false);
            if one && then == 0 {
                self.tab().pending = Some((vec![format!("{new}{suffix}")], false));
            }
        } else {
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
        let named = [("this pc", THIS_PC), ("home", HOME), ("recycle bin", RECYCLE), ("network", NETWORK)].into_iter().find(|x| x.0 == l);
        if let Some((_, p)) = named {
            self.go(p);
        } else if e.starts_with("\\\\") || e.starts_with("::") || e.starts_with("shell:") || e.as_bytes().get(1) == Some(&b':') {
            self.go(&e);
        } else if here.fs && std::path::Path::new(&shell::join(&here.path, &e)).exists() {
            self.go(&shell::join(&here.path, &e));
        } else {
            // "cmd", "notepad x.txt" or a web address, run from this folder as Explorer does.
            let (f, a) = e.split_once(' ').unwrap_or((&e, ""));
            shell::run(f, a, if here.fs { &here.path } else { "" }, "open");
        }
    }

    fn edit_event(&mut self, id: usize, key: usize) {
        let k = VIRTUAL_KEY(key as u16);
        match (id, k) {
            (E_ADDR, VK_RETURN) => self.go_typed(),
            (E_ADDR, _) => {
                self.end_edits();
                if k == VK_ESCAPE {
                    self.acts.push(Act::Focus(self.hwnd));
                }
            }
            (E_NAME, VK_ESCAPE) => {
                self.end_edits();
                self.acts.push(Act::Focus(self.hwnd));
                self.load(self.cur);
            }
            (E_NAME, VK_TAB) => self.commit_rename(if down(VK_SHIFT) { -1 } else { 1 }),
            (E_NAME, _) => self.commit_rename(0),
            (E_FIND, VK_ESCAPE) => {
                self.cmd(Cmd::EndSearch);
                self.acts.push(Act::Focus(self.hwnd));
            }
            (E_FIND, VK_RETURN) => {
                self.search_now();
                self.acts.push(Act::Focus(self.hwnd));
            }
            (E_FIND, VK_DOWN | VK_TAB) => self.acts.push(Act::Focus(self.hwnd)),
            _ => {}
        }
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
        if !t.loc.fs {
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
        let Some(h) = self.target(x, y) else { return };
        if self.renaming.is_some() {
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
            Hit::Item(p) => {
                if double {
                    self.drag = Drag::None;
                    return self.open_items(c);
                }
                let was = self.tabs[self.cur].is_sel(p);
                if !was || s || c {
                    self.tab().select(p, c, s);
                    self.sel_changed();
                } else {
                    self.tab().focus = p;
                }
                self.drag = Drag::Item { x, y, pos: p, single: was && !c && !s };
            }
            Hit::Group(g) => {
                let sec = self.tabs[self.cur].groups[g].1;
                let t = self.tab();
                if !c {
                    t.clear_sel();
                }
                (sec.start..sec.start + sec.len).for_each(|p| t.set(p, true));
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
                self.drag = Drag::Band { x: x + if side { sc } else { 0.0 }, y: y + if side { 0.0 } else { sc }, base };
            }
            Hit::ScrollBar => if let Some(b) = &self.bar {
                let p = if b.sideways { x } else { y } - b.start;
                let at = self.tabs[self.cur].scroll / b.max * (b.len - b.thumb);
                let grab = if p >= at && p < at + b.thumb { p - at } else { b.thumb / 2.0 };
                self.drag = Drag::Scroll { grab };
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
                } else if let Ok(d) = Pidl::parse(&p) {
                    self.acts.push(Act::Open(vec![d], base));
                }
            },
            Hit::ColumnEdge(k) => self.drag = Drag::Column(k, x - self.set.col_w[k as usize]),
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
            Drag::Item { pos, single: true, .. } => {
                self.tab().select(pos, false, false);
                self.sel_changed();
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
                Hit::Column(k) => if let Some(s) = k.sort() {
                    self.cmd(Cmd::Sort(s));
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
                    if !p.is_empty() {
                        self.acts.push(Act::Drag(p));
                    } else {
                        self.drag = Drag::None;
                    }
                }
            }
            Drag::Band { .. } => self.band_to(x, y),
            Drag::Tab(_) => self.drag_tab(x, y),
            Drag::Scroll { grab } => if let Some(b) = &self.bar {
                let p = if b.sideways { x } else { y } - b.start - grab;
                let v = (p / (b.len - b.thumb).max(1.0)).clamp(0.0, 1.0) * b.max;
                self.tab().scroll = v;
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
                let (c, w) = (*c, (x - off).clamp(48.0, 1200.0));
                self.set.col_w[c as usize] = w;
                self.redraw();
            }
            _ => {
                let h = self.target(x, y);
                if self.drop_tab.take().is_some() || h != self.hover {
                    self.hover = h;
                    self.redraw();
                }
            }
        }
    }

    fn band_to(&mut self, x: f32, y: f32) {
        let l = self.layout();
        let a = self.items;
        let Drag::Band { x: bx, y: by, base } = &self.drag else { return };
        let (bx, by, base) = (*bx, *by, base.clone());
        let t = &mut self.tabs[self.cur];
        // Pull the list along when dragging past an edge.
        if l.sideways {
            t.scroll = (t.scroll + (x - a.right()).max(0.0) * 0.3 - (a.x - x).max(0.0) * 0.3).clamp(0.0, (l.total - a.w).max(0.0));
        } else {
            t.scroll = (t.scroll + (y - a.bottom()).max(0.0) * 0.3 - (a.y - y).max(0.0) * 0.3).clamp(0.0, (l.total - a.h).max(0.0));
        }
        let (sx, sy) = if l.sideways { (t.scroll, 0.0) } else { (0.0, t.scroll) };
        let (cx, cy) = (x + sx, y + sy);
        let q = r(bx.min(cx), by.min(cy), (cx - bx).abs(), (cy - by).abs());
        let inner = r(q.x - a.x, q.y - a.y, q.w, q.h);
        t.sel = base;
        for p in l.range(inner).into_iter().flatten() {
            let mut c = l.cell(p);
            if t.look.view == View::Details {
                c.w = self.set.col_w[0]; // only the name column catches the band
            }
            if c.inset(4.0, 2.0).hits(&inner) {
                let i = t.order[p] as usize;
                t.sel[i] = !t.sel[i] || !down(VK_CONTROL);
            }
        }
        t.sel_count = t.sel.iter().filter(|s| **s).count();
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
                let pidls = self.sel_pidls();
                if pidls.is_empty() {
                    return;
                }
                let (menu, file, at) = self.item_menu();
                self.acts.push(Act::Context { menu, target: Target::Items(pidls), file, pt, ext, dir, at });
            }
            Some(Hit::Body | Hit::Group(_)) => {
                if !keyboard {
                    self.tab().clear_sel();
                }
                if let Ok(p) = Pidl::parse(&dir) {
                    let menu = self.back_menu();
                    self.acts.push(Act::Context { menu, target: Target::Folder(p), file: None, pt, ext, dir, at: None });
                }
            }
            Some(Hit::Node(i) | Hit::NodeArrow(i)) => {
                if let Ok(p) = Pidl::parse(&self.tree[i].path) {
                    let at = self.tree[i].path.clone();
                    let menu = self.folder_menu(&at);
                    self.acts.push(Act::Context { menu, target: Target::Items(vec![p]), file: None, pt, ext, dir: String::new(), at: Some(at) });
                }
            }
            _ => {}
        }
        self.redraw();
    }

    fn wheel(&mut self, d: i32, x: f32, y: f32) {
        if down(VK_CONTROL) {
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
        let px = d as f32 / 120.0 * 96.0;
        if self.set.side != Side::None && self.side_rect.has(x, y) {
            self.side_scroll = (self.side_scroll - px).max(0.0);
        } else if matches!(self.target(x, y), Some(Hit::Tree | Hit::Node(_) | Hit::NodeArrow(_))) {
            self.tree_scroll -= px;
        } else {
            let t = self.tab();
            t.scroll = (t.scroll - px).max(0.0);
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
        let (c, s, a) = (down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU));
        let ch = k.0 as u8 as char;
        let cmd = match (c, s, a, k) {
            (false, false, true, VK_LEFT) => Cmd::Back,
            (false, false, true, VK_RIGHT) => Cmd::Forward,
            (false, false, true, VK_UP) => Cmd::Up,
            (false, false, true, VK_RETURN) => Cmd::Properties,
            (false, false, false, VK_BACK) => Cmd::Back,
            (false, _, false, VK_F5) => Cmd::Refresh,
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
            VK_F4 | VK_D if a != (k == VK_F4) => {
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

    /// Type to jump, like Explorer: repeat a letter to cycle.
    fn typed_char(&mut self, c: char) {
        if c < ' ' || (c == ' ' && self.typed.is_empty()) || down(VK_CONTROL) {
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
        let here = self.tabs[self.cur].loc.path.to_lowercase();
        let best = self.tree.iter().enumerate().filter(|(_, n)| n.can_open && !n.open && here.starts_with(&n.path.to_lowercase())).max_by_key(|(_, n)| n.path.len()).map(|x| x.0);
        if let Some(i) = best {
            self.toggle_node(i);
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

/// Turn "shell:Downloads" and the like into a real path.
fn resolve(p: &str) -> String {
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

fn glyph(c: Cmd) -> &'static str {
    match c {
        Cmd::OpenTab => "\u{E8A0}", Cmd::OpenWindow | Cmd::NewWindow => "\u{E8A7}", Cmd::OpenPlace => "\u{ED25}", Cmd::RunAs => "\u{E7EF}",
        Cmd::Cut => "\u{E8C6}", Cmd::Copy => "\u{E8C8}", Cmd::Paste | Cmd::PasteInto => "\u{E77F}", Cmd::PasteLink | Cmd::MakeLink => "\u{E71B}", Cmd::CopyPath => "\u{E62F}",
        Cmd::PinHome => "\u{E718}", Cmd::Unpin => "\u{E77A}", Cmd::Terminal => "\u{E756}", Cmd::Zip => "\u{E7B8}", Cmd::Extract => "\u{E8B7}",
        Cmd::KeepLocal => "\u{E73E}", Cmd::FreeSpace => "\u{E753}", Cmd::CloudLink => "\u{E71B}", Cmd::CloudWeb => "\u{E774}", Cmd::Properties => "\u{E90F}", Cmd::Refresh => "\u{E72C}", Cmd::Undo => "\u{E7A7}", Cmd::Redo => "\u{E7A6}",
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
            Act::PathMenu(path, pt) => path_menu(hwnd, &path, pt),
            Act::Context { mut menu, target, file, pt, ext, dir, at } => {
                let Some(tx) = with(|a| a.tx.clone()) else { continue };
                menu.host = Some(Host::start(tx, target, ext, file, dir));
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
                props::open(Some(hwnd), p, g, t, log);
            }
            Act::Drag(p) => {
                note(shell::drag(hwnd, &p).map(|_| ()));
                with(|a| {
                    a.drag = Drag::None;
                    a.drop_on = None;
                });
            }
            Act::Open(p, dir) => p.iter().for_each(|p| note(shell::open(hwnd, p, (!dir.is_empty()).then_some(&dir)))),
            Act::Verb(p, v) => note(shell::invoke_verb(hwnd, &p, v)),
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
    let kids: Vec<(String, String)> = if path.starts_with("::") {
        Pidl::parse(path).and_then(|p| shell::list_virtual(&p)).map(|(l, v)| v.into_iter().enumerate().filter(|(_, v)| v.folder).map(|(i, v)| (l.name(i), v.parse)).collect()).unwrap_or_default()
    } else {
        let Ok(l) = engine::list_dir(path, &AtomicBool::new(false), |_| true) else { return };
        let mut idx: Vec<u32> = (0..l.len() as u32).filter(|&i| l.entries[i as usize].is_dir() && l.entries[i as usize].attrs & engine::ATTR_HIDDEN == 0).collect();
        engine::sort(&l, &mut idx, SortBy::Name, false, &|_| 0, false);
        idx.iter().map(|&i| (l.name(i as usize), shell::join(path, &l.name(i as usize)))).collect()
    };
    let v = kids.into_iter().take(500).map(|(n, p)| Row::new(&n.replace('&', "&&"), Kind::Path(p)).glyph("\u{E8B7}")).collect::<Vec<_>>();
    if let Some(Kind::Path(p)) = popup(hwnd, &mut Menu { rows: if v.is_empty() { vec![Row::new("No folders", Kind::Note)] } else { v }, ..Default::default() }, pt) {
        with(|a| a.go(&p));
    }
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
        if let Some((_, dt)) = &*self.over.borrow() {
            e = allowed;
            if unsafe { dt.DragOver(keys, *pt, &mut e) }.is_err() {
                e = DROPEFFECT_NONE;
            }
        }
        self.effect.set(e);
        unsafe { *eff = e };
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
        self.track(keys, pt, eff);
        let e = self.effect.get();
        let Some(d) = d.as_ref() else { return Ok(()) };
        if let Some(h) = &self.helper {
            unsafe {
                let _ = h.Drop(d, &POINT { x: pt.x, y: pt.y }, e);
            }
        }
        let over = self.over.borrow_mut().take();
        if let Some((to, dt)) = over {
            let files = shell::files_of(d);
            let plain = std::fs::metadata(&to).is_ok_and(|m| m.is_dir());
            if self.right.get() && plain && !files.is_empty() {
                unsafe {
                    let _ = dt.DragLeave();
                    *eff = DROPEFFECT_NONE;
                }
                // Asked once the drag has ended; the source is still waiting now.
                with(|a| a.acts.push(Act::Dropped { files, to, pt: POINT { x: pt.x, y: pt.y } }));
                unsafe {
                    let _ = PostMessageW(Some(self.hwnd), WM_WORK, WPARAM(0), LPARAM(0));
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
            WM_KEYDOWN if matches!(k, VK_RETURN | VK_ESCAPE | VK_TAB) || k == VK_DOWN && id == E_FIND => {
                post(wp.0);
                return LRESULT(0);
            }
            WM_KEYDOWN if k == VK_A && GetKeyState(VK_CONTROL.0 as i32) < 0 => {
                SendMessageW(h, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                return LRESULT(0);
            }
            WM_CHAR if matches!(wp.0, 1 | 9 | 13 | 27) => return LRESULT(0),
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
    let r = handle(h, m, wp, lp);
    if m != WM_NCHITTEST && m != WM_PAINT {
        run_acts(h);
    }
    r.unwrap_or_else(|| unsafe { DefWindowProcW(h, m, wp, lp) })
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
                a.wheel((wp.0 >> 16) as i16 as i32, x, y);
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
                T_PREVIEW => a.want_preview(),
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
                a.can_paste = shell::clip_has_files();
                a.redraw();
            });
            None
        }
        WM_SETFOCUS => zero,
        WM_DEVICECHANGE => {
            with(|a| {
                for i in 0..a.tabs.len() {
                    if a.tabs[i].loc.path == THIS_PC && !a.tabs[i].loading {
                        a.load(i);
                    }
                }
                if let Some(i) = a.tree.iter().position(|n| n.path == THIS_PC && n.open) {
                    a.toggle_node(i);
                    a.toggle_node(i);
                }
            });
            None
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
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            zero
        }
        _ => None,
    }
}

// -------------------------------------------------------------- settings file

fn settings_path() -> Option<std::path::PathBuf> {
    Some(std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("SwiftExplorer").join("settings.txt"))
}

pub fn load_settings(text: &str) -> (Settings, Option<[i32; 5]>) {
    let adv = |n: &str, d: u32| shell::explorer_setting(n).unwrap_or(d);
    let mut s = Settings {
        nav_pane: true, nav_w: 230.0, side: Side::None, side_w: 320.0, compact: adv("UseCompactMode", 0) == 1, hidden: adv("Hidden", 2) == 1, superhidden: adv("ShowSuperHidden", 0) == 1,
        ext: adv("HideFileExt", 1) == 0, fast_index: false, dark: None, col_w: [420.0, 70.0, 260.0, 150.0, 170.0, 100.0, 150.0], looks: HashMap::new(),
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
            "theme" => s.dark = match v { "dark" => Some(true), "light" => Some(false), _ => None },
            "cols" => v.split(',').zip(s.col_w.iter_mut()).for_each(|(a, b)| *b = a.parse::<f32>().unwrap_or(*b).clamp(48.0, 1200.0)),
            "window" => {
                let n: Vec<i32> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                place = n.try_into().ok();
            }
            "look" => {
                if let Some(l) = parse_look(v)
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

/// "view,sort,descending,group", as `settings_text` writes it; more may follow.
fn parse_look(v: &str) -> Option<Look> {
    let p: Vec<&str> = v.splitn(5, ',').collect();
    let [view, sort, desc, group, ..] = p[..] else { return None };
    let view = VIEWS.iter().find(|x| format!("{:?}", x.0) == view)?.0;
    let sort = [SortBy::Name, SortBy::Modified, SortBy::Type, SortBy::Size, SortBy::Created, SortBy::Status].into_iter().find(|x| format!("{x:?}") == sort).unwrap_or(SortBy::Name);
    let group = [GroupBy::None, GroupBy::Name, GroupBy::Modified, GroupBy::Type, GroupBy::Size].into_iter().find(|x| format!("{x:?}") == group).unwrap_or(GroupBy::None);
    Some(Look { view, sort, desc: desc == "true", group })
}

pub fn settings_text(s: &Settings, place: [i32; 5]) -> String {
    let b = |v: bool| v as u8;
    let side = match s.side { Side::None => "none", Side::Details => "details", Side::Preview => "preview" };
    let join = |v: Vec<String>| v.join(",");
    let mut t = format!(
        "nav_pane={}\nnav_w={}\nside={side}\nside_w={}\ncompact={}\nhidden={}\next={}\nfast_index={}\ntheme={}\ncols={}\nwindow={}\n",
        b(s.nav_pane), s.nav_w, s.side_w, b(s.compact), b(s.hidden), b(s.ext), b(s.fast_index), match s.dark { Some(true) => "dark", Some(false) => "light", None => "auto" }, join(s.col_w.iter().map(|x| x.to_string()).collect()), join(place.iter().map(|x| x.to_string()).collect())
    );
    for (p, l) in &s.looks {
        t += &format!("look={:?},{:?},{},{:?},{p}\n", l.view, l.sort, l.desc, l.group);
    }
    t
}

fn save(h: HWND) {
    let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    unsafe {
        let _ = GetWindowPlacement(h, &mut p);
    }
    let q = p.rcNormalPosition;
    let text = with(|a| settings_text(&a.set, [q.left, q.top, q.right - q.left, q.bottom - q.top, (p.showCmd == SW_SHOWMAXIMIZED.0 as u32) as i32]));
    if let (Some(f), Some(t)) = (settings_path(), text) {
        let _ = std::fs::create_dir_all(f.parent().unwrap());
        let _ = std::fs::write(f, t);
    }
}

// -------------------------------------------------------------- start

pub fn run(mut start: Vec<String>, timing: bool) -> Result<()> {
    let started = std::time::Instant::now();
    engine::expose_placeholders();
    shell::com_init();
    let text = settings_path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    let (set, mut place) = load_settings(&text);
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
    unsafe {
        let inst = GetModuleHandleW(None)?;
        let mut icon = SHSTOCKICONINFO { cbSize: size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() };
        let _ = SHGetStockIconInfo(SIID_FOLDEROPEN, SHGSI_ICON, &mut icon);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: inst.into(),
            hIcon: icon.hIcon,
            lpszClassName: w!("SwiftExplorer"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("SwiftExplorer"), w!("SwiftExplorer"), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, CW_USEDEFAULT, CW_USEDEFAULT, 1280, 800, None, None, Some(inst.into()), None)?;
        let step = |s: &str| if timing { println!("  {s}: {:.0} ms", started.elapsed().as_secs_f64() * 1000.0) };
        step("window");
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Tx::new(tx, hwnd);
        let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
        let mut c = RECT::default();
        GetClientRect(hwnd, &mut c)?;
        let mut app = App {
            hwnd, gfx: Some(Gfx::new()?), theme: Theme::new(false, 0), scale, client: (c.right as u32, c.bottom as u32), maximized: false, tabs: vec![], cur: 0, tree: vec![], tree_scroll: 0.0, tree_h: 0.0, set,
            hits: vec![], hover: None, images: HashMap::new(), images_wanted: 0, pool: Pool::new(tx.clone()), content: R::default(), items: r(0.0, 0.0, 800.0, 600.0), bar: None, band: None, drag: Drag::None, keys: false,
            can_paste: false, cut: HashSet::new(), drop_on: None, drop_tab: None, addr_open: false, addr_rect: R::default(), renaming: None, side_rect: R::default(), preview: Preview::None, preview_path: String::new(), preview_bmp: None, side_scroll: 0.0, preview_token: 0, drive: None, drive_want: Default::default(), tx, rx, acts: vec![], edits: [HWND::default(); 4], edit_sel: None,
            font: HFONT::default(), brush: HBRUSH::default(), next_id: 0, typed: String::new(), undo: vec![], redo: vec![], wheel: 0, states_asked: HashSet::new(), started, timing, timed: timing, running: 0, last_op: std::time::Instant::now(), undo_later: false,
        };
        step("graphics");
        app.load_theme();
        app.make_edits();
        app.build_tree();
        step("controls");
        let torn = torn.is_some_and(|t| app.take_tab(&t, 0));
        for p in if torn { vec![] } else if start.is_empty() { vec![HOME.to_string()] } else { start } {
            app.open_tab(&p, true);
        }
        APP.set(Some(app));
        step("first load requested");
        let helper: Option<IDropTargetHelper> = CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok();
        let dt: IDropTarget = Drops { hwnd, helper, data: Default::default(), over: Default::default(), effect: std::cell::Cell::new(DROPEFFECT_NONE), right: Default::default() }.into();
        let _ = RegisterDragDrop(hwnd, &dt);
        let mut show = SW_SHOWDEFAULT; // honours the launcher, e.g. "minimised" on a shortcut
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
        let _ = UpdateWindow(hwnd);
        step("first frame on screen");
        if let Some((g, back)) = with(|a| a.gfx.as_ref().map(|g| (g.sibling(), a.theme.bar))).flatten() {
            menu::warm(hwnd, &g, back);
        }
        step("menus ready");
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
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
    fn settings_round_trip() {
        let (mut s, _) = load_settings("");
        s.side = Side::Preview;
        s.col_w[0] = 333.0;
        s.looks.insert("c:\\a, b=c".into(), Look { view: View::Tiles, sort: SortBy::Size, desc: true, group: GroupBy::Type });
        let (t, p) = load_settings(&settings_text(&s, [1, 2, 3, 4, 1]));
        assert_eq!(p, Some([1, 2, 3, 4, 1]));
        assert!(t.side == Side::Preview && t.col_w[0] == 333.0);
        assert_eq!(t.looks, s.looks);
        let (_, p) = load_settings("window=1,2\nlook=bad\ncols=x,y\n\0garbage");
        assert_eq!(p, None);
    }
}
