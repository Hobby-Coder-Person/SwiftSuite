//! Tabs, folder contents, selection and layout. No drawing and no window calls,
//! so everything here is unit tested.
use crate::cloud::CloudState;
use crate::columns::{self, PROPS, Val};
use crate::engine::{self, Listing, SortBy};
use crate::gfx::{R, r};
use crate::shell::{self, VirtualItem};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub const THIS_PC: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
pub const HOME: &str = "::{679F85CB-0220-4080-B29B-5540CC05AAB6}";
pub const RECYCLE: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";
pub const GALLERY: &str = "::{E88865EA-0E1C-4E20-9AA6-EDCD0212C87C}";
pub const LIBRARIES: &str = "::{031E4825-7B94-4DC3-B131-E946B44C8DD5}";
pub const LINUX: &str = "::{B2B4A4D1-2754-4140-A2EB-9A76D9D7CDC6}";
pub const NETWORK: &str = "::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}";

/// A place: a directory path, or a shell parsing name for anything virtual.
#[derive(Clone, Debug, PartialEq)]
pub struct Loc {
    pub path: String,
    pub fs: bool,
}
impl Loc {
    pub fn new(path: &str) -> Loc {
        let mut p = path.trim().trim_matches('"').replace('/', "\\");
        if p.len() == 2 && p.ends_with(':') {
            p.push('\\');
        }
        if p.len() > 3 && !p.starts_with("::") {
            p = p.trim_end_matches('\\').to_string();
        }
        // No disk access here: the loader finds out what the path really is, so
        // a dead network share can never freeze the window.
        let host_only = p.starts_with(r"\\") && !p[2..].contains('\\');
        let fs = !p.starts_with("::") && !host_only;
        Loc { path: p, fs }
    }
    pub fn title(&self) -> String {
        match self.path.as_str() {
            THIS_PC => "This PC".into(),
            HOME => "Home".into(),
            RECYCLE => "Recycle Bin".into(),
            NETWORK => "Network".into(),
            GALLERY => "Gallery".into(),
            LIBRARIES => "Libraries".into(),
            LINUX => "Linux".into(),
            p if p.starts_with("::") => shell::Pidl::parse(p).ok().and_then(|p| p.name(windows::Win32::UI::Shell::SIGDN_NORMALDISPLAY)).unwrap_or_else(|| p.into()),
            p if p.len() == 3 && p.ends_with(":\\") => drive_label(p),
            p => p.rsplit('\\').next().unwrap_or(p).to_string(),
        }
    }
    pub fn parent(&self) -> Option<Loc> {
        if self.path == THIS_PC || self.path == HOME {
            return None;
        }
        if self.path.starts_with("::") {
            return Some(Loc { path: THIS_PC.into(), fs: false });
        }
        if self.path.len() <= 3 {
            return Some(Loc { path: THIS_PC.into(), fs: false });
        }
        let (d, _) = self.path.rsplit_once('\\')?;
        if d.is_empty() || d == "\\" {
            return Some(Loc { path: NETWORK.into(), fs: false });
        }
        Some(Loc::new(d))
    }
    /// Breadcrumb segments as (label, target).
    pub fn crumbs(&self) -> Vec<(String, String)> {
        if self.path.starts_with("::") {
            return vec![(self.title(), self.path.clone())];
        }
        let unc = self.path.starts_with(r"\\");
        let mut out = vec![if unc { ("Network".into(), NETWORK.into()) } else { ("This PC".to_string(), THIS_PC.to_string()) }];
        let mut acc = String::from(if unc { r"\\" } else { "" });
        for (i, p) in self.path.trim_start_matches('\\').split('\\').filter(|p| !p.is_empty()).enumerate() {
            if i > 0 {
                acc.push('\\');
            }
            acc.push_str(p);
            let drive = i == 0 && !unc;
            let t = if drive { format!("{acc}\\") } else { acc.clone() };
            out.push((if drive { drive_label(&t) } else { p.to_string() }, t));
        }
        out
    }
}

