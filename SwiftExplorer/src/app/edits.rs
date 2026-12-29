//! The text boxes: address, search and names.
use super::*;

impl App {
    pub(super) fn make_edits(&mut self) {
        unsafe {
            let inst = GetModuleHandleW(None).unwrap_or_default();
            for slot in [E_ADDR, E_FIND, E_NAME, E_OTHER] {
                let id = if slot == E_OTHER { E_NAME } else { slot };
                let style = WS_CHILD
                    | WINDOW_STYLE(ES_AUTOHSCROLL as u32)
                    | if id == E_FIND { WS_VISIBLE } else { WINDOW_STYLE(0) }
                    | if slot == E_OTHER { WINDOW_STYLE(ES_CENTER as u32) } else { WINDOW_STYLE(0) };
                let h = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("EDIT"),
                    w!(""),
                    style,
                    0,
                    0,
                    10,
                    10,
                    Some(self.hwnd),
                    Some(HMENU(id as _)),
                    Some(inst.into()),
                    None,
                )
                .unwrap_or_default();
                let _ = SetWindowSubclass(h, Some(edit_proc), id, self.hwnd.0 as usize);
                self.edits[slot] = h;
            }
            let _ = SHAutoComplete(self.edits[E_ADDR], SHACF_FILESYS_DIRS);
            SendMessageW(self.edits[E_FIND], EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(w!("Search").0 as isize)));
        }
        self.style_edits();
    }
    pub(super) fn style_edits(&mut self) {
        unsafe {
            let _ = DeleteObject(self.font.into());
            let _ = DeleteObject(self.brush.into());
            let c = self.theme.field;
            self.brush = CreateSolidBrush(COLORREF((c & 0xff) << 16 | c & 0xff00 | (c >> 16) & 0xff));
            self.font = CreateFontW(
                -(12.5 * self.scale).round() as i32,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                w!("Segoe UI Variable Text"),
            );
            for id in [E_ADDR, E_FIND, E_NAME, E_OTHER] {
                SendMessageW(self.edits[id], WM_SETFONT, Some(WPARAM(self.font.0 as usize)), Some(LPARAM(1)));
                let _ = SetWindowTheme(
                    self.edits[id],
                    if self.theme.dark { w!("DarkMode_Explorer") } else { w!("Explorer") },
                    PCWSTR::null(),
                );
            }
        }
    }
    pub(super) fn put_edit(&mut self, id: usize, q: R) {
        let (x, y, w, h) = crate::gfx::text_box(q, self.scale, self.font);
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
    /// Have the name box that writes from the middle, as names under icons do,
    /// or the one that writes from the left. A box cannot change that later.
    pub(super) fn pick_name_box(&mut self, middle: bool) {
        let is = unsafe { GetWindowLongW(self.edits[E_NAME], GWL_STYLE) } & ES_CENTER != 0;
        if is != middle {
            self.edits.swap(E_NAME, E_OTHER);
        }
    }
    /// `q` goes 3 beyond the name on either side.
    pub fn place_rename(&mut self, q: R) {
        self.put_edit(E_NAME, q.inset(3.0, 0.0));
        let k = |v: f32| (v * self.scale).round() / self.scale;
        let q = q.inset(-2.0, -2.0);
        let (g, q) = (self.gfx.as_ref().unwrap(), r(k(q.x), k(q.y), k(q.w), k(q.h)));
        g.round(q, 3.0, self.theme.field);
        g.frame(q, 3.0, self.theme.accent, 1.0);
    }
    pub(super) fn set_text(&self, id: usize, s: &str) {
        unsafe {
            let _ = SetWindowTextW(self.edits[id], PCWSTR(wide(s).as_ptr()));
        }
    }
    pub(super) fn get_text(&self, id: usize) -> String {
        let mut b = vec![0u16; 4096];
        let n = unsafe { GetWindowTextW(self.edits[id], &mut b) };
        String::from_utf16_lossy(&b[..n.max(0) as usize])
    }
    pub(super) fn end_edits(&mut self) {
        self.addr_open = false;
        self.renaming = None;
        self.renaming_node = None;
        unsafe {
            let _ = ShowWindow(self.edits[E_ADDR], SW_HIDE);
            let _ = ShowWindow(self.edits[E_NAME], SW_HIDE);
        }
        self.redraw();
    }
    pub(super) fn start_rename(&mut self) {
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
        let under = matches!(self.tab().look.view, View::ExtraLarge | View::Large | View::Medium);
        self.pick_name_box(under);
        self.set_text(E_NAME, &name);
        // Select the name without its extension.
        let end = if dir || !self.set.ext {
            -1
        } else {
            name.rfind('.').filter(|&p| p > 0).map_or(-1, |p| name[..p].encode_utf16().count() as isize)
        };
        unsafe {
            let _ = ShowWindow(self.edits[E_NAME], SW_SHOW);
        }
        self.edit_sel = Some((E_NAME, end));
        self.acts.push(Act::Focus(self.edits[E_NAME]));
        self.redraw();
    }
    pub(super) fn commit_rename(&mut self, then: i32) {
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
                self.acts.push(Act::Message(format!(
                    "A file name can't contain {bad}\n\nThese characters aren't allowed: \\ / : * ? \" < > |"
                )));
                return;
            }
            // The hidden extension, if any. Home shows names as Windows does, so look at the file.
            let real = |j: usize| {
                t.virt
                    .get(j)
                    .filter(|v| v.is_fs && !v.folder)
                    .and_then(|v| shell::split(&v.parse))
                    .map_or_else(|| t.list.leaf(j), |x| x.1)
            };
            let ext = |j: usize| {
                if t.virt.is_empty() || t.is_folder(j) {
                    String::from_utf16_lossy(t.list.ext16(j))
                } else {
                    let n = real(j);
                    n.rfind('.').filter(|&p| p > 0).map_or(String::new(), |p| n[p..].to_string())
                }
            };
            let suffix = real(i).strip_prefix(&shown).unwrap_or_default().to_string();
            // What the item will be known by, so that it stays selected if it still is.
            let known = |j: usize, n: &str| {
                let old = t.id(j);
                let new = format!("{}{n}", &old[..old.rfind('\\').map_or(0, |p| p + 1)]);
                (old, new)
            };
            let sel = t.selected();
            if let Some((zip, members)) = self.sel_members() {
                let many = members.len() > 1;
                let stem = new
                    .rfind('.')
                    .filter(|&p| self.set.ext && p > 0 && !t.is_folder(i))
                    .map_or(new.as_str(), |p| &new[..p]);
                let to: Vec<String> = sel
                    .iter()
                    .enumerate()
                    .map(
                        |(k, &j)| if many { format!("{stem} ({}){}", k + 1, ext(j)) } else { format!("{new}{suffix}") },
                    )
                    .collect();
                let taken = (0..t.list.len())
                    .filter(|j| !sel.contains(j))
                    .any(|j| to.iter().any(|n| n.to_lowercase() == t.list.name(j).to_lowercase()));
                if taken {
                    self.acts.push(Act::Message(format!(
                        "\u{201C}{}\u{201D} is already used here\n\nChoose another name.",
                        to[0]
                    )));
                    return;
                }
                let made = to.iter().map(|n| shell::join(&t.loc.path, n)).collect();
                let renamed = sel.iter().zip(&to).map(|(&j, n)| known(j, n)).collect();
                let edit = archive::Edit { rename: members.into_iter().zip(to).collect(), ..Default::default() };
                self.tab().renamed = renamed;
                return self.operate(Op::Zip { zip, edit, ask: vec![], made }, false);
            }
            let mut renamed = vec![];
            let items: Vec<(Pidl, String)> = if sel.len() > 1 && t.sel[i] {
                // Several items: "name (1)", "name (2)", each keeping its extension.
                let stem = new
                    .rfind('.')
                    .filter(|&p| self.set.ext && p > 0 && !t.is_folder(i))
                    .map_or(new.as_str(), |p| &new[..p])
                    .to_string();
                // One by one: a file that has gone must not shift the names of the others.
                let at = |j: usize| Pidl::parse(&t.path(j)).ok().or_else(|| t.virt.get(j).map(|v| v.pidl.clone()));
                sel.iter()
                    .filter_map(|&j| Some((j, at(j)?)))
                    .enumerate()
                    .map(|(k, (j, p))| {
                        let n = format!("{stem} ({}){}", k + 1, ext(j));
                        renamed.push(known(j, &n));
                        (p, n)
                    })
                    .collect()
            } else {
                renamed.push(known(i, &format!("{new}{suffix}")));
                Pidl::parse(&t.path(i))
                    .ok()
                    .or_else(|| t.virt.get(i).map(|v| v.pidl.clone()))
                    .map(|p| (p, format!("{new}{suffix}")))
                    .into_iter()
                    .collect()
            };
            self.tab().renamed = renamed;
            self.operate(Op::Rename(items), false);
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
    pub(super) fn edit_event(&mut self, id: usize, key: usize) {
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
                    let q = self
                        .hits
                        .iter()
                        .rev()
                        .find(|h| h.1 == Hit::Cmd(Cmd::MenuSearch))
                        .map_or(r(self.addr_rect.right() + 8.0, self.addr_rect.y, 0.0, self.addr_rect.h), |h| h.0);
                    let p = self.to_screen(q.x, q.bottom() + 2.0);
                    self.acts.push(Act::Rows(v, p));
                }
            }
            (E_FIND, VK_DOWN) => self.acts.push(Act::Focus(self.hwnd)),
            _ => {}
        }
    }
}

