//! What the menus hold.
use super::*;

impl App {
    pub(super) fn below(&self, c: Cmd) -> POINT {
        let q = self
            .hits
            .iter()
            .find(|(_, h)| *h == Hit::Cmd(c))
            .map_or(r(self.content.x + 8.0, self.content.y, 0.0, 0.0), |h| h.0);
        self.to_screen(q.x, q.bottom() + 2.0)
    }
    pub(super) fn to_screen(&self, x: f32, y: f32) -> POINT {
        let mut p = POINT { x: (x * self.scale) as i32, y: (y * self.scale) as i32 };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut p);
        }
        p
    }
    pub(super) fn sort_items(&self) -> Vec<M> {
        let look = &self.tabs[self.cur].look;
        let s = |l, k| M::Item(l, Cmd::Sort(k), look.sort == k, true);
        let g = |l, k| M::Item(l, Cmd::Group(k), look.group == k, true);
        let mut v = vec![
            s("Name", SortBy::Name),
            s("Date modified", SortBy::Modified),
            s("Type", SortBy::Type),
            s("Size", SortBy::Size),
            s("Date created", SortBy::Created),
        ];
        if self.tabs[self.cur].in_sync {
            v.push(s("Status", SortBy::Status));
        }
        // Extra columns in use can be sorted and grouped by as well.
        let more: Vec<Col> = self.tabs[self.cur].columns().into_iter().filter(|c| matches!(c, Col::Prop(_))).collect();
        v.extend(more.iter().map(|c| s(c.title(), c.sort().unwrap())));
        let mut groups = vec![
            g("(None)", GroupBy::None),
            g("Name", GroupBy::Name),
            g("Date modified", GroupBy::Modified),
            g("Month", GroupBy::Month),
            g("Type", GroupBy::Type),
            g("Size", GroupBy::Size),
            g("Date created", GroupBy::Created),
        ];
        if self.tabs[self.cur].in_sync {
            groups.push(g("Status", GroupBy::Status));
        }
        groups.extend(more.iter().map(|c| g(c.title(), c.group().unwrap())));
        v.extend([
            M::Sep,
            M::Item("Ascending", Cmd::Asc, !look.desc, true),
            M::Item("Descending", Cmd::Desc, look.desc, true),
            M::Sep,
            M::Sub("Group by", groups),
        ]);
        v
    }
    pub(super) fn view_items(&self) -> Vec<M> {
        let look = &self.tabs[self.cur].look;
        let labels = [
            "Extra large icons\tCtrl+Shift+1",
            "Large icons\tCtrl+Shift+2",
            "Medium icons\tCtrl+Shift+3",
            "Small icons\tCtrl+Shift+4",
            "List\tCtrl+Shift+5",
            "Details\tCtrl+Shift+6",
            "Tiles\tCtrl+Shift+7",
            "Content\tCtrl+Shift+8",
        ];
        let mut v: Vec<M> =
            VIEWS.iter().zip(labels).map(|((k, _), l)| M::Item(l, Cmd::View(*k), look.view == *k, true)).collect();
        let s = &self.set;
        v.extend([
            M::Sep,
            M::Item("Details pane\tAlt+Shift+P", Cmd::DetailsPane, s.side == Side::Details, true),
            M::Item("Preview pane\tAlt+P", Cmd::PreviewPane, s.side == Side::Preview, true),
            M::Sep,
            M::Sub(
                "Show",
                vec![
                    M::Item("Navigation pane", Cmd::NavPane, s.nav_pane, true),
                    M::Item("Compact view", Cmd::Compact, s.compact, true),
                    M::Item("File name extensions", Cmd::Extensions, s.ext, true),
                    M::Item("Hidden items", Cmd::Hidden, s.hidden, true),
                    M::Item("Protected system files", Cmd::Protected, s.superhidden, s.hidden),
                    M::Item("Item check boxes", Cmd::CheckBoxes, s.checks, true),
                ],
            ),
        ]);
        v
    }
    pub(super) fn pinned(&self, p: &str) -> bool {
        self.tree.iter().any(|n| (n.pin || n.path.ends_with("OneDrive")) && n.path.eq_ignore_ascii_case(p))
    }
    /// Something about the background, away from the window: Windows can take a while.
    pub(super) fn backdrop(&self, done: &'static str, f: impl FnOnce() -> Result<()> + Send + 'static) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            shell::com_init();
            tx.send(Msg::Note(f().map_or_else(|e| e.message().trim().to_string(), |_| done.into())));
        });
    }
    /// Entries that make the selection a background, where it can be one.
    pub(super) fn backdrop_rows(&self) -> Vec<Row> {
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
            s.extend((0..screens).map(|i| {
                Row::new(
                    &format!("Screen &{}{}", i + 1, if i == 0 { " (leftmost)" } else { "" }),
                    Kind::Cmd(Cmd::Backdrop(Some(i))),
                )
            }));
            Row::new("Set as desktop &background", Kind::Sub(s)).glyph("\u{E771}")
        } else {
            item(
                if one { "Set as desktop &background" } else { "Show as desktop &background slide show" },
                Cmd::Backdrop(None),
            )
        }];
        if still && one {
            v.push(item("Set as &lock screen", Cmd::LockScreen));
        }
        v
    }
    pub(super) fn backdrop_menu(&self) -> Menu {
        let item = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c)).glyph(glyph(c));
        let mut v = self.backdrop_rows();
        v.extend([
            Row::sep(),
            item("Open file locat&ion", Cmd::OpenPlace),
            item("Copy &as path\tCtrl+Shift+C", Cmd::CopyPath),
            Row::sep(),
            item("P&roperties\tAlt+Enter", Cmd::Properties),
        ]);
        Menu { rows: v, ..Default::default() }
    }
    /// Right-click menu for the selection.
    pub(super) fn item_menu(&self) -> (Menu, Option<String>, Option<String>) {
        let t = &self.tabs[self.cur];
        let sel = t.selected();
        let (one, fs) = (sel.len() == 1, t.loc.fs);
        let i = sel[0];
        let (path, ext) = (t.path(i), t.list.ext(i));
        let dirs = sel.iter().all(|&i| {
            t.is_folder(i) || t.virt.get(i).is_some_and(|v| v.folder && !v.parse.to_lowercase().ends_with(".zip"))
        });
        let bin = t.loc.path == RECYCLE;
        let on_disk = !path.starts_with("::") && path.as_bytes().get(1) == Some(&b':') || path.starts_with("\\\\");
        let drive = path.len() == 3;
        // A computer or device, which is not a thing to copy or delete.
        let host = t.loc.path == NETWORK || path.starts_with(r"\\") && !path[2..].contains('\\');
        let share = path.starts_with(r"\\")
            && !host
            && !path[2..].trim_end_matches('\\').split_once('\\').is_some_and(|x| x.1.contains('\\'));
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
                v.push(if self.pinned(&path) {
                    item("Unpin from &Quick access", Cmd::Unpin)
                } else {
                    item("Pin to &Quick access", Cmd::PinHome)
                });
                v.push(item("Open in Terminal", Cmd::Terminal));
                if share {
                    v.push(item("&Map network drive…", Cmd::MapDrive));
                }
            }
        }
        let file = (one && !dirs && on_disk && !bin && ext != ".lnk").then(|| path.clone());
        let best = one && t.virt.get(sel[0]).is_some_and(|v| v.pinned);
        let fav = (one && !dirs && on_disk && !bin && !path.starts_with(r"\\")).then(|| {
            if best {
                item("Remove from &Favorites", Cmd::Unfavourite)
            } else {
                item("Add to &Favorites", Cmd::Favourite)
            }
        });
        if file.is_some() {
            if matches!(ext.as_str(), ".exe" | ".bat" | ".cmd" | ".msi" | ".msc" | ".cpl") {
                v.push(item("Run as &administrator", Cmd::RunAs));
            } else {
                v.push(
                    Row::new("Open wit&h", Kind::Sub(vec![Row::new("Loading…", Kind::Note)]))
                        .glyph("\u{E7AC}")
                        .slot(Slot::OpenWith),
                );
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
            v.push(
                Row::new(
                    "Compress &to",
                    Kind::Sub(vec![
                        item("&ZIP file", Cmd::Zip),
                        item("&7z file", Cmd::Pack(".7z")).glyph(glyph(Cmd::Zip)),
                        item("&TAR file", Cmd::Pack(".tar")).glyph(glyph(Cmd::Zip)),
                    ]),
                )
                .glyph(glyph(Cmd::Zip))
                .on(!t.searching),
            );
            v.push(item("Create &shortcut", Cmd::MakeLink));
        }
        if on_disk && !bin {
            v.push(item("Copy &as path\tCtrl+Shift+C", Cmd::CopyPath));
        }
        if one && on_disk && !bin && !host {
            v.push(item("Restore pre&vious versions", Cmd::Versions));
        }
        if t.in_sync {
            v.extend([
                Row::sep(),
                item("Always &keep on this device", Cmd::KeepLocal),
                item("&Free up space", Cmd::FreeSpace),
            ]);
            if one && self.in_drive(&t.path(sel[0])) {
                v.extend([item("Copy OneDrive &link", Cmd::CloudLink), item("View onl&ine", Cmd::CloudWeb)]);
            }
        }
        v.extend([Row::sep(), item("P&roperties\tAlt+Enter", Cmd::Properties)]);
        let tools: Vec<Tool> = vec![
            ("\u{E8C6}", "Cut", Cmd::Cut, !drive && !host && !share),
            ("\u{E8C8}", "Copy", Cmd::Copy, !bin && !host),
            ("\u{E8AC}", "Rename", Cmd::Rename, !bin && !host && !share),
            ("\u{E72D}", "Share", Cmd::Share, !dirs && on_disk && !bin && t.zip_here().is_none()),
            ("\u{E74D}", "Delete", Cmd::Delete, !drive && !host && !share),
        ];
        let kind = if bin {
            "bin".into()
        } else if !one {
            "many".into()
        } else if drive {
            "drive".into()
        } else if dirs {
            "folder".into()
        } else {
            ext
        };
        // Every other command acts on the selection, which is this same folder.
        (Menu { tools, rows: v, host: None, kind }, file, at)
    }
    /// The OneDrive button's menu: how syncing goes, what needs a decision, and
    /// what can be done with the selection. Explorer's has the same parts.
    pub(super) fn drive_rows(&self, has: bool) -> Vec<Row> {
        use crate::drive::Ask;
        let item = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c)).glyph(glyph(c));
        let mine = vec![
            item("Always &keep on this device", Cmd::KeepLocal).on(has),
            item("&Free up space", Cmd::FreeSpace).on(has),
        ];
        let Some(d) = self.drive_here() else { return mine };
        let mut v: Vec<Row> = d
            .lines()
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let l = Row::new(&l.replace('&', "&&"), Kind::Note);
                if i == 0 { l.glyph(d.glyph().0) } else { l }
            })
            .collect();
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
            let mut w: Vec<Row> = d
                .problems
                .iter()
                .take(50)
                .map(|(p, why)| {
                    Row::new(&format!("{}: {}", name(p), why.replace('&', "&&")), Kind::Path(shell::join(&d.root, p)))
                })
                .collect();
            if d.problems.len() > 50 {
                w.push(Row::new(&format!("and {} more", d.problems.len() - 50), Kind::Note));
            }
            v.push(Row::new("&Can't be synced", Kind::Sub(w)).glyph("\u{E783}"));
        }
        if !d.recent.is_empty() {
            v.push(
                Row::new(
                    "&Recent changes",
                    Kind::Sub(
                        d.recent
                            .iter()
                            .map(|(what, p)| Row::new(&format!("{}\t{what}", name(p)), Kind::Path(p.clone())))
                            .collect(),
                    ),
                )
                .glyph("\u{E81C}"),
            );
        }
        v.push(Row::sep());
        v.extend(mine);
        let one = self.tabs[self.cur].sel_count < 2;
        v.push(item("Copy OneDrive &link", Cmd::CloudLink).on(one && has && !d.readonly));
        v.push(item(if has { "&View online" } else { "&View this folder online" }, Cmd::CloudWeb).on(one));
        v.push(Row::sep());
        v.push(item("S&ync now", Cmd::Drive(Ask::Sync)));
        v.push(if d.state == "paused" {
            item("Res&ume syncing", Cmd::Drive(Ask::Resume))
        } else {
            Row::new(
                "&Pause syncing",
                Kind::Sub(
                    [(2, "&2 hours"), (8, "&8 hours"), (24, "2&4 hours")]
                        .map(|(h, l)| Row::new(l, Kind::Cmd(Cmd::Drive(Ask::Pause(h)))))
                        .into(),
                ),
            )
            .glyph("\u{E769}")
        });
        v.push(item("OneDrive r&ecycle bin", Cmd::CloudBin));
        v.push(item("&Open SwiftDrive", Cmd::Drive(Ask::Show)));
        v
    }
    /// For a folder in the navigation pane that cannot be found.
    pub(super) fn gone_menu(&self, p: &str) -> Menu {
        let item = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c)).glyph(glyph(c));
        let mut rows = vec![item("Copy &as path", Cmd::CopyPath)];
        if self.pinned(p) {
            rows.insert(0, item("Unpin from &Quick access", Cmd::Unpin));
        }
        Menu { rows, ..Default::default() }
    }
    pub(super) fn folder_menu(&self, p: &str, pin: bool) -> Menu {
        let on_disk = !p.starts_with("::");
        let item = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c)).glyph(glyph(c));
        let mut v = vec![
            item("&Open", Cmd::OpenSel).glyph("\u{E838}"),
            item("Open in new &tab", Cmd::OpenTab),
            item("Open in new &window", Cmd::OpenWindow),
        ];
        if p == RECYCLE {
            v.extend([Row::sep(), item("&Empty Recycle Bin", Cmd::EmptyBin)]);
        }
        if p == THIS_PC || p == NETWORK {
            v.extend([
                Row::sep(),
                item("&Map network drive…", Cmd::MapDrive),
                item("&Disconnect network drive…", Cmd::UnmapDrive),
            ]);
        }
        if p == THIS_PC {
            v.extend([Row::sep(), item("P&roperties", Cmd::Properties)]);
        }
        if on_disk {
            v.extend([
                Row::sep(),
                if self.pinned(p) {
                    item("Unpin from &Quick access", Cmd::Unpin)
                } else {
                    item("Pin to &Quick access", Cmd::PinHome)
                },
                item("&Paste into folder", Cmd::PasteInto).on(self.can_paste),
                item("Copy &as path", Cmd::CopyPath),
                item("Open in Terminal", Cmd::Terminal),
                Row::sep(),
                item("P&roperties", Cmd::Properties),
            ]);
        }
        let (whole, host) = (
            p.len() == 3,
            p.starts_with(r"\\") && !p[2..].trim_end_matches('\\').split_once('\\').is_some_and(|x| x.1.contains('\\')),
        );
        let tools: Vec<Tool> = if !on_disk {
            vec![]
        } else {
            vec![
                ("\u{E8C6}", "Cut", Cmd::Cut, !whole && !host && !pin),
                ("\u{E8C8}", "Copy", Cmd::Copy, true),
                ("\u{E8AC}", "Rename", Cmd::Rename, !host && !pin),
                ("\u{E74D}", "Delete", Cmd::Delete, !whole && !host && !pin),
            ]
        };
        Menu {
            tools,
            rows: v,
            kind: if p.len() == 3 {
                "drive".into()
            } else if on_disk {
                "node".into()
            } else {
                p.into()
            },
            ..Default::default()
        }
    }
    pub(super) fn back_menu(&self) -> Menu {
        let t = &self.tabs[self.cur];
        let (fs, real) = (t.loc.fs && !t.searching, t.loc.fs);
        let item = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c)).glyph(glyph(c));
        let mut v = vec![
            Row::new("&View", Kind::Sub(rows(self.view_items()))).glyph("\u{E8A9}"),
            Row::new("S&ort by", Kind::Sub(rows(self.sort_items()))).glyph("\u{E8CB}"),
            item("R&efresh\tF5", Cmd::Refresh),
            Row::sep(),
        ];
        if real {
            v.extend([
                item("&Paste\tCtrl+V", Cmd::Paste).on(fs && self.can_paste),
                item("Paste &shortcut", Cmd::PasteLink).on(fs && self.can_paste),
            ]);
        }
        if t.zip_here().is_some() {
            v.extend([
                item("&Paste\tCtrl+V", Cmd::Paste).on(self.can_paste),
                item("New &folder\tCtrl+Shift+N", Cmd::NewFolder),
                item("E&xtract all", Cmd::Extract),
            ]);
        }
        v.push(item("&Undo\tCtrl+Z", Cmd::Undo).on(!self.undo.is_empty()));
        if real {
            v.extend([
                Row::sep(),
                Row::new(
                    "Ne&w",
                    Kind::Sub(vec![
                        item("&Folder\tCtrl+Shift+N", Cmd::NewFolder),
                        Row::sep(),
                        Row::new("Loading…", Kind::Note),
                    ]),
                )
                .glyph("\u{E710}")
                .on(fs)
                .slot(Slot::New),
                item("Open in &Terminal", Cmd::Terminal),
            ]);
        }
        if t.loc.path == RECYCLE {
            v.extend([Row::sep(), item("&Empty Recycle Bin", Cmd::EmptyBin)]);
        }
        if t.loc.path == THIS_PC || t.loc.path == NETWORK {
            v.extend([
                Row::sep(),
                item("&Map network drive…", Cmd::MapDrive),
                item("&Disconnect network drive…", Cmd::UnmapDrive),
                item("&Add a network location…", Cmd::AddPlace),
            ]);
        }
        if t.loc.path == BACKGROUNDS {
            let now = crate::backdrop::fit();
            let playing = !crate::backdrop::playing().is_empty();
            v.extend([
                Row::sep(),
                Row::new(
                    "Picture fi&t",
                    Kind::Sub(
                        crate::backdrop::FITS
                            .iter()
                            .enumerate()
                            .map(|(i, f)| Row::new(f.0, Kind::Cmd(Cmd::Fit6(i as u8))).check(now == Some(i)))
                            .collect(),
                    ),
                )
                .glyph("\u{E9A6}"),
                item("&Pause or resume", Cmd::BackPause).on(playing),
                item("Stop &moving background", Cmd::BackStop),
                Row::sep(),
                item("Open &Wallpaper Engine", Cmd::WallpaperEngine),
                item("&Background settings", Cmd::BackSettings),
                item("&Lock screen settings", Cmd::LockSettings),
            ]);
        }
        if t.loc.path == NETWORK {
            v.extend([
                item("Network and Sharing &Centre", Cmd::NetCentre),
                item("Ad&vanced sharing settings", Cmd::NetSettings),
            ]);
        }
        if real {
            v.extend([Row::sep(), item("P&roperties\tAlt+Enter", Cmd::Properties)]);
        }
        Menu { rows: v, kind: if real { "back".into() } else { "backv".into() }, ..Default::default() }
    }
    pub(super) fn context(&mut self, x: f32, y: f32, keyboard: bool) {
        let ext = down(VK_SHIFT);
        let pt = self.to_screen(x, y);
        let h = if keyboard {
            if self.tabs[self.cur].sel_count > 0 { Some(Hit::Item(self.tabs[self.cur].focus)) } else { Some(Hit::Body) }
        } else {
            self.target(x, y)
        };
        if !keyboard && (self.renaming.is_some() || self.renaming_node.is_some()) {
            self.commit_rename(0); // before the selection it is about changes
        }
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
                self.acts.push(Act::Rows(
                    vec![
                        row(if folded { "&Expand group" } else { "&Collapse group" }, Cmd::Fold(g), true),
                        Row::sep(),
                        row("E&xpand all groups", Cmd::FoldAll(false), !t.folded.is_empty()),
                        row("Collapse &all groups", Cmd::FoldAll(true), t.folded.len() < t.groups.len()),
                    ],
                    pt,
                ));
            }
            Some(Hit::Cmd(c @ (Cmd::Back | Cmd::Forward))) => {
                let t = &self.tabs[self.cur];
                let (list, way) = if c == Cmd::Back { (&t.back, -1) } else { (&t.fwd, 1) };
                let v: Vec<Row> = list
                    .iter()
                    .rev()
                    .take(20)
                    .enumerate()
                    .map(|(i, l)| Row::new(&l.title().replace('&', "&&"), Kind::Cmd(Cmd::Jump(way * (i as i16 + 1)))))
                    .collect();
                let p = self.below(c);
                self.acts.push(Act::Rows(v, p));
            }
            Some(Hit::Address | Hit::Crumb(_) | Hit::CrumbMenu(_)) => {
                let row = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c));
                self.acts.push(Act::Rows(
                    vec![
                        row("&Copy address", Cmd::CopyAddress),
                        row("Copy address as &text", Cmd::CopyPath).on(!dir.starts_with("::")),
                        row("&Edit address\tCtrl+L", Cmd::EditAddress),
                        Row::sep(),
                        row("&Previous addresses\tF4", Cmd::Typed),
                        row("&Delete history", Cmd::ForgetTyped),
                    ],
                    pt,
                ));
            }
            Some(Hit::Body) => {
                if !keyboard {
                    self.tab().clear_sel();
                    self.tab().chosen = true;
                }
                if dir == BACKGROUNDS {
                    let rows = self.back_menu().rows;
                    self.acts.push(Act::Rows(rows, pt));
                } else if let Ok(p) = Pidl::parse(&dir) {
                    let menu = self.back_menu();
                    self.acts.push(Act::Context {
                        menu,
                        target: Target::Folder(p),
                        file: None,
                        pt,
                        ext,
                        dir,
                        at: None,
                    });
                }
            }
            Some(Hit::Node(i) | Hit::NodeArrow(i)) => {
                let at = self.tree[i].path.clone();
                self.node_depth = self.tree[i].depth;
                let (menu, target) = match Pidl::parse(&at) {
                    // One that is pinned is there to be opened or unpinned, not to be deleted by accident.
                    Ok(p) => (self.folder_menu(&at, self.tree[i].depth == 0), vec![p]),
                    // Deleted, or on a drive that is not there: it can still go off Home.
                    Err(_) => (self.gone_menu(&at), vec![]),
                };
                self.acts.push(Act::Context {
                    menu,
                    target: Target::Items(target),
                    file: None,
                    pt,
                    ext,
                    dir: String::new(),
                    at: Some(at),
                });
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
                self.acts.push(Act::Rows(
                    vec![
                        row("&Close tab\tCtrl+W", Cmd::CloseOne(i), true),
                        row("Close &other tabs", Cmd::CloseOthers(i), n > 1),
                        row("Close tabs to the &right", Cmd::CloseRight(i), i + 1 < n),
                        Row::sep(),
                        row("&Duplicate tab", Cmd::Duplicate(i), true),
                        row("R&eopen closed tab\tCtrl+Shift+T", Cmd::Reopen, !self.closed.is_empty()),
                    ],
                    pt,
                ));
            }
            Some(Hit::Tree) => {
                let s = &self.set;
                let row = |l: &str, c: Cmd, on: bool| Row::new(l, Kind::Cmd(c)).check(on);
                self.acts.push(Act::Rows(
                    vec![
                        row("Show This &PC", Cmd::NavPc, s.nav_pc),
                        row("Show &Network", Cmd::NavNetwork, s.nav_network),
                        row("Show &libraries", Cmd::NavLibraries, s.nav_libraries),
                        Row::sep(),
                        row("&Expand to open folder", Cmd::NavFollow, s.nav_follow),
                    ],
                    pt,
                ));
            }
            _ => {}
        }
        self.redraw();
    }
}

