//! How a folder is shown: columns, order, filters.
use super::*;

impl App {
    pub(super) fn relook(&mut self, f: impl FnOnce(&mut Look)) {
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
    pub(super) fn sorts_by_props(&self, i: usize) -> bool {
        let t = &self.tabs[i];
        matches!(t.look.sort, SortBy::Prop(_))
            || matches!(t.look.then, Some((SortBy::Prop(_), _)))
            || matches!(t.look.group, GroupBy::Prop(_))
            || matches!(t.filter, Some((GroupBy::Prop(_), _)))
    }
    /// Sort again without losing the selection or the place.
    pub(super) fn rearrange(&mut self, i: usize) {
        let (h, s) = (self.set.hidden, self.set.superhidden);
        let t = &mut self.tabs[i];
        let keep = t.at(t.focus);
        t.arrange(h, s);
        t.focus = keep.and_then(|k| t.order.iter().position(|&i| i as usize == k)).unwrap_or(0);
        t.anchor = t.focus;
        self.redraw();
    }
    /// Sorting by a property needs it for every file, not only those on screen.
    pub(super) fn need_props(&mut self, i: usize) {
        if self.sorts_by_props(i) || self.filter_after.is_some() {
            let t = &self.tabs[i];
            if t.virt.is_empty() && !t.loading {
                let all = (0..t.list.len())
                    .map(|k| (t.list.name(k), t.list.entries[k].attrs & cloud::ATTR_RECALL_ON_DATA != 0))
                    .filter(|n| !t.asked.contains(&n.0))
                    .collect::<Vec<_>>();
                if !all.is_empty() {
                    self.tabs[i].note = "Reading file details…".into();
                    self.ask_props(i, all);
                }
            }
        }
    }
    pub(super) fn ask_props(&mut self, i: usize, names: Vec<(String, bool)>) {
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
    pub(super) fn set_columns(&mut self, f: impl FnOnce(&mut Vec<Col>)) {
        let searching = self.tabs[self.cur].searching;
        let mut c = self.tabs[self.cur].columns();
        f(&mut c);
        if searching {
            c.retain(|c| *c != Col::Folder); // always there while searching
        }
        self.relook(|l| l.cols = Some(c));
        self.columns_changed();
    }
    pub(super) fn columns_changed(&mut self) {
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
    pub(super) fn column_rows(&self) -> Vec<Row> {
        let have = self.tabs[self.cur].columns();
        let row = |c: Col| Row::new(&c.title().replace('&', "&&"), Kind::Cmd(Cmd::Column(c))).check(have.contains(&c));
        let mut v: Vec<Col> = have.iter().copied().filter(|c| *c != Col::Name).collect();
        for c in [Col::Modified, Col::Type, Col::Size, Col::Created]
            .into_iter()
            .chain(["System.Author", "System.Keywords", "System.Title"].map(|k| Col::Prop(columns::at(k))))
        {
            if !v.contains(&c) {
                v.push(c);
            }
        }
        let mut all: Vec<Col> = (0..columns::PROPS.len() as u8).map(Col::Prop).filter(|c| !v.contains(c)).collect();
        all.sort_by_key(|c| c.title().to_lowercase());
        let mut rows: Vec<Row> = v.into_iter().map(row).collect();
        rows.extend([
            Row::sep(),
            Row::new("&More", Kind::Sub(all.into_iter().map(row).collect())),
            Row::new("&Usual columns", Kind::Cmd(Cmd::UsualColumns)).on(self.tabs[self.cur].look.cols.is_some()),
        ]);
        rows
    }
    /// The groups a column has, to pick which ones to show.
    pub(super) fn filter_rows(&mut self, c: Col) {
        let Some(by) = c.group() else { return };
        let t = &self.tabs[self.cur];
        if let Col::Prop(k) = c
            && t.virt.is_empty()
            && (0..t.list.len()).any(|i| t.prop(i, k).is_none())
        {
            self.filter_after = Some(c);
            let i = self.cur;
            self.tab().asked.clear();
            return self.need_props(i);
        }
        let now = model::now_filetime();
        let mut v: Vec<(u32, String)> = (0..t.list.len() as u32)
            .filter(|&i| self.set.hidden || t.list.entries[i as usize].attrs & engine::ATTR_HIDDEN == 0)
            .map(|i| t.bucket(by, &t.list, i, now))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        v.sort();
        v.truncate(60);
        let on = |s: &String| matches!(&t.filter, Some((b, w)) if *b == by && w.contains(s));
        let mut rows: Vec<Row> = v
            .iter()
            .enumerate()
            .map(|(i, (_, s))| {
                Row::new(
                    &if s.is_empty() { "(None)".into() } else { s.replace('&', "&&") },
                    Kind::Cmd(Cmd::Filter(i as u16)),
                )
                .check(on(s))
            })
            .collect();
        rows.extend([Row::sep(), Row::new("Show &all", Kind::Cmd(Cmd::NoFilter)).on(t.filter.is_some())]);
        self.filter_menu = Some((by, v.into_iter().map(|x| x.1).collect()));
        let q = self.hits.iter().find(|h| h.1 == Hit::Column(c)).map_or(self.content, |h| h.0);
        let pt = self.to_screen(q.x, q.bottom());
        self.acts.push(Act::Rows(rows, pt));
    }
    pub(super) fn fit(&mut self, c: Col) {
        let t = &self.tabs[self.cur];
        let g = self.gfx.as_ref().unwrap();
        let extra = if c == Col::Name { 58.0 } else { 22.0 };
        let most = t
            .order
            .iter()
            .take(5000)
            .map(|&i| g.measure(&self.cell_text(i as usize, c), crate::gfx::F::Left))
            .fold(g.measure(c.title(), crate::gfx::F::SmallLeft) + 10.0, f32::max);
        self.size_column(c, (most + extra).min(900.0));
    }
    pub(super) fn size_column(&mut self, c: Col, w: f32) {
        self.set.col_w[c.index()] = w.clamp(48.0, 1200.0);
        self.set.name_set |= c == Col::Name;
    }
}
