//! Mouse and keyboard.
use super::*;

impl App {
    pub(super) fn target(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.iter().rev().find(|(q, _)| q.has(x, y)).map(|h| h.1.clone())
    }
    /// Folder a drop at this point would land in.
    pub(super) fn drop_target(&self, x: f32, y: f32) -> Option<String> {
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
    pub(super) fn mouse_down(&mut self, x: f32, y: f32, double: bool) {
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
                self.again = was
                    && !c
                    && !s
                    && !double
                    && self.tabs[self.cur].sel_count == 1
                    && self.woke.elapsed().as_millis() > 400
                    && self.name_rect.is_some_and(|(q, r)| q == p && r.has(x, y));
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
                    self.tab().chosen = true;
                    self.sel_changed();
                }
                let base = self.tab().sel.clone();
                // Band coordinates are in content space so scrolling keeps the anchor.
                let sc = self.tab().scroll;
                let side = self.tabs[self.cur].look.view == View::List;
                self.drag = Drag::Band {
                    x: x + if side { sc } else { self.tab().pan },
                    y: y + if side { 0.0 } else { sc },
                    base,
                };
            }
            Hit::ScrollBar => {
                if let Some(b) = &self.bar {
                    let p = if b.sideways { x } else { y } - b.start;
                    let at = self.tabs[self.cur].scroll / b.max * (b.len - b.thumb);
                    let grab = if p >= at && p < at + b.thumb { p - at } else { b.thumb / 2.0 };
                    self.drag = Drag::Scroll { grab };
                    self.mouse_move(x, y);
                }
            }
            Hit::PanBar => {
                if let Some(b) = &self.pan_bar {
                    let p = x - b.start;
                    let at = self.tabs[self.cur].pan / b.max * (b.len - b.thumb);
                    let grab = if p >= at && p < at + b.thumb { p - at } else { b.thumb / 2.0 };
                    self.drag = Drag::Pan { grab };
                    self.mouse_move(x, y);
                }
            }
            Hit::TreeEdge => self.drag = Drag::Tree,
            Hit::SideEdge => self.drag = Drag::Side,
            Hit::Child(i) if double => {
                if let Preview::Folder { items, .. } = &self.preview
                    && let Some(c) = items.get(i)
                {
                    let (p, dir, base) = (shell::join(&self.preview_path, &c.name), c.dir, self.preview_path.clone());
                    if dir {
                        self.go(&p);
                    } else {
                        self.open_file(&p, base);
                    }
                }
            }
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
    pub(super) fn mouse_up(&mut self, x: f32, y: f32) {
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
                Hit::Column(k) => {
                    if let Some(s) = k.sort() {
                        self.cmd(if down(VK_SHIFT) { Cmd::SortThen(s) } else { Cmd::Sort(s) });
                    }
                }
                _ => {}
            },
            Drag::Tab(h) => self.drop_tab(h, x, y),
            Drag::Side => self.sel_changed(), // the picture may now need more pixels
            _ => {}
        }
        self.redraw();
    }
    pub(super) fn mouse_move(&mut self, x: f32, y: f32) {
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
                    && let Some((p, pin)) = self
                        .tree
                        .get(*i)
                        .filter(|n| !n.path.starts_with("::"))
                        .and_then(|n| Some((Pidl::parse(&n.path).ok()?, n.pin)))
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
            Drag::Scroll { grab } => {
                if let Some(b) = &self.bar {
                    let p = if b.sideways { x } else { y } - b.start - grab;
                    let v = (p / (b.len - b.thumb).max(1.0)).clamp(0.0, 1.0) * b.max;
                    self.tab().scroll = v;
                    self.redraw();
                }
            }
            Drag::Pan { grab } => {
                if let Some(b) = &self.pan_bar {
                    let v = ((x - b.start - grab) / (b.len - b.thumb).max(1.0)).clamp(0.0, 1.0) * b.max;
                    self.tab().pan = v;
                    self.redraw();
                }
            }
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
    pub(super) fn no_tip(&mut self) {
        self.tip = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_TIP);
        }
    }
    /// The words for what the pointer rests on.
    pub(super) fn tip_for(&self) -> Option<(String, f32, f32)> {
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
            Hit::Tab(i) => self
                .tabs
                .get(i)
                .map(|t| if t.loc.path.starts_with("::") { t.title.clone() } else { t.loc.path.clone() })?,
            Hit::Node(i) => self.tree.get(i).filter(|n| !n.path.starts_with("::")).map(|n| n.path.clone())?,
            Hit::Cmd(c) => cmd_name(c)?.into(),
            _ => return None,
        };
        (!s.is_empty()).then_some((s, x, y))
    }
    /// Ask Windows what it says of the thing under the pointer: the length of a
    /// song, what is in a folder. Ours stands there until it answers.
    pub(super) fn more_tip(&self) {
        let t = &self.tabs[self.cur];
        let p = match (&self.tip, &self.hover) {
            // Never what would have to be downloaded, and nothing that is not there.
            (Some(_), Some(Hit::Item(p))) if t.zip.is_none() && t.loc.path != RECYCLE => t
                .at(*p)
                .filter(|&i| {
                    t.list.entries[i].attrs & crate::cloud::ATTR_RECALL_ON_DATA == 0
                        && t.virt.get(i).is_none_or(|v| v.is_fs)
                })
                .map(|i| t.path(i)),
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
            let s = if c == Col::Size && !t.is_folder(i) {
                engine::format_bytes(t.list.entries[i].size)
            } else {
                self.cell_text(i, c)
            };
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
    pub(super) fn band_to(&mut self, x: f32, y: f32) {
        let l = self.layout();
        let a = self.items;
        let name_w = self.widths(a.w).first().map_or(0.0, |q| q.2);
        let Drag::Band { x: bx, y: by, base } = &self.drag else { return };
        let (bx, by, base) = (*bx, *by, base.clone());
        let t = &mut self.tabs[self.cur];
        // Pull the list along when dragging past an edge.
        if l.sideways {
            t.scroll = (t.scroll + (x - a.right()).max(0.0) * 0.3 - (a.x - x).max(0.0) * 0.3)
                .clamp(0.0, (l.total - a.w).max(0.0));
        } else {
            t.scroll = (t.scroll + (y - a.bottom()).max(0.0) * 0.3 - (a.y - y).max(0.0) * 0.3)
                .clamp(0.0, (l.total - a.h).max(0.0));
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
    pub(super) fn wheel(&mut self, d: i32, x: f32, y: f32, sideways: bool) {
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
    pub(super) fn key(&mut self, k: VIRTUAL_KEY) -> bool {
        self.rename_soon = None;
        let (c, s, a) = (down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU));
        let ch = k.0 as u8 as char;
        if !c && !a && (k == VK_TAB || k == VK_F6) {
            self.next_pane(if self.tree_on.is_some() { 1 } else { 0 }, s);
            return true;
        }
        if self.tree_on.is_some()
            && self.set.nav_pane
            && let Some(done) = self.tree_key(k, c, s, a)
        {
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
    pub(super) fn move_key(&mut self, k: VIRTUAL_KEY, c: bool, a: bool) -> bool {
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
    pub(super) fn menu_key(&mut self) -> bool {
        self.reveal();
        let l = self.layout();
        let t = &self.tabs[self.cur];
        let (x, y) = if t.sel_count > 0 && !t.order.is_empty() {
            let q = l.cell(t.focus.min(t.order.len() - 1));
            if l.sideways {
                (self.items.x + q.x - t.scroll + 40.0, self.items.y + q.bottom())
            } else {
                (self.items.x + q.x + 40.0, self.items.y + q.bottom() - t.scroll)
            }
        } else {
            (self.items.x + 20.0, self.items.y + 20.0)
        };
        self.context(x, y, true);
        true
    }
    /// From one part of the window to the next: list, tree, address, search.
    pub(super) fn next_pane(&mut self, now: usize, back: bool) {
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
    /// Type to jump, like Explorer: repeat a letter to cycle.
    pub(super) fn typed_char(&mut self, c: char) {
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
            if let Some(k) = (0..n).map(|k| (from + k) % n).find(|&k| self.tree[k].label.to_lowercase().starts_with(&w))
            {
                self.tree_to(k);
            }
            unsafe { SetTimer(Some(self.hwnd), T_TYPE, 900, None) };
            return;
        }
        let same = !self.typed.is_empty() && self.typed.chars().all(|x| x == c);
        self.typed.push(c);
        let t = &self.tabs[self.cur];
        let hit = t
            .find_prefix(&self.typed, if self.typed.chars().count() == 1 { t.focus + 1 } else { t.focus })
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
    pub(super) fn hit_test(&self, x: f32, y: f32) -> Option<u32> {
        let w = self.client.0 as f32 / self.scale;
        if y < 5.0 && !self.maximized {
            return Some(if x < 8.0 {
                HTTOPLEFT
            } else if x > w - 8.0 {
                HTTOPRIGHT
            } else {
                HTTOP
            });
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
