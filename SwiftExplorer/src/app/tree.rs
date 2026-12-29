//! The folder tree on the left.
use super::*;

impl App {
    pub(super) fn build_tree(&mut self) {
        let mut v = vec![];
        let mut add = |label: &str, path: &str, gap: bool, can_open: bool| {
            v.push(Node { label: label.into(), path: path.into(), depth: 0, open: false, can_open, gap, pin: false })
        };
        add("Home", HOME, false, false);
        add("Gallery", GALLERY, false, false);
        shell::cloud_roots().iter().for_each(|(l, p)| add(l, p, false, true));
        let mut gap = true;
        let s = &self.set;
        for (l, p, on, open) in [
            ("This PC", THIS_PC, s.nav_pc, true),
            ("Libraries", LIBRARIES, s.nav_libraries, true),
            ("Network", NETWORK, s.nav_network, true),
            ("Linux", LINUX, shell::has_linux(), true),
            ("Recycle Bin", RECYCLE, true, false),
        ] {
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
    pub(super) fn places(&self) -> usize {
        self.tree
            .iter()
            .position(|n| n.path.starts_with("::") && n.path != HOME && n.path != GALLERY)
            .unwrap_or(self.tree.len())
    }
    pub(super) fn toggle_node(&mut self, i: usize) {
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
    pub(super) fn watch_tree(&mut self) {
        let fixed = |p: &str| unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(PCWSTR(wide(&p[..3]).as_ptr())) } == 3;
        let v: Vec<String> = self
            .tree
            .iter()
            .filter(|n| n.open && n.path.as_bytes().get(1) == Some(&b':') && n.path.len() >= 3 && fixed(&n.path))
            .map(|n| n.path.clone())
            .collect();
        if v != self.tree_watch.0 {
            self.tree_watch.1.store(true, Relaxed);
            self.tree_watch = (v.clone(), Default::default());
            if !v.is_empty() {
                work::watch_tree(self.tx.clone(), v, self.tree_watch.1.clone());
            }
        }
    }
    pub(super) fn refresh_drives(&mut self) {
        if self.tree.iter().any(|n| n.path == THIS_PC && n.open) {
            work::nav(self.tx.clone(), THIS_PC.into(), (self.set.hidden, self.set.superhidden));
        }
    }
    pub(super) fn refresh_tree(&mut self) {
        for p in
            self.tree.iter().filter(|n| n.open && !n.path.starts_with("::")).map(|n| n.path.clone()).collect::<Vec<_>>()
        {
            work::nav(self.tx.clone(), p, (self.set.hidden, self.set.superhidden));
        }
    }
    pub(super) fn nav_loaded(&mut self, under: &str, items: Vec<work::NavItem>, more: bool) {
        let node = |i: work::NavItem, depth, can_open| Node {
            label: i.label,
            path: i.path,
            depth,
            open: false,
            can_open,
            gap: false,
            pin: depth == 0,
        };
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
            let v: Vec<Node> = items
                .into_iter()
                .flat_map(|x| match was.remove(&x.path.to_lowercase()) {
                    Some(mut v) => {
                        v[0].label = x.label;
                        v
                    }
                    None => vec![node(x, d + 1, true)],
                })
                .collect();
            self.tree.splice(i + 1..i + 1, v);
            return self.watch_tree();
        }
        if items.is_empty() && !more {
            self.tree[i].can_open = false;
        }
        self.tree.splice(i + 1..i + 1, items.into_iter().map(|x| node(x, d + 1, true)));
    }

    // ---------------------------------------------------------- selection helpers
    /// Change the name of a folder where it stands in the tree.
    pub(super) fn rename_node(&mut self, p: &str) {
        let name = if p.len() == 3 {
            model::label(p).unwrap_or_default()
        } else {
            shell::split(p).map_or(String::new(), |x| x.1)
        };
        self.end_edits();
        self.renaming_node = Some(p.into());
        self.pick_name_box(false);
        self.set_text(E_NAME, &name);
        unsafe {
            let _ = ShowWindow(self.edits[E_NAME], SW_SHOW);
        }
        self.edit_sel = Some((E_NAME, -1));
        self.acts.push(Act::Focus(self.edits[E_NAME]));
        self.redraw();
    }
    pub(super) fn commit_node(&mut self, p: String) {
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
            return self.acts.push(Act::Message(format!(
                "A file name can't contain {bad}\n\nThese characters aren't allowed: \\ / : * ? \" < > |"
            )));
        }
        if let Ok(d) = Pidl::parse(&p) {
            self.moved = Some((p, shell::join(&dir, &new)));
            self.begin(Op::Rename(vec![(d, new)]), OpKind::Rename, false, dir);
        }
    }
    /// Name a drive. Windows lets only administrators do that to fixed ones.
    pub(super) fn name_drive(&mut self, root: String, new: &str, old: &str) {
        if new == old {
            return;
        }
        if let Some(bad) = new.chars().find(|c| "\\/:*?\"<>|".contains(*c)) {
            return self.acts.push(Act::Message(format!(
                "A drive name can't contain {bad}\n\nThese characters aren't allowed: \\ / : * ? \" < > |"
            )));
        }
        let (tx, look, new) = (self.tx.clone(), self.look(), new.to_string());
        std::thread::spawn(move || {
            let done = |tx: &work::Tx, root: &str, error: Option<windows_core::Error>| {
                model::relabelled(root);
                tx.send(Msg::Drives);
                // Refusing the administrator prompt is no error.
                tx.send(Msg::OpDone {
                    done: OpDone { undo: vec![], created: vec![], error: error.filter(|e| e.code() != E_ABORT) },
                    kind: OpKind::Do,
                    rename: false,
                    dir: THIS_PC.into(),
                });
            };
            match crate::info::set_label(&root, &new) {
                Err(e) if e.code() == E_ACCESSDENIED && !crate::files::elevated() => {
                    let d = jobs::Dialog {
                        title: "Administrator permission needed".into(),
                        text: format!("Renaming the drive {} needs the permission of an administrator.", &root[..2]),
                        buttons: vec![("Continue", 1), ("Cancel", 0)],
                        ..Default::default()
                    };
                    jobs::ask(look, d, move |b| {
                        if b == 1 {
                            done(&tx, &root, crate::info::set_label_as_admin(&root, &new).err());
                        }
                    });
                }
                r => done(&tx, &root, r.err()),
            }
        });
    }
    /// Put the keyboard on a folder of the tree, and that on screen.
    pub(super) fn tree_to(&mut self, i: usize) {
        let Some(n) = self.tree.get(i) else { return };
        self.tree_on = Some((i, n.path.clone()));
        self.tree_show(i);
    }
    pub(super) fn tree_show(&mut self, i: usize) {
        let y = 8.0
            + self.tree[..=i.min(self.tree.len() - 1)].iter().map(|n| if n.gap { 44.0 } else { 30.0 }).sum::<f32>()
            - 30.0;
        if y < self.tree_scroll {
            self.tree_scroll = y;
        } else if y + 30.0 > self.tree_scroll + self.tree_h {
            self.tree_scroll = y + 30.0 - self.tree_h;
        }
        self.redraw();
    }
    /// Keys while the keyboard is in the tree. None for those that mean the same everywhere.
    pub(super) fn tree_key(&mut self, k: VIRTUAL_KEY, c: bool, s: bool, a: bool) -> Option<bool> {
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
            (false, _, false, VK_LEFT) => {
                if let Some(up) = self.tree[..i].iter().rposition(|x| x.depth < n.depth) {
                    self.tree_to(up);
                }
            }
            (false, _, false, VK_RIGHT) => {}
            (false, false, false, VK_RETURN | VK_SPACE) => self.go(&p),
            (true, false, false, VK_RETURN) => self.open_tab(&p, false),
            (false, false, false, VK_ESCAPE) => {
                self.tree_on = None;
                self.redraw();
            }
            (false, false, false, VK_F2) => {
                if mine {
                    self.cmd_at(Cmd::Rename, &p);
                }
            }
            (false, _, false, VK_DELETE) | (true, false, false, VK_D) => {
                if can_go {
                    self.cmd_at(Cmd::Delete, &p);
                }
            }
            (true, false, false, VK_X) => {
                if can_go {
                    self.cmd_at(Cmd::Cut, &p);
                }
            }
            (true, false, false, VK_C) => {
                if !p.starts_with("::") {
                    self.cmd_at(Cmd::Copy, &p);
                }
            }
            (true, false, false, VK_V) => {
                if !p.starts_with("::") {
                    self.cmd_at(Cmd::PasteInto, &p);
                }
            }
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
    pub(super) fn expand_here(&mut self) {
        self.expand_to = Some(self.tabs[self.cur].loc.path.to_lowercase());
        self.expand_more("");
    }
    /// The next step on the way there. `loaded` is what has just been opened.
    pub(super) fn expand_more(&mut self, loaded: &str) {
        let Some(to) = self.expand_to.clone() else { return };
        let on_way = |n: &Node| {
            let p = n.path.to_lowercase();
            if p == to {
                return 100_000;
            }
            if to.strip_prefix(p.trim_end_matches('\\')).is_some_and(|r| r.starts_with('\\')) {
                return p.len();
            }
            (n.path == THIS_PC && to.as_bytes().get(1) == Some(&b':') || n.path == NETWORK && to.starts_with("\\\\"))
                as usize
        };
        // Pinned folders are not opened; the place in the tree itself is meant.
        let best = self
            .tree
            .iter()
            .enumerate()
            .filter(|(_, n)| !n.pin)
            .map(|(i, n)| (on_way(n), i))
            .filter(|x| x.0 > 0)
            .max_by_key(|x| x.0);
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
}