/// Ask for dark context menus. Undocumented but stable since Windows 10 1903
/// (uxtheme ordinals 135 and 136); skipped when absent.
pub(super) fn dark_menus(dark: bool) {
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

/// Buttons that are only a picture, in words.
pub fn cmd_name(c: Cmd) -> Option<&'static str> {
    Some(match c {
        Cmd::Back => "Back (Alt+Left arrow)",
        Cmd::Forward => "Forward (Alt+Right arrow)",
        Cmd::Up => "Up (Alt+Up arrow)",
        Cmd::Refresh => "Refresh (F5)",
        Cmd::NewTab => "Add new tab (Ctrl+T)",
        Cmd::LeftOut => "Folders before these",
        Cmd::Cut => "Cut (Ctrl+X)",
        Cmd::Copy => "Copy (Ctrl+C)",
        Cmd::Paste => "Paste (Ctrl+V)",
        Cmd::Rename => "Rename (F2)",
        Cmd::Share => "Share",
        Cmd::Delete => "Delete (Delete)",
        Cmd::MenuNew => "Create a new item here",
        Cmd::MenuSort => "Sort and group",
        Cmd::MenuView => "Layout and view options",
        Cmd::MenuMore => "See more",
        Cmd::MenuCloud => "OneDrive options",
        Cmd::DetailsPane => "Details pane (Alt+Shift+P)",
        Cmd::EndSearch => "Clear search",
        Cmd::View(View::Details) => "Details view",
        Cmd::View(View::Large) => "Large icons",
        Cmd::EmptyBin => "Empty Recycle Bin",
        Cmd::NetSettings => "Open settings",
        _ => return None,
    })
}