pub fn drive_label(root: &str) -> String {
    use windows::Win32::Storage::FileSystem::GetVolumeInformationW;
    let mut b = [0u16; 64];
    let w = engine::wide(root);
    let ok = unsafe { GetVolumeInformationW(windows_core::PCWSTR(w.as_ptr()), Some(&mut b), None, None, None, None) }.is_ok();
    let n = String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(0)]);
    format!("{} ({})", if ok && !n.is_empty() { n.as_str() } else { "Local Disk" }, root.trim_end_matches('\\'))
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum View {
    ExtraLarge,
    Large,
    Medium,
    Small,
    List,
    Details,
    Tiles,
    Content,
}
/// In Explorer's Ctrl+Shift+1..8 order.
pub const VIEWS: [(View, &str); 8] = [
    (View::ExtraLarge, "Extra large icons"), (View::Large, "Large icons"), (View::Medium, "Medium icons"), (View::Small, "Small icons"),
    (View::List, "List"), (View::Details, "Details"), (View::Tiles, "Tiles"), (View::Content, "Content"),
];
impl View {
    pub fn icon(self) -> f32 {
        match self {
            View::ExtraLarge => 256.0,
            View::Large => 96.0,
            View::Medium | View::Tiles => 48.0,
            View::Content => 32.0,
            _ => 16.0,
        }
    }
    pub fn thumbs(self) -> bool {
        self.icon() >= 32.0
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum GroupBy {
    None,
    Name,
    Modified,
    Type,
    Size,
    Created,
    /// By calendar month, as the Gallery is.
    Month,
    Status,
    Prop(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Col {
    Name,
    Status,
    Folder,
    Modified,
    Type,
    Size,
    Created,
    /// One of `columns::PROPS`.
    Prop(u8),
}
const COLS: [Col; 7] = [Col::Name, Col::Status, Col::Folder, Col::Modified, Col::Type, Col::Size, Col::Created];
impl Col {
    /// Its place in the list of column widths.
    pub fn index(self) -> usize {
        match self {
            Col::Prop(i) => COLS.len() + i as usize,
            c => COLS.iter().position(|x| *x == c).unwrap(),
        }
    }
    pub fn default_widths() -> Vec<f32> {
        [420.0, 70.0, 260.0, 150.0, 170.0, 100.0, 150.0].into_iter().chain(PROPS.iter().map(|p| p.width)).collect()
    }
    /// The name used in the settings file.
    pub fn key(self) -> String {
        match self {
            Col::Prop(i) => PROPS[i as usize].key.into(),
            c => format!("{c:?}"),
        }
    }
    pub fn from_key(k: &str) -> Option<Col> {
        COLS.into_iter().find(|c| c.key() == k).or_else(|| columns::index(k).map(Col::Prop))
    }
    pub fn number(self) -> bool {
        match self {
            Col::Prop(i) => PROPS[i as usize].number,
            c => c == Col::Size,
        }
    }
    pub fn group(self) -> Option<GroupBy> {
        Some(match self {
            Col::Name => GroupBy::Name,
            Col::Status => GroupBy::Status,
            Col::Modified => GroupBy::Modified,
            Col::Type => GroupBy::Type,
            Col::Size => GroupBy::Size,
            Col::Created => GroupBy::Created,
            Col::Prop(i) => GroupBy::Prop(i),
            Col::Folder => return None,
        })
    }
    pub fn title(self) -> &'static str {
        match self {
            Col::Name => "Name",
            Col::Status => "Status",
            Col::Folder => "Folder",
            Col::Modified => "Date modified",
            Col::Type => "Type",
            Col::Size => "Size",
            Col::Created => "Date created",
            Col::Prop(i) => PROPS[i as usize].title,
        }
    }
    pub fn sort(self) -> Option<SortBy> {
        Some(match self {
            Col::Name => SortBy::Name,
            Col::Status => SortBy::Status,
            Col::Modified => SortBy::Modified,
            Col::Type => SortBy::Type,
            Col::Size => SortBy::Size,
            Col::Created => SortBy::Created,
            Col::Prop(i) => SortBy::Prop(i),
            Col::Folder => return None,
        })
    }
    /// Explorer starts dates and sizes with the largest first.
    pub fn starts_desc(self) -> bool {
        matches!(self, Col::Modified | Col::Created) || self.number() || matches!(self, Col::Prop(i) if PROPS[i as usize].key.contains("Date"))
    }
}

/// How a folder is shown; remembered per folder.
#[derive(Clone, PartialEq, Debug)]
pub struct Look {
    /// Chosen columns; None for the usual ones of the place.
    pub cols: Option<Vec<Col>>,
    pub view: View,
    pub sort: SortBy,
    pub desc: bool,
    pub group: GroupBy,
}

impl Look {
    pub fn new(view: View) -> Look {
        Look { cols: None, view, sort: SortBy::Name, desc: false, group: GroupBy::None }
    }
    /// "view:columns,sort,descending,group", for the settings file and for a
    /// tab on its way to another window.
    pub fn text(&self) -> String {
        let cols = self.cols.as_ref().map_or(String::new(), |c| format!(":{}", c.iter().map(|c| c.key()).collect::<Vec<_>>().join("+")));
        let sort = match self.sort { SortBy::Prop(i) => PROPS[i as usize].key.into(), s => format!("{s:?}") };
        let group = match self.group { GroupBy::Prop(i) => PROPS[i as usize].key.into(), g => format!("{g:?}") };
        format!("{:?}{cols},{sort},{},{group}", self.view, self.desc)
    }
    /// More may follow after a comma.
    pub fn parse(v: &str) -> Option<Look> {
        let p: Vec<&str> = v.splitn(5, ',').collect();
        let [view, sort, desc, group, ..] = p[..] else { return None };
        let (view, cols) = view.split_once(':').map_or((view, None), |x| (x.0, Some(x.1)));
        let mut cols: Option<Vec<Col>> = cols.map(|c| c.split('+').filter_map(Col::from_key).collect());
        if let Some(c) = &mut cols
            && c.first() != Some(&Col::Name)
        {
            c.retain(|c| *c != Col::Name);
            c.insert(0, Col::Name);
        }
        let view = VIEWS.iter().find(|x| format!("{:?}", x.0) == view)?.0;
        let sort = [SortBy::Name, SortBy::Modified, SortBy::Type, SortBy::Size, SortBy::Created, SortBy::Status].into_iter().find(|x| format!("{x:?}") == sort).or_else(|| columns::index(sort).map(SortBy::Prop));
        let group = [GroupBy::Name, GroupBy::Modified, GroupBy::Type, GroupBy::Size, GroupBy::Created, GroupBy::Month, GroupBy::Status].into_iter().find(|x| format!("{x:?}") == group).or_else(|| columns::index(group).map(GroupBy::Prop));
        Some(Look { cols, view, sort: sort.unwrap_or(SortBy::Name), desc: desc == "true", group: group.unwrap_or(GroupBy::None) })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Section {
    pub start: usize,
    pub len: usize,
}

pub struct Tab {
    pub id: u64,
    pub loc: Loc,
    pub title: String,
    pub back: Vec<Loc>,
    pub fwd: Vec<Loc>,
    pub list: Arc<Listing>,
    pub virt: Arc<Vec<VirtualItem>>,
    /// The zip file that the list came from.
    pub zip: Option<String>,
    pub types: Vec<u32>,
    pub type_names: Vec<String>,
    /// Visible items, as indices into `list`, in display order.
    pub order: Vec<u32>,
    pub groups: Vec<(String, Section)>,
    pub sel: Vec<bool>,
    pub sel_count: usize,
    pub focus: usize,
    pub anchor: usize,
    pub scroll: f32,
    pub look: Look,
    pub query: String,
    pub searching: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub note: String,
    pub generation: u64,
    pub cancel: Arc<AtomicBool>,
    pub watch: Arc<AtomicBool>,
    pub in_sync: bool,
    pub folder_states: HashMap<String, CloudState>,
    pub sizes: bool,
    /// Names to select, and whether to start renaming, once loaded.
    pub pending: Option<(Vec<String>, bool)>,
    /// How far to scroll once loaded, for a tab from another window.
    pub restore: Option<f32>,
    /// Only show items in these groups, picked from a column's heading.
    pub filter: Option<(GroupBy, HashSet<String>)>,
    /// Values of extra columns by item name, where Windows' folder gave none.
    pub props: HashMap<String, Vec<(u8, Val)>>,
    /// Which names have been asked for.
    pub asked: HashSet<String>,
}

impl Tab {
    pub fn new(id: u64, loc: Loc, look: Look) -> Tab {
        Tab {
            id, title: loc.title(), loc, back: vec![], fwd: vec![], list: Default::default(), virt: Default::default(), zip: None, types: vec![], type_names: vec![], order: vec![], groups: vec![],
            sel: vec![], sel_count: 0, focus: 0, anchor: 0, scroll: 0.0, look, query: String::new(), searching: false, loading: true, error: None, note: String::new(), generation: 0,
            cancel: Default::default(), watch: Default::default(), in_sync: false, folder_states: HashMap::new(), sizes: false, pending: None, restore: None, filter: None, props: HashMap::new(), asked: HashSet::new(),
        }
    }

    pub fn columns(&self) -> Vec<Col> {
        let p = |k| Col::Prop(columns::at(k));
        if let Some(c) = &self.look.cols {
            let mut c = c.clone();
            if self.searching && !c.contains(&Col::Folder) {
                c.insert(1, Col::Folder);
            }
            return c;
        }
        if !self.searching {
            match self.loc.path.as_str() {
                RECYCLE => return vec![Col::Name, p("System.Recycle.DeletedFrom"), p("System.Recycle.DateDeleted"), Col::Size, Col::Type, Col::Modified],
                NETWORK => return vec![Col::Name, p("System.Category"), p("System.Computer.Workgroup"), p("System.NetworkLocation"), p("System.Devices.IpAddress")],
                THIS_PC => return vec![Col::Name, Col::Type, p("System.Capacity"), p("System.FreeSpace")],
                HOME => return vec![Col::Name, Col::Modified, Col::Folder],
                _ => {}
            }
        }
        let mut c = vec![Col::Name];
        if self.in_sync && self.loc.fs {
            c.push(Col::Status);
        }
        if self.searching {
            c.push(Col::Folder);
        }
        c.extend([Col::Modified, Col::Type, Col::Size]);
        c
    }

    /// The extra properties needed for what is shown, sorted and grouped by.
    pub fn wanted(&self) -> Vec<u8> {
        let mut v: Vec<u8> = self.columns().iter().filter_map(|c| if let Col::Prop(i) = c { Some(*i) } else { None }).collect();
        if let SortBy::Prop(i) = self.look.sort {
            v.push(i);
        }
        if let GroupBy::Prop(i) = self.look.group {
            v.push(i);
        }
        if let Some((GroupBy::Prop(i), _)) = self.filter {
            v.push(i);
        }
        v.sort_unstable();
        v.dedup();
        v
    }
    pub fn prop(&self, i: usize, k: u8) -> Option<&Val> {
        let from = |v: &'_ Vec<(u8, Val)>| v.iter().position(|x| x.0 == k);
        if let Some(v) = self.virt.get(i)
            && let Some(n) = from(&v.props)
        {
            return Some(&v.props[n].1);
        }
        let v = self.props.get(&self.list.name(i))?;
        from(v).map(|n| &v[n].1)
    }
    /// The folder an item is in, for lists of items from many places.
    pub fn place(&self, i: usize) -> String {
        match self.virt.get(i) {
            Some(v) if v.is_fs => shell::split(&v.parse).map_or(String::new(), |x| x.0),
            Some(_) => String::new(),
            None => self.list.name(i).rsplit_once('\\').map_or(String::new(), |x| x.0.to_string()),
        }
    }

    /// Entry index at a display position.
    pub fn at(&self, pos: usize) -> Option<usize> {
        self.order.get(pos).map(|&i| i as usize)
    }
    pub fn path(&self, i: usize) -> String {
        match self.virt.get(i) {
            Some(v) => v.parse.clone(),
            // A search of the whole computer gives full paths.
            None if self.loc.path.starts_with("::") => self.list.name(i),
            None => shell::join(&self.loc.path, &self.list.name(i)),
        }
    }
    /// The zip shown here, and the folder in it.
    pub fn zip_here(&self) -> Option<(&str, String)> {
        let z = self.zip.as_deref()?;
        let rest = self.loc.path.strip_prefix(z).filter(|r| r.is_empty() || r.starts_with('\\'))?;
        (!self.searching).then(|| (z, rest.trim_matches('\\').replace('\\', "/")))
    }
    /// Whether things can be put here.
    pub fn writable(&self) -> bool {
        self.loc.fs && !self.searching || self.zip_here().is_some()
    }
    pub fn is_folder(&self, i: usize) -> bool {
        self.virt.get(i).map_or(self.list.entries[i].is_dir(), |v| v.folder)
    }
    pub fn selected(&self) -> Vec<usize> {
        self.order.iter().map(|&i| i as usize).filter(|&i| self.sel[i]).collect()
    }
    pub fn type_of(&self, i: usize) -> &str {
        match self.virt.get(i) {
            Some(v) => &v.type_name,
            None => self.types.get(i).and_then(|&t| self.type_names.get(t as usize)).map_or("", |s| s),
        }
    }
    pub fn cloud(&self, i: usize) -> CloudState {
        let e = &self.list.entries[i];
        if crate::cloud::needs_shell(e.attrs, e.tag) {
            return self.folder_states.get(&self.list.name(i)).copied().unwrap_or(CloudState::None);
        }
        crate::cloud::state(e.attrs, e.tag, self.in_sync)
    }

    pub fn clear_sel(&mut self) {
        self.sel.iter_mut().for_each(|s| *s = false);
        self.sel_count = 0;
    }
    pub fn set(&mut self, pos: usize, on: bool) {
        if let Some(i) = self.at(pos)
            && self.sel[i] != on
        {
            self.sel[i] = on;
            self.sel_count = if on { self.sel_count + 1 } else { self.sel_count - 1 };
        }
    }
    pub fn is_sel(&self, pos: usize) -> bool {
        self.at(pos).is_some_and(|i| self.sel[i])
    }
    pub fn tiles_first(&self) -> bool {
        self.loc.path == HOME && self.look.view == View::Details && self.look.group == GroupBy::None && self.groups.first().is_some_and(|g| g.0 == "Quick access")
    }
    /// Click or arrow onto `pos` with Explorer's modifier rules.
    pub fn select(&mut self, pos: usize, ctrl: bool, shift: bool) {
        if pos >= self.order.len() {
            return;
        }
        if shift {
            if !ctrl {
                self.clear_sel();
            }
            for p in self.anchor.min(pos)..=self.anchor.max(pos).min(self.order.len() - 1) {
                self.set(p, true);
            }
        } else if ctrl {
            self.set(pos, !self.is_sel(pos));
            self.anchor = pos;
        } else {
            self.clear_sel();
            self.set(pos, true);
            self.anchor = pos;
        }
        self.focus = pos;
    }
    pub fn select_all(&mut self) {
        (0..self.order.len()).for_each(|p| self.set(p, true));
    }
    pub fn invert(&mut self) {
        (0..self.order.len()).for_each(|p| self.set(p, !self.is_sel(p)));
    }
    /// Next item starting with `s`, from `from`, wrapping round.
    pub fn find_prefix(&self, s: &str, from: usize) -> Option<usize> {
        let s = s.to_lowercase();
        let n = self.order.len();
        (0..n).map(|k| (from + k) % n).find(|&p| self.list.leaf(self.order[p] as usize).to_lowercase().starts_with(&s))
    }

    /// Replace the contents, keeping selection, focus and scroll by name.
    pub fn adopt(&mut self, list: Listing, virt: Vec<VirtualItem>, hidden: bool, superhidden: bool) {
        let keep: std::collections::HashSet<String> = match &self.pending {
            Some((n, _)) => n.iter().cloned().collect(),
            None => self.selected().into_iter().map(|i| self.list.name(i)).collect(),
        };
        let focus = match &self.pending {
            Some((n, _)) => n.first().cloned(),
            None => self.at(self.focus).map(|i| self.list.name(i)),
        };
        self.list = Arc::new(list);
        self.virt = Arc::new(virt);
        self.arrange(hidden, superhidden);
        self.sel = vec![false; self.list.len()];
        self.sel_count = 0;
        self.focus = 0;
        if !keep.is_empty() || focus.is_some() {
            for p in 0..self.order.len() {
                let n = self.list.name(self.order[p] as usize);
                if keep.contains(&n) {
                    self.set(p, true);
                }
                if focus.as_ref() == Some(&n) {
                    self.focus = p;
                    self.anchor = p;
                }
            }
        }
    }

    /// Recompute filter, order and groups from `list`.
    pub fn arrange(&mut self, hidden: bool, superhidden: bool) {
        let l = self.list.clone();
        self.index_types();
        self.order = (0..l.len() as u32).filter(|&i| {
            let a = l.entries[i as usize].attrs;
            let sys = a & (engine::ATTR_HIDDEN | engine::ATTR_SYSTEM) == engine::ATTR_HIDDEN | engine::ATTR_SYSTEM;
            (hidden || a & engine::ATTR_HIDDEN == 0) && (superhidden || !sys)
        }).collect();
        if let Some((by, want)) = &self.filter {
            let now = now_filetime();
            let keep: Vec<u32> = self.order.iter().copied().filter(|&i| want.contains(&self.bucket(*by, &l, i, now).1)).collect();
            self.order = keep;
        }
        // Rank types by display name so "Type" sorts by what the user reads.
        let mut by_name: Vec<u32> = (0..self.type_names.len() as u32).collect();
        by_name.sort_by_key(|&t| self.type_names[t as usize].to_lowercase());
        let mut rank = vec![0u64; by_name.len()];
        by_name.iter().enumerate().for_each(|(r, &t)| rank[t as usize] = r as u64);
        if let SortBy::Prop(k) = self.look.sort {
            let val = |i: u32| self.prop(i as usize, k).map_or((0, vec![]), |v| {
                let mut s = vec![];
                engine::sort_key(&v.text.encode_utf16().collect::<Vec<_>>(), &mut s);
                (v.num, s)
            });
            let mut v: Vec<((u64, Vec<u8>), u32)> = (0..l.len() as u32).map(|i| (val(i), i)).collect();
            v.sort();
            let mut by_item = vec![0u64; l.len()];
            let mut r = 0;
            for n in 0..v.len() {
                r += (n > 0 && v[n].0 != v[n - 1].0) as u64;
                by_item[v[n].1 as usize] = r;
            }
            engine::sort(&l, &mut self.order, self.look.sort, self.look.desc, &|i| by_item[i], self.in_sync);
        } else {
            let types = &self.types;
            engine::sort(&l, &mut self.order, self.look.sort, self.look.desc, &|i| types.get(i).map_or(0, |&t| rank[t as usize]), self.in_sync);
        }
        self.group(&l);
        if self.loc.path == HOME && self.look.group == GroupBy::None {
            // Pinned folders in their pinned order, then recent files.
            let (mut pins, files): (Vec<u32>, Vec<u32>) = self.order.iter().partition(|&&i| l.entries[i as usize].is_dir());
            pins.sort_unstable();
            let n = pins.len();
            for (name, start, len) in [("Quick access", 0, n), ("Recent", n, files.len())] {
                if len > 0 {
                    self.groups.push((name.into(), Section { start, len }));
                }
            }
            pins.extend(files);
            self.order = pins;
        }
        if self.loc.path == THIS_PC && self.look.group == GroupBy::None && !self.searching {
            let away = |i: u32| self.virt.get(i as usize).is_some_and(|v| v.parse.starts_with(r"\\") || v.parse.len() == 3 && is_remote(&v.parse));
            let drive = |i: u32| self.virt.get(i as usize).is_some_and(|v| !v.is_fs || v.parse.len() == 3);
            let (net, here): (Vec<u32>, Vec<u32>) = self.order.iter().partition(|&&i| away(i));
            let (drives, folders): (Vec<u32>, Vec<u32>) = here.into_iter().partition(|&i| drive(i));
            self.order.clear();
            for (name, v) in [("Folders", folders), ("Devices and drives", drives), ("Network locations", net)] {
                if !v.is_empty() {
                    self.groups.push((name.into(), Section { start: self.order.len(), len: v.len() }));
                    self.order.extend(v);
                }
            }
        }
    }

    fn index_types(&mut self) {
        if !self.virt.is_empty() {
            let mut m: HashMap<&str, u32> = HashMap::new();
            self.type_names.clear();
            let mut t = Vec::new();
            for v in self.virt.iter() {
                let n = m.len() as u32;
                t.push(*m.entry(&v.type_name).or_insert(n));
                if m.len() as u32 > n {
                    self.type_names.push(v.type_name.clone());
                }
            }
            self.types = t;
            return;
        }
        let mut m: HashMap<Vec<u16>, u32> = HashMap::new();
        self.type_names.clear();
        self.types.clear();
        let mut key = Vec::new();
        for i in 0..self.list.len() {
            let dir = self.list.entries[i].is_dir();
            key.clear();
            if dir {
                key.push(0);
            } else {
                key.extend(self.list.ext16(i).iter().map(|&c| if (65..=90).contains(&c) { c + 32 } else { c }));
            }
            let t = match m.get(&key) {
                Some(&t) => t,
                None => {
                    let t = self.type_names.len() as u32;
                    self.type_names.push(shell::type_name(&String::from_utf16_lossy(&key), dir));
                    m.insert(key.clone(), t);
                    t
                }
            };
            self.types.push(t);
        }
    }

    /// The group an item belongs to, with a number to put groups in order.
    pub fn bucket(&self, by: GroupBy, l: &Listing, i: u32, now: i64) -> (u32, String) {
        let e = &l.entries[i as usize];
        let own = |(k, s): (u32, &str)| (k, s.to_string());
        match by {
            GroupBy::Modified => own(date_bucket(e.modified, now)),
            GroupBy::Created => own(date_bucket(e.created, now)),
            GroupBy::Month => month_bucket(e.modified),
            GroupBy::Size => own(size_bucket(e.size, e.is_dir())),
            GroupBy::Status => {
                let s = self.cloud(i as usize);
                (s as u32, if s == CloudState::None { "Unspecified".into() } else { s.label().into() })
            }
            GroupBy::Type => {
                let t = self.types.get(i as usize).copied().unwrap_or(0);
                (0, self.type_names.get(t as usize).cloned().unwrap_or_default())
            }
            GroupBy::Prop(k) => match self.prop(i as usize, k).filter(|v| !v.text.is_empty()) {
                Some(v) if v.num > 0 && PROPS[k as usize].key.contains("Date") => own(date_bucket(v.num as i64, now)),
                Some(v) => (0, v.text.clone()),
                None => (u32::MAX, "Unspecified".into()),
            },
            _ => own(match l.leaf(i as usize).chars().next().unwrap_or(' ').to_uppercase().next().unwrap_or(' ') {
                '0'..='9' => (0, "0 – 9"),
                'A'..='H' => (1, "A – H"),
                'I'..='P' => (2, "I – P"),
                'Q'..='Z' => (3, "Q – Z"),
                _ => (4, "Other"),
            }),
        }
    }

    fn group(&mut self, l: &Listing) {
        self.groups.clear();
        if self.look.group == GroupBy::None || self.order.is_empty() {
            return;
        }
        let now = now_filetime();
        let by = self.look.group;
        // Months run the way the dates do.
        let turn = by == GroupBy::Month && self.look.desc;
        let key = |i: u32| {
            let (k, s) = self.bucket(by, l, i, now);
            (if turn { u32::MAX - k } else { k }, s)
        };
        let mut ks: Vec<((u32, String), u32)> = self.order.iter().map(|&i| (key(i), i)).collect();
        ks.sort_by(|a, b| a.0.cmp(&b.0)); // stable: keeps the column order inside groups
        self.order = ks.iter().map(|k| k.1).collect();
        for (p, (k, _)) in ks.into_iter().enumerate() {
            match self.groups.last_mut() {
                Some((n, s)) if *n == k.1 => s.len += 1,
                _ => self.groups.push((k.1, Section { start: p, len: 1 })),
            }
        }
    }
}

pub fn now_filetime() -> i64 {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    d.as_nanos() as i64 / 100 + 116_444_736_000_000_000
}

fn date_bucket(t: i64, now: i64) -> (u32, &'static str) {
    const DAY: i64 = 864_000_000_000;
    if t <= 0 {
        return (9, "Unspecified");
    }
    // Buckets follow local calendar days.
    let off = local_offset();
    let (d, n) = ((t + off).div_euclid(DAY), (now + off).div_euclid(DAY));
    let week = (n + 1).rem_euclid(7); // 1601-01-01 was a Monday; weeks start on Sunday
    match n - d {
        i64::MIN..=-1 => (0, "Later"),
        0 => (1, "Today"),
        1 => (2, "Yesterday"),
        x if x <= week => (3, "Earlier this week"),
        x if x <= week + 7 => (4, "Last week"),
        x if x <= 31 => (5, "Earlier this month"),
        x if x <= 62 => (6, "Last month"),
        x if x <= 365 => (7, "Earlier this year"),
        _ => (8, "A long time ago"),
    }
}
pub fn local_offset() -> i64 {
    use windows::Win32::System::Time::*;
    let mut z = TIME_ZONE_INFORMATION::default();
    let k = unsafe { GetTimeZoneInformation(&mut z) };
    -(z.Bias + if k == 2 { z.DaylightBias } else { z.StandardBias }) as i64 * 600_000_000
}
fn month_bucket(t: i64) -> (u32, String) {
    const DAY: i64 = 864_000_000_000;
    if t <= 0 {
        return (0, "Unspecified".into());
    }
    let (y, m) = crate::query::month_of((t + local_offset()).div_euclid(DAY));
    const NAMES: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    ((y * 12 + m) as u32, format!("{} {y}", NAMES[m as usize - 1]))
}
fn is_remote(root: &str) -> bool {
    unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(windows_core::PCWSTR(engine::wide(root).as_ptr())) == 4 }
}
fn size_bucket(s: u64, dir: bool) -> (u32, &'static str) {
    const K: u64 = 1024;
    match s {
        _ if dir => (0, "Unspecified"),
        0 => (1, "Empty (0 KB)"),
        s if s <= 16 * K => (2, "Tiny (0 – 16 KB)"),
        s if s <= K * K => (3, "Small (16 KB – 1 MB)"),
        s if s <= 128 * K * K => (4, "Medium (1 – 128 MB)"),
        s if s <= K * K * K => (5, "Large (128 MB – 1 GB)"),
        s if s <= 4 * K * K * K => (6, "Huge (1 – 4 GB)"),
        _ => (7, "Gigantic (> 4 GB)"),
    }
}

/// Where items go on screen. Coordinates are relative to the content origin.
pub struct Layout {
    pub cell_w: f32,
    pub cell_h: f32,
    /// Items per row; for List view, items per column.
    pub across: usize,
    pub sideways: bool,
    pub total: f32,
    pub secs: Vec<Sec>,
}
#[derive(Clone, Debug)]
pub struct Sec {
    pub group: Option<usize>,
    pub s: Section,
    /// Of its first row.
    pub y: f32,
    pub view: View,
    pub w: f32,
    pub h: f32,
    pub across: usize,
}
pub const GROUP_H: f32 = 36.0;

pub fn layout(t: &Tab, w: f32, h: f32, compact: bool) -> Layout {
    let v = t.look.view;
    let row = if compact { 24.0 } else { 32.0 };
    let size = |v| match v {
        View::ExtraLarge => (272.0, 312.0),
        View::Large => (112.0, 148.0),
        View::Medium => (96.0, 98.0),
        View::Small => (240.0, row - 4.0),
        View::List => (280.0, row - 4.0),
        View::Details => (w, row),
        View::Tiles => (270.0, 66.0),
        View::Content => (w, 58.0),
    };
    let (cw, ch) = size(v);
    let n = t.order.len();
    if v == View::List {
        let per = ((h / ch) as usize).max(1);
        return Layout { cell_w: cw, cell_h: ch, across: per, sideways: true, total: n.div_ceil(per) as f32 * cw, secs: vec![Sec { group: None, s: Section { start: 0, len: n }, y: 0.0, view: v, w: cw, h: ch, across: per }] };
    }
    let across = ((w / cw) as usize).max(1);
    let mut y = 0.0;
    let mut secs = Vec::new();
    let mut add = |g: Option<usize>, s: Section| {
        if g.is_some() {
            y += GROUP_H;
        }
        // Home has its folders as tiles above the list of recent files.
        let view = if g == Some(0) && t.tiles_first() { View::Tiles } else { v };
        let (cw, ch) = size(view);
        let across = ((w / cw) as usize).max(1);
        secs.push(Sec { group: g, s, y, view, w: cw, h: ch, across });
        y += s.len.div_ceil(across) as f32 * ch;
    };
    if t.groups.is_empty() {
        add(None, Section { start: 0, len: n });
    } else {
        t.groups.iter().enumerate().for_each(|(i, g)| add(Some(i), g.1));
    }
    Layout { cell_w: cw, cell_h: ch, across, sideways: false, total: y, secs }
}

impl Layout {
    fn sec_of(&self, pos: usize) -> usize {
        self.secs.partition_point(|c| c.s.start <= pos).max(1) - 1
    }
    pub fn view_at(&self, pos: usize) -> View {
        self.secs[self.sec_of(pos)].view
    }
    pub fn cell(&self, pos: usize) -> R {
        if self.sideways {
            return r((pos / self.across) as f32 * self.cell_w, (pos % self.across) as f32 * self.cell_h, self.cell_w, self.cell_h);
        }
        let k = self.sec_of(pos);
        let c = &self.secs[k];
        let p = pos - c.s.start;
        r((p % c.across) as f32 * c.w, c.y + (p / c.across) as f32 * c.h, c.w, c.h)
    }
    /// Positions of cells that may intersect `q`.
    pub fn range(&self, q: R) -> Vec<std::ops::Range<usize>> {
        if self.sideways {
            let n = self.secs[0].s.len;
            let a = (q.x.max(0.0) / self.cell_w) as usize * self.across;
            let b = ((q.right().max(0.0) / self.cell_w) as usize + 1) * self.across;
            return vec![a.min(n)..b.min(n)];
        }
        self.secs.iter().filter_map(|Sec { s, y, h, across, .. }| {
            let rows = s.len.div_ceil(*across);
            let a = (((q.y - y) / h).floor().max(0.0) as usize).min(rows);
            let b = (((q.bottom() - y) / h).ceil().max(0.0) as usize).min(rows);
            (a < b).then(|| s.start + a * across..s.start + (b * across).min(s.len))
        }).collect()
    }
    pub fn hit(&self, x: f32, y: f32) -> Option<usize> {
        self.range(r(x, y, 0.1, 0.1)).into_iter().flatten().find(|&p| self.cell(p).has(x, y))
    }
    /// Arrow-key movement.
    pub fn step(&self, pos: usize, dx: i32, dy: i32) -> usize {
        let n: usize = self.secs.iter().map(|c| c.s.len).sum();
        if n == 0 {
            return 0;
        }
        let lin = |d: i64| (pos as i64 + d).clamp(0, n as i64 - 1) as usize;
        if self.sideways {
            return if dx != 0 { lin(dx as i64 * self.across as i64) } else { lin(dy as i64) };
        }
        let k = self.sec_of(pos);
        let (s, across) = (self.secs[k].s, self.secs[k].across);
        if dx != 0 {
            return if across == 1 { pos } else { lin(dx as i64) };
        }
        let (col, row) = ((pos - s.start) % across, (pos - s.start) / across);
        let last = (s.len - 1) / across;
        if dy > 0 {
            if row < last {
                (s.start + (row + 1) * across + col).min(s.start + s.len - 1)
            } else if let Some(n) = self.secs.get(k + 1) {
                n.s.start + col.min(n.across - 1).min(n.s.len - 1)
            } else {
                pos
            }
        } else if row > 0 {
            s.start + (row - 1) * across + col
        } else if k > 0 {
            let p = &self.secs[k - 1];
            p.s.start + ((p.s.len - 1) / p.across * p.across + col.min(p.across - 1)).min(p.s.len - 1)
        } else {
            pos
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{ATTR_DIR, Entry};

    fn tab(names: &[&str], view: View) -> Tab {
        let look = Look::new(view);
        let mut t = Tab::new(1, Loc { path: "C:\\x".into(), fs: true }, look);
        t.adopt(listing(names), vec![], false, false);
        t
    }
    fn listing(names: &[&str]) -> Listing {
        let mut l = Listing::default();
        for n in names {
            let attrs = if n.starts_with('d') { ATTR_DIR } else if n.starts_with('.') { engine::ATTR_HIDDEN } else { 0x20 };
            l.push(&n.encode_utf16().collect::<Vec<_>>(), Entry { attrs, ..Default::default() });
        }
        l
    }
    fn shown(t: &Tab) -> Vec<String> {
        t.order.iter().map(|&i| t.list.name(i as usize)).collect()
    }

    #[test]
    fn hides_and_orders() {
        let t = tab(&["b10", "b2", ".git", "dir"], View::Details);
        assert_eq!(shown(&t), ["dir", "b2", "b10"]);
    }

    #[test]
    fn selection_rules() {
        let mut t = tab(&["a", "b", "c", "e", "f"], View::Details);
        t.select(1, false, false);
        t.select(3, false, true);
        assert_eq!(t.sel_count, 3);
        t.select(0, true, false);
        assert_eq!(t.sel_count, 4);
        t.select(2, false, false);
        assert_eq!((t.sel_count, t.focus), (1, 2));
        t.invert();
        assert_eq!(t.sel_count, 4);
        assert_eq!(t.find_prefix("E", 0), Some(3));
    }

    #[test]
    fn selection_survives_reload() {
        let mut t = tab(&["a", "b", "c"], View::Details);
        t.select(2, false, false);
        t.adopt(listing(&["0new", "a", "c", "z"]), vec![], false, false);
        assert_eq!((t.sel_count, t.focus, t.is_sel(2)), (1, 2, true));
        t.adopt(listing(&["a"]), vec![], false, false);
        assert_eq!((t.sel_count, t.focus), (0, 0));
    }

    #[test]
    fn layout_round_trips_in_every_view() {
        let names: Vec<String> = (0..57).map(|i| format!("{}{i}", ["a", "d", "x"][i % 3])).collect();
        let refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
        for (v, _) in VIEWS {
            for (g, home) in [(GroupBy::None, false), (GroupBy::Name, false), (GroupBy::None, true)] {
                let mut t = tab(&refs, v);
                t.look.group = g;
                if home {
                    t.loc.path = HOME.into();
                }
                t.arrange(false, false);
                assert_eq!(t.order.len(), 57);
                let l = layout(&t, 900.0, 500.0, false);
                for p in 0..57 {
                    let c = l.cell(p);
                    assert_eq!(l.hit(c.x + c.w / 2.0, c.y + c.h / 2.0), Some(p), "{v:?} {g:?}");
                }
                // Walking down reaches the end, walking up comes back.
                let mut p = 0;
                (0..200).for_each(|_| p = l.step(p, 0, 1));
                assert!(p >= 57 - l.across, "{v:?}");
                (0..200).for_each(|_| p = l.step(p, 0, -1));
                assert!(p < l.across);
            }
        }
        let empty = layout(&tab(&[], View::Large), 500.0, 500.0, false);
        assert_eq!((empty.hit(5.0, 5.0), empty.step(0, 0, 1)), (None, 0));
    }

    #[test]
    fn paths() {
        let c = |p: &str| Loc { path: p.into(), fs: true };
        assert_eq!(Loc::new("C:").path, "C:\\");
        assert_eq!(Loc::new("\"C:/Windows/\"").path, "C:\\Windows");
        assert_eq!(c("C:\\Windows").parent().unwrap().path, "C:\\");
        assert_eq!(c("C:\\").parent().unwrap().path, THIS_PC);
        assert!(c(THIS_PC).parent().is_none());
        let k = c("C:\\a\\b").crumbs();
        assert_eq!(k.iter().map(|k| k.1.as_str()).collect::<Vec<_>>(), [THIS_PC, "C:\\", "C:\\a", "C:\\a\\b"]);
        let k = c(r"\\srv\share\x").crumbs();
        assert_eq!(k.last().unwrap().1, r"\\srv\share\x");
    }

    #[test]
    fn date_groups() {
        let day = 864_000_000_000;
        let now = now_filetime();
        assert_eq!(date_bucket(now, now).1, "Today");
        assert_eq!(date_bucket(now - day, now).1, "Yesterday");
        assert_eq!(date_bucket(now + 2 * day, now).1, "Later");
        assert_eq!(date_bucket(now - 800 * day, now).1, "A long time ago");
        assert_eq!(date_bucket(0, now).1, "Unspecified");
    }
}