pub(super) unsafe extern "system" fn edit_proc(
    h: HWND,
    m: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    parent: usize,
) -> LRESULT {
    unsafe {
        let post = |k: usize| {
            let _ = PostMessageW(Some(HWND(parent as _)), WM_EDIT, WPARAM(id), LPARAM(k as isize));
        };
        let k = VIRTUAL_KEY(wp.0 as u16);
        match m {
            WM_KEYDOWN
                if matches!(k, VK_RETURN | VK_ESCAPE | VK_TAB)
                    || matches!(k, VK_DOWN | VK_F6) && id == E_FIND
                    || k == VK_F6 && id == E_ADDR =>
            {
                post(wp.0);
                return LRESULT(0);
            }
            WM_KEYDOWN if k == VK_A && GetKeyState(VK_CONTROL.0 as i32) < 0 => {
                SendMessageW(h, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                return LRESULT(0);
            }
            WM_CHAR if matches!(wp.0, 1 | 9 | 13 | 27) => return LRESULT(0),
            WM_GETOBJECT => crate::access::name_box(
                h,
                match id {
                    E_ADDR => "Address",
                    E_FIND => "Search this folder",
                    _ => "New name",
                },
            ),
            WM_KILLFOCUS if id != E_FIND => post(0),
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(h, Some(edit_proc), id);
            }
            _ => {}
        }
        DefSubclassProc(h, m, wp, lp)
    }
}