pub(super) fn glyph(c: Cmd) -> &'static str {
    match c {
        Cmd::Backdrop(_) | Cmd::Backgrounds | Cmd::BackSettings => "\u{E771}",
        Cmd::LockScreen | Cmd::LockSettings => "\u{E72E}",
        Cmd::BackPause => "\u{E769}",
        Cmd::BackStop => "\u{E71A}",
        Cmd::WallpaperEngine => "\u{E7F4}",
        Cmd::OpenTab => "\u{E8A0}",
        Cmd::OpenWindow | Cmd::NewWindow => "\u{E8A7}",
        Cmd::OpenPlace => "\u{ED25}",
        Cmd::RunAs => "\u{E7EF}",
        Cmd::Cut => "\u{E8C6}",
        Cmd::Copy => "\u{E8C8}",
        Cmd::Paste | Cmd::PasteInto => "\u{E77F}",
        Cmd::PasteLink | Cmd::MakeLink => "\u{E71B}",
        Cmd::CopyPath => "\u{E62F}",
        Cmd::PinHome => "\u{E718}",
        Cmd::Favourite => "\u{E734}",
        Cmd::Unfavourite => "\u{E8D9}",
        Cmd::Unpin => "\u{E77A}",
        Cmd::Terminal => "\u{E756}",
        Cmd::Zip => "\u{E7B8}",
        Cmd::Extract => "\u{E8B7}",
        Cmd::KeepLocal => "\u{E73E}",
        Cmd::FreeSpace => "\u{E753}",
        Cmd::CloudLink => "\u{E71B}",
        Cmd::CloudWeb => "\u{E774}",
        Cmd::CloudBin => "\u{E74D}",
        Cmd::Drive(crate::drive::Ask::Sync) => "\u{E895}",
        Cmd::Drive(crate::drive::Ask::Resume | crate::drive::Ask::Start) => "\u{E768}",
        Cmd::Drive(crate::drive::Ask::Show) => "\u{E753}",
        Cmd::Drive(crate::drive::Ask::Confirm) => "\u{E74D}",
        Cmd::Drive(crate::drive::Ask::Restore) => "\u{E7A7}",
        Cmd::Properties => "\u{E90F}",
        Cmd::Refresh => "\u{E72C}",
        Cmd::Undo => "\u{E7A7}",
        Cmd::Redo => "\u{E7A6}",
        Cmd::NewFolder => "\u{E8F4}",
        Cmd::NewText => "\u{E8A5}",
        Cmd::EmptyBin | Cmd::Delete => "\u{E74D}",
        Cmd::Rename => "\u{E8AC}",
        Cmd::SelectAll => "\u{E8B3}",
        _ => "",
    }
}

