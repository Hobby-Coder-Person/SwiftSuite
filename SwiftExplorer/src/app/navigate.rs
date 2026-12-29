//! Tabs, places, the address bar and searching.
use super::*;

impl App {
    pub(super) fn look_for(&self, path: &str) -> Look {
        if let Some(l) = self.set.looks.get(&path.to_lowercase()) {
            return l.clone();
        }
        let is = |id: &windows_core::GUID| shell::known_folder(id).is_some_and(|k| k.eq_ignore_ascii_case(path));
        let low = path.to_lowercase();
        let under = |id: &windows_core::GUID| {
            shell::known_folder(id).is_some_and(|k| {
                let k = k.to_lowercase();
                low == k || low.starts_with(&format!("{k}\\"))
            })
        };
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
            l.cols = Some(vec![
                Col::Name,
                p("System.Music.TrackNumber"),
                p("System.Title"),
                p("System.Music.Artist"),
                p("System.Music.AlbumTitle"),
            ]);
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
    pub(super) fn switch(&mut self, i: usize) {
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
    pub(super) fn close_tab(&mut self, i: usize) {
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
    pub(super) fn leave(&mut self, drives: &[String]) {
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
    pub(super) fn arrive(&mut self) {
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
        t.renamed.clear();
        t.waiting.clear();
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
    pub(super) fn jump(&mut self, n: i16) {
        let t = self.tab();
        t.keep_place();
        for _ in 1..n.unsigned_abs() {
            let (from, to) = if n < 0 { (&mut t.back, &mut t.fwd) } else { (&mut t.fwd, &mut t.back) };
            let Some(l) = from.pop() else { break };
            to.push(std::mem::replace(&mut t.loc, l));
        }
        self.travel(n < 0);
    }
    pub(super) fn travel(&mut self, back: bool) {
        let t = self.tab();
        let Some(l) = (if back { t.back.pop() } else { t.fwd.pop() }) else { return };
        t.keep_place();
        if let Some((scroll, name)) = t.places.get(&l.path.to_lowercase()).cloned() {
            t.restore = Some(scroll);
            t.pending = name.map(|n| (vec![n], false));
        }
        let from = std::mem::replace(&mut t.loc, l);
        if back {
            t.fwd.push(from)
        } else {
            t.back.push(from)
        }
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
    pub(super) fn start_search(&mut self, i: usize) {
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
        t.renamed.clear();
        t.waiting.clear();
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
    pub(super) fn reload_all(&mut self, path: &str) {
        for i in 0..self.tabs.len() {
            if self.tabs[i].loc.path == path && !self.tabs[i].loading {
                self.load(i);
            }
        }
    }
    pub(super) fn open_address(&mut self) {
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
    pub(super) fn go_typed(&mut self) {
        let s = self.get_text(E_ADDR).trim().to_string();
        self.end_edits();
        self.acts.push(Act::Focus(self.hwnd));
        if s.is_empty() {
            return;
        }
        let e = expand_env(&s);
        let here = self.tabs[self.cur].loc.clone();
        let l = e.to_lowercase();
        let named = [
            ("this pc", THIS_PC),
            ("home", HOME),
            ("recycle bin", RECYCLE),
            ("network", NETWORK),
            ("gallery", GALLERY),
            ("backgrounds", BACKGROUNDS),
            ("libraries", LIBRARIES),
            ("linux", LINUX),
        ]
        .into_iter()
        .find(|x| x.0 == l);
        // The user's own folders by name, wherever they are.
        let mine = [
            ("desktop", "Desktop"),
            ("documents", "Personal"),
            ("downloads", "Downloads"),
            ("music", "My Music"),
            ("pictures", "My Pictures"),
            ("videos", "My Video"),
            ("onedrive", "OneDrive"),
            ("favorites", "Favorites"),
            ("fonts", "Fonts"),
        ]
        .into_iter()
        .find(|x| x.0 == l);
        let mine = mine
            .filter(|_| !(here.fs && there(&shell::join(&here.path, &e), |_| true)))
            .map(|x| resolve(&format!("shell:{}", x.1)))
            .filter(|p| !p.starts_with("shell:"));
        shell::set_typed(Some(&s));
        if l == "control panel" {
            shell::run("control.exe", "", "", "open");
        } else if let Some(p) = mine {
            self.go(&p);
        } else if let Some((_, p)) = named {
            self.go(p);
        } else if e.starts_with("\\\\")
            || e.starts_with("::")
            || e.starts_with("shell:")
            || e.as_bytes().get(1) == Some(&b':')
        {
            self.go(&e);
        } else if here.fs && there(&shell::join(&here.path, &e), |_| true) {
            self.go(&shell::join(&here.path, &e));
        } else {
            // "cmd", "notepad x.txt" or a web address, run from this folder as Explorer does.
            let (f, a) = e.split_once(' ').unwrap_or((&e, ""));
            if !shell::started(f, a, if here.fs { &here.path } else { "" }, "open") {
                self.acts.push(Act::Message(format!(
                    "Windows can't find \u{2018}{e}\u{2019}\n\nCheck the spelling and try again."
                )));
            }
        }
    }
    pub(super) fn set_query(&mut self, q: &str) {
        self.set_text(E_FIND, q);
        self.search_now();
    }
    /// What Explorer has under "Search options".
    pub(super) fn search_rows(&self) -> Vec<Row> {
        let (t, q) = (&self.tabs[self.cur], self.get_text(E_FIND));
        let row = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c));
        let tick = |mut r: Row, on: bool| {
            r.checked = on;
            r
        };
        let group = |l: &str, k: &'static str, v: &[(&str, &'static str)]| {
            Row::new(
                l,
                Kind::Sub(
                    v.iter().map(|&(l, v)| tick(row(l, Cmd::Narrow(k, v)), crate::query::has(&q, k, v))).collect(),
                ),
            )
        };
        let mut v = vec![
            tick(row("&All subfolders", Cmd::Flat(false)), !t.flat),
            tick(row("&Current folder", Cmd::Flat(true)).on(t.loc.fs), t.flat),
            Row::sep(),
            group(
                "&Date modified",
                "date",
                &[
                    ("Today", "today"),
                    ("Yesterday", "yesterday"),
                    ("This week", "this week"),
                    ("Last week", "last week"),
                    ("This month", "this month"),
                    ("Last month", "last month"),
                    ("This year", "this year"),
                    ("Last year", "last year"),
                ],
            ),
            group(
                "&Kind",
                "kind",
                &[
                    ("Folder", "folder"),
                    ("Document", "document"),
                    ("Picture", "picture"),
                    ("Video", "video"),
                    ("Music", "music"),
                    ("Program", "program"),
                    ("Archive", "archive"),
                    ("Link", "link"),
                ],
            ),
            group(
                "&Size",
                "size",
                &[
                    ("Empty (0 KB)", "empty"),
                    ("Tiny (0 - 16 KB)", "tiny"),
                    ("Small (16 KB - 1 MB)", "small"),
                    ("Medium (1 - 128 MB)", "medium"),
                    ("Large (128 MB - 1 GB)", "large"),
                    ("Huge (1 - 4 GB)", "huge"),
                    ("Gigantic (> 4 GB)", "gigantic"),
                ],
            ),
            Row::sep(),
            tick(row("&File contents", Cmd::InFiles), q.contains("content:")),
            Row::sep(),
        ];
        let old = self.recent_rows();
        v.push(Row::new("&Recent searches", Kind::Sub(old.clone())).on(!old.is_empty()));
        v.push(row("C&lear search history", Cmd::ForgetSearches).on(!old.is_empty()));
        v
    }
    pub(super) fn recent_rows(&self) -> Vec<Row> {
        self.recent
            .iter()
            .enumerate()
            .map(|(i, s)| Row::new(&s.replace('&', "&&"), Kind::Cmd(Cmd::Recent(i as u8))))
            .collect()
    }
    pub(super) fn search_now(&mut self) {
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
}
