//! What each command does, and what it does it to.
use super::*;

impl App {
    pub(super) fn sel_paths(&self) -> Vec<String> {
        let t = &self.tabs[self.cur];
        t.selected().into_iter().map(|i| t.path(i)).collect()
    }
    pub(super) fn sel_pidls(&self) -> Vec<Pidl> {
        let t = &self.tabs[self.cur];
        let s = t.selected();
        if !t.virt.is_empty() {
            return s
                .into_iter()
                .filter_map(|i| {
                    t.virt.get(i).and_then(|v| {
                        if v.pidl.0.is_null() { Pidl::parse(&v.parse).ok() } else { Some(v.pidl.clone()) }
                    })
                })
                .collect();
        }
        let v: Vec<(String, u32)> = s.into_iter().map(|i| (t.list.name(i), t.list.entries[i].attrs)).collect();
        shell::pidls_in(&t.loc.path, &v)
    }
    pub(super) fn move_to(&mut self, pos: usize) {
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
    pub(super) fn unzip(&mut self, zip: String) {
        let to = zip[..zip.len() - 4].to_string();
        if let Some((dir, _)) = shell::split(&zip) {
            self.begin(Op::Unzip { zip, to }, OpKind::Do, false, dir);
        }
    }
    /// Open a file, which may be inside a zip.
    pub(super) fn open_file(&mut self, p: &str, dir: String) {
        if shell::split(p).is_some_and(|(d, _)| archive::looks(&d)) {
            self.tab().note = "Unpacking…".into();
            work::unpack(self.tx.clone(), p.into());
        } else if let Ok(p) = Pidl::parse(p) {
            self.acts.push(Act::Open(vec![p], dir));
        }
    }
    /// The names of the selected items inside the zip shown.
    pub(super) fn sel_members(&self) -> Option<(String, Vec<String>)> {
        let t = &self.tabs[self.cur];
        let (z, at) = t.zip_here()?;
        let base = if at.is_empty() { at } else { at + "/" };
        Some((z.into(), t.selected().into_iter().map(|i| format!("{base}{}", t.list.name(i))).collect()))
    }
    /// Paste into a folder or a zip. Copied files run through our own engine.
    pub(super) fn paste_to(&mut self, to: String, zip: bool) {
        if !zip
            && !shell::is_fonts(&to)
            && let Some((f, cut)) = shell::clip_files()
        {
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
    pub(super) fn open_items(&mut self, new_tab: bool) {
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
                && let Some(target) = {
                    let p = t.path(i);
                    work::within(1500, move || shortcut_folder(&p)).flatten()
                }
            {
                return self.go(&target);
            }
            if self.tabs[self.cur].zip_here().is_some() {
                let files: Vec<String> = sel
                    .iter()
                    .filter(|&&i| !self.tabs[self.cur].is_folder(i))
                    .map(|&i| self.tabs[self.cur].path(i))
                    .collect();
                return files.iter().for_each(|p| self.open_file(p, String::new()));
            }
            let p = self.sel_pidls();
            self.acts.push(Act::Open(p, if self.tabs[self.cur].loc.fs { dir } else { String::new() }));
        }
    }

    // ---------------------------------------------------------- commands
    pub(super) fn operate(&mut self, op: Op, rename: bool) {
        let dir = match &op {
            Op::Copy { to, .. } | Op::Move { to, .. } | Op::Take { to, .. } => to.clone(),
            _ => self.tabs[self.cur].loc.path.clone(),
        };
        let kind = match &op {
            Op::Rename(_) => OpKind::Rename,
            Op::Zip { edit, .. } if !edit.rename.is_empty() => OpKind::Rename,
            _ => OpKind::Do,
        };
        self.begin(op, kind, rename, dir);
    }
    pub(super) fn begin(&mut self, op: Op, kind: OpKind, rename: bool, dir: String) {
        self.running += 1;
        self.last_op = std::time::Instant::now();
        self.tabs.iter_mut().filter(|t| t.loc.path.eq_ignore_ascii_case(&dir)).for_each(|t| t.chosen = false);
        work::operate(self.tx.clone(), self.theme, op, kind, rename, dir);
    }
    pub(super) fn look(&self) -> jobs::Look {
        jobs::Look { owner: self.hwnd.0 as isize, theme: self.theme }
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
                    _ => self.acts.push(Act::Menu(
                        vec![
                            M::Item("Folder\tCtrl+Shift+N", Cmd::NewFolder, false, self.tabs[self.cur].writable()),
                            M::Item("Text document", Cmd::NewText, false, self.tabs[self.cur].writable()),
                        ],
                        p,
                    )),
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
                    M::Item("Undo\tCtrl+Z", Cmd::Undo, false, !self.undo.is_empty()),
                    M::Item("Redo\tCtrl+Y", Cmd::Redo, false, !self.redo.is_empty()),
                    M::Sep,
                    M::Item("Copy as path\tCtrl+Shift+C", Cmd::CopyPath, false, true),
                    M::Item("Paste shortcut", Cmd::PasteLink, false, self.can_paste && fs),
                    M::Item("Open in Terminal", Cmd::Terminal, false, real),
                    M::Item("Pin to Quick access", Cmd::PinHome, false, real),
                    M::Sep,
                    M::Item("Select all\tCtrl+A", Cmd::SelectAll, false, true),
                    M::Item("Select none", Cmd::SelectNone, false, has),
                    M::Item("Invert selection", Cmd::Invert, false, true),
                    M::Sep,
                    M::Item("Show folder sizes (administrator)", Cmd::Sizes, self.tabs[self.cur].sizes, local && fs),
                    M::Item("Fast index search (administrator)", Cmd::FastIndex, self.set.fast_index, true),
                    M::Sep,
                    M::Item("Map network drive…", Cmd::MapDrive, false, true),
                    M::Item("Disconnect network drive…", Cmd::UnmapDrive, false, true),
                    M::Item("Add a network location…", Cmd::AddPlace, false, true),
                    M::Sub(
                        "Network and devices",
                        vec![
                            M::Item("Network and Sharing Centre", Cmd::NetCentre, false, true),
                            M::Item("Advanced sharing settings", Cmd::NetSettings, false, true),
                            M::Item("Printers and scanners", Cmd::Printers, false, true),
                            M::Item("Remote Desktop Connection", Cmd::RemoteDesktop, false, true),
                        ],
                    ),
                    M::Sep,
                    M::Item("Backgrounds", Cmd::Backgrounds, false, true),
                    M::Sub(
                        "Options",
                        vec![
                            M::Item("Start at This PC", Cmd::StartPc, self.set.start_pc, true),
                            M::Item("Open items with a single click", Cmd::SingleClick, self.set.one_click, true),
                            M::Sep,
                            M::Item("Clear history of files, addresses and searches", Cmd::ClearHistory, false, true),
                            M::Sep,
                            M::Item(
                                "Use SwiftExplorer in place of File Explorer",
                                Cmd::DefaultApp,
                                crate::replace::is_on(),
                                true,
                            ),
                        ],
                    ),
                    M::Item("Reopen closed tab\tCtrl+Shift+T", Cmd::Reopen, false, !self.closed.is_empty()),
                    M::Item("New window\tCtrl+N", Cmd::NewWindow, false, true),
                    M::Item("Properties\tAlt+Enter", Cmd::Properties, false, true),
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
            Cmd::Filter(n) => {
                if let Some((by, names)) = self.filter_menu.take()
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
                }
            }
            Cmd::NoFilter => {
                self.tab().filter = None;
                self.rearrange(self.cur);
            }
            Cmd::CloseOne(i) => self.close_tab(i),
            Cmd::CloseOthers(i) => {
                for k in (0..self.tabs.len()).rev().filter(|k| *k != i).collect::<Vec<_>>() {
                    self.close_tab(k);
                }
            }
            Cmd::CloseRight(i) => {
                for k in (i + 1..self.tabs.len()).rev() {
                    self.close_tab(k);
                }
            }
            Cmd::Duplicate(i) => {
                let p = self.tabs[i].loc.path.clone();
                self.open_tab(&p, true);
            }
            Cmd::Reopen => {
                if let Some(p) = self.closed.pop() {
                    self.open_tab(&p, true);
                }
            }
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
                let v = match c {
                    Cmd::NavLibraries => &mut s.nav_libraries,
                    Cmd::NavNetwork => &mut s.nav_network,
                    _ => &mut s.nav_pc,
                };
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
            Cmd::NetSettings => {
                shell::run("control.exe", "/name Microsoft.NetworkAndSharingCenter /page Advanced", "", "open")
            }
            Cmd::NetCentre => shell::run("control.exe", "/name Microsoft.NetworkAndSharingCenter", "", "open"),
            Cmd::Printers => shell::run("ms-settings:printers", "", "", "open"),
            Cmd::RemoteDesktop => shell::run("mstsc.exe", "", "", "open"),
            Cmd::DefaultApp => {
                let on = !crate::replace::is_on();
                let h = self.hwnd;
                if on {
                    crate::announce::start(h)
                } else {
                    crate::announce::stop()
                }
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
                let name = (1..)
                    .map(|n| if n == 1 { format!("{stem}{ext}") } else { format!("{stem} ({n}){ext}") })
                    .find(|n| !have.contains(&n.to_lowercase()))
                    .unwrap();
                let member = Some(if at.is_empty() { name.clone() } else { format!("{at}/{name}") });
                let edit = if c == Cmd::NewFolder {
                    archive::Edit { folder: member, ..Default::default() }
                } else {
                    archive::Edit { file: member, ..Default::default() }
                };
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
            Cmd::PasteLink if fs => {
                if let Ok(p) = Pidl::parse(&dir) {
                    self.acts.push(Act::Paste(p, true));
                }
            }
            Cmd::Cut | Cmd::Delete | Cmd::DeleteForever if dir == BACKGROUNDS => {}
            Cmd::Rename if has => self.start_rename(),
            Cmd::Backdrop(s) if has => {
                let p = self.sel_paths();
                self.tab().note = "Setting the background…".into();
                self.backdrop("The desktop background is set.", move || crate::backdrop::apply(&p, s.map(usize::from)));
            }
            Cmd::LockScreen if has => {
                if let [p] = &self.sel_paths()[..] {
                    let p = p.clone();
                    self.tab().note = "Setting the lock screen…".into();
                    self.backdrop("The lock screen picture is set.", move || crate::backdrop::set_lock(&p));
                }
            }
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
                self.operate(
                    Op::Zip { zip, edit: archive::Edit { drop, ..Default::default() }, ask, made: vec![] },
                    false,
                );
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
            Cmd::Recent(n) => {
                if let Some(q) = self.recent.get(n as usize).cloned() {
                    self.set_query(&q);
                }
            }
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
            Cmd::Versions => {
                if let [p] = &self.sel_paths()[..] {
                    self.acts.push(Act::Versions(p.clone()));
                }
            }
            Cmd::Pack(ext) if has && real => {
                let p = self.sel_paths();
                self.tab().note = "Making the archive…".into();
                work::make(self.tx.clone(), dir, true, move || crate::info::pack(&p, ext).map(|z| vec![z]));
            }
            Cmd::Jump(n) => self.jump(n),
            Cmd::LeftOut => {
                let v = self.tabs[self.cur]
                    .loc
                    .crumbs()
                    .into_iter()
                    .take(self.left_out)
                    .rev()
                    .map(|(n, p)| Row::new(&n.replace('&', "&&"), Kind::Path(p)).glyph("\u{E8B7}"))
                    .collect();
                let p = self.below(c);
                self.acts.push(Act::Places(v, p));
            }
            Cmd::Typed => {
                let v: Vec<Row> =
                    shell::typed().iter().map(|p| Row::new(&p.replace('&', "&&"), Kind::Path(p.clone()))).collect();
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
            Cmd::CopyAddress => {
                shell::clip_text(&if dir.starts_with("::") { self.tabs[self.cur].title.clone() } else { dir })
            }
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
            Cmd::Undo => {
                if let Some(u) = self.undo.pop() {
                    self.begin(Op::Undo(u), OpKind::Undo, false, dir);
                }
            }
            Cmd::Redo => {
                if let Some(u) = self.redo.pop() {
                    self.begin(Op::Undo(u), OpKind::Redo, false, dir);
                }
            }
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
                let p = if link {
                    let q = p.clone();
                    work::within(1500, move || link_target(&q)).flatten().unwrap_or(p)
                } else {
                    p
                };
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
            Cmd::Extract if has && real && self.sel_paths().iter().all(|p| p.to_lowercase().ends_with(".zip")) => {
                self.sel_paths().into_iter().for_each(|p| self.unzip(p))
            }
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
    pub(super) fn cmd_at(&mut self, c: Cmd, p: &str) {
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
            Cmd::PinHome => {
                if let Ok(d) = pidl {
                    self.acts.push(Act::Verb(vec![d], "pintohome"));
                }
            }
            Cmd::Copy | Cmd::Cut => {
                if let Ok(d) = pidl {
                    self.acts.push(Act::Clip(vec![d], c == Cmd::Cut));
                }
            }
            Cmd::Rename => self.rename_node(p),
            Cmd::Delete => {
                if let Ok(d) = pidl {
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
                }
            }
            Cmd::PasteInto => self.paste_to(
                p.to_string(),
                self.tabs[self.cur].zip_here().is_some() || p.to_lowercase().ends_with(".zip"),
            ),
            _ => self.cmd(c),
        }
    }
    /// Go to an item's folder and pick the item there.
    pub(super) fn show_item(&mut self, p: &str) {
        if let Some((d, n)) = shell::split(p) {
            self.go(&d);
            self.tab().pending = Some((vec![n], false));
        }
    }
    pub(super) fn verb(&mut self, v: &'static str) {
        let p = self.sel_pidls();
        self.acts.push(Act::Verb(p, v));
    }

    // ---------------------------------------------------------- text boxes
}