pub(super) fn rows(items: Vec<M>) -> Vec<Row> {
    items
        .into_iter()
        .map(|i| match i {
            M::Sep => Row::sep(),
            M::Item(l, c, on, enabled) => Row::new(l, Kind::Cmd(c)).glyph(glyph(c)).check(on).on(enabled),
            M::Sub(l, v) => Row::new(l, Kind::Sub(rows(v))),
        })
        .collect()
}

/// Show a menu of ours with the app free to carry on underneath.
pub(super) fn popup(hwnd: HWND, m: &mut Menu, pt: POINT) -> Option<Kind> {
    let (g, t, log) = with(|a| a.gfx.as_ref().map(|g| (g.sibling(), a.theme, a.timing))).flatten()?;
    menu::show(hwnd, m, pt, g, t, log)
}

/// Drop-down of sub-folders from a breadcrumb arrow.
pub(super) fn path_menu(hwnd: HWND, path: &str, pt: POINT) {
    let kids: Vec<(String, String)> = if path == NETWORK {
        // Looking takes half a minute; what the tree and list have must do.
        with(|a| {
            let mut v: Vec<(String, String)> = a
                .tree
                .iter()
                .filter(|n| n.path.starts_with(r"\\") && !n.path[2..].contains('\\'))
                .map(|n| (n.label.clone(), n.path.clone()))
                .collect();
            for t in a.tabs.iter().filter(|t| t.loc.path == NETWORK) {
                v.extend((0..t.virt.len()).filter(|&i| t.virt[i].folder).map(|i| (t.list.name(i), t.path(i))));
            }
            v.sort();
            v.dedup();
            v
        })
        .unwrap_or_default()
    } else {
        let p = path.to_string();
        match work::within(3000, move || kids_of(&p)) {
            Some(v) => v,
            None => {
                let _ = popup(
                    hwnd,
                    &mut Menu { rows: vec![Row::new("This place does not answer", Kind::Note)], ..Default::default() },
                    pt,
                );
                return;
            }
        }
    };
    let v = kids
        .into_iter()
        .take(500)
        .map(|(n, p)| Row::new(&n.replace('&', "&&"), Kind::Path(p)).glyph("\u{E8B7}"))
        .collect::<Vec<_>>();
    if let Some(Kind::Path(p)) = popup(
        hwnd,
        &mut Menu {
            rows: if v.is_empty() { vec![Row::new("No folders", Kind::Note)] } else { v },
            ..Default::default()
        },
        pt,
    ) {
        with(|a| a.go(&p));
    }
}

pub(super) fn kids_of(path: &str) -> Vec<(String, String)> {
    if path.starts_with("::") {
        return Pidl::parse(path)
            .and_then(|p| shell::list_virtual(&p))
            .map(|(l, v)| {
                v.into_iter().enumerate().filter(|(_, v)| v.folder).map(|(i, v)| (l.name(i), v.parse)).collect()
            })
            .unwrap_or_default();
    }
    let Ok(l) = engine::list_dir(path, &AtomicBool::new(false), |_| true) else { return vec![] };
    let mut idx: Vec<u32> = (0..l.len() as u32)
        .filter(|&i| l.entries[i as usize].is_dir() && l.entries[i as usize].attrs & engine::ATTR_HIDDEN == 0)
        .collect();
    engine::sort(&l, &mut idx, SortBy::Name, false, &|_| 0, false);
    idx.iter().map(|&i| (l.name(i as usize), shell::join(path, &l.name(i as usize)))).collect()
}
