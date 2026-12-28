//! Dropping onto the window.
use super::*;

#[implement(IDropTarget, Agile = false)]
pub(super) struct Drops {
    hwnd: HWND,
    helper: Option<IDropTargetHelper>,
    data: RefCell<Option<IDataObject>>,
    /// Folder under the pointer, its own shell drop target, and the last effect.
    over: RefCell<Option<(String, IDropTarget)>>,
    effect: std::cell::Cell<DROPEFFECT>,
    right: std::cell::Cell<bool>,
    /// The tab or folder of the tree under the pointer, since when, and whether it was opened for that.
    rest: RefCell<Option<(Hit, std::time::Instant, bool)>>,
}

// Safety: created, registered and called only on the UI thread; OLE marshals
// calls from other processes to the thread that registered the target.
unsafe impl Send for Drops {}
unsafe impl Sync for Drops {}

impl Drops {
    pub(super) fn new(hwnd: HWND) -> Drops {
        Drops {
            hwnd,
            helper: unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) }.ok(),
            data: Default::default(),
            over: Default::default(),
            effect: std::cell::Cell::new(DROPEFFECT_NONE),
            right: Default::default(),
            rest: Default::default(),
        }
    }
}

impl Drops_Impl {
    fn track(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, eff: *mut DROPEFFECT) {
        let mut p = POINT { x: pt.x, y: pt.y };
        let to = with(|a| {
            unsafe {
                let _ = ScreenToClient(a.hwnd, &mut p);
            }
            let (x, y) = (p.x as f32 / a.scale, p.y as f32 / a.scale);
            // Resting on a closed folder of the tree opens it, on a tab shows it.
            let on = match a.target(x, y) {
                Some(Hit::Node(i) | Hit::NodeArrow(i)) => Some(Hit::Node(i)),
                Some(h @ Hit::Tab(_)) => Some(h),
                _ => None,
            };
            let mut rest = self.rest.borrow_mut();
            if rest.as_ref().map(|r| &r.0) != on.as_ref() {
                *rest = on.map(|h| (h, std::time::Instant::now(), false));
            } else if let Some((h, since, done)) = &mut *rest
                && !*done
                && since.elapsed().as_millis() > if matches!(h, Hit::Tab(_)) { 500 } else { 900 }
            {
                *done = true;
                match *h {
                    Hit::Tab(i) if i != a.cur => a.switch(i),
                    Hit::Node(i) if a.tree.get(i).is_some_and(|n| n.can_open && !n.open) => a.toggle_node(i),
                    _ => {}
                }
            }
            drop(rest);
            if matches!(a.target(x, y), Some(Hit::Tree | Hit::Node(_) | Hit::NodeArrow(_))) {
                let i = a.items;
                a.tree_scroll += if y < i.y + 20.0 {
                    -8.0
                } else if y > i.y + a.tree_h - 20.0 {
                    8.0
                } else {
                    0.0
                };
                a.redraw();
            }
            // Scroll when hovering near the top or bottom of the list.
            let i = a.items;
            if x > i.x && x < i.right() {
                let d = if y > i.y && y < i.y + 24.0 {
                    -10.0
                } else if y > i.bottom() - 24.0 && y < i.bottom() {
                    10.0
                } else {
                    0.0
                };
                if d != 0.0 {
                    let s = (a.tabs[a.cur].scroll + d).max(0.0);
                    a.tab().scroll = s;
                    a.redraw();
                }
            }
            a.drop_target(x, y)
        })
        .flatten();
        let allowed = unsafe { *eff };
        let same = self.over.borrow().as_ref().map(|o| &o.0) == to.as_ref();
        let to_home = to.as_deref() == Some(HOME);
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
        // On Home: folders are pinned there.
        if self.over.borrow().as_ref().is_some_and(|o| o.0 == HOME) || to_home {
            e = if allowed.contains(DROPEFFECT_LINK) && !self.folders().is_empty() {
                DROPEFFECT_LINK
            } else {
                DROPEFFECT_NONE
            };
        } else if let Some((_, dt)) = &*self.over.borrow() {
            e = allowed;
            if unsafe { dt.DragOver(keys, *pt, &mut e) }.is_err() {
                e = DROPEFFECT_NONE;
            }
        }
        self.effect.set(e);
        unsafe { *eff = e };
    }
    /// The folders among what is dragged.
    fn folders(&self) -> Vec<String> {
        self.data
            .borrow()
            .as_ref()
            .map_or(vec![], shell::files_of)
            .into_iter()
            .filter(|p| there(p, |m| m.is_dir()))
            .collect()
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
    fn DragEnter(
        &self,
        d: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        eff: *mut DROPEFFECT,
    ) -> Result<()> {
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
        let may = unsafe { *eff };
        self.track(keys, pt, eff);
        let e = self.effect.get();
        let Some(d) = d.as_ref() else { return Ok(()) };
        if let Some(h) = &self.helper {
            unsafe {
                let _ = h.Drop(d, &POINT { x: pt.x, y: pt.y }, e);
            }
        }
        let home = with(|a| {
            let mut p = POINT { x: pt.x, y: pt.y };
            let _ = unsafe { ScreenToClient(a.hwnd, &mut p) };
            a.drop_target(p.x as f32 / a.scale, p.y as f32 / a.scale).as_deref() == Some(HOME)
        }) == Some(true);
        let over = self.over.borrow_mut().take();
        if home {
            let p: Vec<Pidl> = self.folders().iter().filter_map(|f| Pidl::parse(f).ok()).collect();
            unsafe { *eff = DROPEFFECT_NONE };
            with(|a| {
                a.drop_on = None;
                // One at a time, as the entry only exists for one.
                p.into_iter().for_each(|p| a.acts.push(Act::Verb(vec![p], "pintohome")));
            });
            let _ = unsafe { PostMessageW(Some(self.hwnd), WM_WORK, WPARAM(0), LPARAM(0)) };
        } else if let Some((to, dt)) = over {
            let files = shell::files_of(d);
            let plain = there(&to, |m| m.is_dir()) && !shell::is_fonts(&to);
            let zip = !plain && archive::inside(&to).is_some();
            let names = if zip || plain && files.is_empty() { shell::names_of(d) } else { vec![] };
            let cut = e == DROPEFFECT_MOVE;
            // Into the bin: as if by the Delete key, so it can be undone.
            if to == RECYCLE && !files.is_empty() && cut {
                unsafe {
                    let _ = dt.DragLeave();
                    *eff = DROPEFFECT_NONE;
                }
                let items: Vec<Pidl> = files.iter().filter_map(|f| Pidl::parse(f).ok()).collect();
                with(|a| {
                    a.operate(Op::Delete { items, permanent: false }, false);
                    a.drop_on = None;
                });
                return Ok(());
            }
            let stays = names.iter().all(|n| shell::split(n).is_some_and(|(d, _)| d.eq_ignore_ascii_case(&to)));
            if self.right.get() && plain && !files.is_empty() && may.contains(DROPEFFECT_MOVE) {
                unsafe {
                    let _ = dt.DragLeave();
                    *eff = DROPEFFECT_NONE;
                }
                // Asked once the drag has ended; the source is still waiting now.
                with(|a| a.acts.push(Act::Dropped { files, to, pt: POINT { x: pt.x, y: pt.y } }));
                unsafe {
                    let _ = PostMessageW(Some(self.hwnd), WM_WORK, WPARAM(0), LPARAM(0));
                }
            } else if !self.right.get() && (cut || e == DROPEFFECT_COPY) && archive::mine(&names, zip, cut) {
                unsafe {
                    let _ = dt.DragLeave();
                    *eff = DROPEFFECT_NONE;
                }
                if !stays {
                    with(|a| a.operate(Op::Take { items: names, to, cut }, false));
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
