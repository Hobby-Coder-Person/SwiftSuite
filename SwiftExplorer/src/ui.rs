//! Painting. Each frame also records what is where in `hits`, and mouse code
//! looks targets up there, so drawing and clicking cannot disagree.
use crate::app::*;
use crate::cloud::CloudState;
use crate::engine;
use crate::gfx::{F, R, r};
use crate::model::*;
use crate::preview::Preview;
use crate::work::Job;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};

pub const TITLE_H: f32 = 40.0;
pub const NAV_H: f32 = 46.0;
pub const CMD_H: f32 = 44.0;
pub const STATUS_H: f32 = 26.0;
pub const HEAD_H: f32 = 30.0;
const CAP_W: f32 = 46.0;
/// What needs attention.
const BAD: u32 = 0xffd13438;

impl App {
    pub fn paint(&mut self) {
        let mut ps = PAINTSTRUCT::default();
        unsafe { BeginPaint(self.hwnd, &mut ps) };
        let (w, h) = self.client;
        let mut said = false;
        let mut g = self.gfx.take().unwrap();
        g.scale = self.scale;
        let epoch = g.epoch;
        if g.begin(self.hwnd, w.max(1), h.max(1), self.theme.back).is_ok() {
            self.hits.clear();
            self.images_wanted = 0;
            self.gfx = Some(g);
            self.draw(w as f32 / self.scale, h as f32 / self.scale);
            g = self.gfx.take().unwrap();
            g.end();
            said = crate::access::on();
        }
        if g.epoch != epoch {
            self.images.clear();
            self.preview_bmp = None;
            self.pages.clear();
            self.redraw();
        }
        self.gfx = Some(g);
        unsafe {
            let _ = EndPaint(self.hwnd, &ps);
        }
        if said {
            self.describe();
        }
    }

    /// Tell assistive tools what is on screen.
    fn describe(&self) {
        use crate::access::{Item, Role, id, publish};
        let t = &self.tabs[self.cur];
        let around = |want: fn(&Hit) -> bool| {
            self.hits
                .iter()
                .filter(|h| want(&h.1))
                .map(|h| h.0)
                .reduce(|a, b| {
                    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
                    r(x, y, a.right().max(b.right()) - x, a.bottom().max(b.bottom()) - y)
                })
                .unwrap_or_default()
        };
        let (tabs, tree, list) = (id("tabs"), id("tree"), id("list"));
        let mut v = vec![
            Item::new("tabs", 0, Role::TabBar, "Tabs", around(|h| matches!(h, Hit::Tab(_)))),
            Item::new("tree", 0, Role::Tree, "Navigation pane", around(|h| matches!(h, Hit::Tree))),
            Item::new("list", 0, Role::List, "Items view", self.items),
        ];
        let focused = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() } == self.hwnd;
        for (q, h) in &self.hits {
            if q.w <= 1.0 || q.h <= 1.0 {
                continue;
            }
            let b = |k: &str, n: &str| Item::new(k, 0, Role::Button, n, *q);
            let i = match h {
                Hit::Tab(i) => Item {
                    parent: tabs,
                    role: Role::Tab,
                    selected: Some(*i == self.cur),
                    ..b(&format!("tab{}", self.tabs[*i].id), &self.tabs[*i].title)
                },
                Hit::TabClose(i) => {
                    b(&format!("tabx{}", self.tabs[*i].id), &format!("Close tab {}", self.tabs[*i].title))
                }
                Hit::Min => Item { sys: 0xF020, ..b("min", "Minimise") },
                Hit::Max => Item {
                    sys: if self.maximized { 0xF120 } else { 0xF030 },
                    ..b("max", if self.maximized { "Restore" } else { "Maximise" })
                },
                Hit::Close => Item { sys: 0xF060, ..b("close", "Close") },
                Hit::Crumb(p) => b(
                    &format!("crumb{p}"),
                    &t.loc.crumbs().into_iter().find(|c| c.1 == *p).map_or(String::new(), |c| c.0),
                ),
                Hit::CrumbMenu(p) => b(&format!("crumbs{p}"), "Folders inside"),
                Hit::Address => b("address", "Address"),
                Hit::Cmd(c) => b(&format!("cmd{c:?}"), crate::app::cmd_name(*c).unwrap_or("Command")),
                Hit::Node(i) => Item {
                    parent: tree,
                    role: Role::Node,
                    open: self.tree[*i].can_open.then_some(self.tree[*i].open),
                    selected: Some(self.tree[*i].path.eq_ignore_ascii_case(&t.loc.path)),
                    ..b(&format!("node{}", self.tree[*i].path), &self.tree[*i].label)
                },
                Hit::NodeArrow(i) => Item {
                    parent: id(&format!("node{}", self.tree[*i].path)),
                    ..b(&format!("arrow{}", self.tree[*i].path), if self.tree[*i].open { "Collapse" } else { "Expand" })
                },
                Hit::Item(p) => {
                    let Some(k) = t.at(*p) else { continue };
                    let help = self.about(k).split_once('\n').map_or(String::new(), |x| x.1.replace('\n', ", "));
                    Item {
                        parent: list,
                        role: Role::Item,
                        selected: Some(t.sel[k]),
                        focus: focused && t.focus == *p && (self.keys || t.sel[k]),
                        help,
                        place: Some((*p as i32 + 1, t.order.len() as i32)),
                        ..b(&format!("item{}", t.list.name(k)), &self.display_name(k))
                    }
                }
                Hit::Check(p) => Item {
                    parent: list,
                    role: Role::Check,
                    selected: Some(t.is_sel(*p)),
                    ..b(&format!("tick{p}"), "Select")
                },
                Hit::Group(g) => Item {
                    parent: list,
                    ..b(&format!("group{g}"), &format!("{}, {} items", t.groups[*g].0, t.groups[*g].1.len))
                },
                Hit::GroupArrow(g) => Item {
                    parent: list,
                    ..b(
                        &format!("fold{g}"),
                        if t.folded.contains(&t.groups[*g].0) { "Expand group" } else { "Collapse group" },
                    )
                },
                Hit::Column(c) => Item { role: Role::Heading, ..b(&format!("col{}", c.key()), c.title()) },
                Hit::ColumnFilter(c) => b(&format!("filter{}", c.key()), &format!("Filter by {}", c.title())),
                _ => continue,
            };
            v.push(i);
        }
        if let Some((s, x, y)) = &self.tip {
            v.push(Item::new("tip", 0, Role::Text, s, r(*x, *y, 100.0, 20.0)));
        }
        v.push(Item::new(
            "status",
            0,
            Role::Text,
            &self.status,
            r(0.0, self.client.1 as f32 / self.scale - STATUS_H, 400.0, STATUS_H),
        ));
        publish(self.hwnd, &format!("{} - SwiftExplorer", t.title), self.scale, v);
    }

    /// A small box with a few words beside the pointer.
    fn draw_words(&mut self, w: f32, h: f32) {
        let Some((s, x, y)) = self.tip.clone() else { return };
        let lines: Vec<&str> = s.lines().collect();
        let bw = lines.iter().map(|l| self.g().measure(l, F::SmallLeft)).fold(0.0, f32::max).min(w * 0.7) + 18.0;
        let bh = lines.len() as f32 * 17.0 + 12.0;
        let q =
            r((x + 12.0).min(w - bw - 4.0).max(4.0), if y + 22.0 + bh > h { y - bh - 6.0 } else { y + 22.0 }, bw, bh);
        self.g().round(q, 4.0, self.theme.field | 0xff000000);
        self.g().frame(q, 4.0, self.theme.line, 1.0);
        for (k, l) in lines.iter().enumerate() {
            self.g().text(l, r(q.x + 9.0, q.y + 6.0 + k as f32 * 17.0, bw - 12.0, 17.0), F::SmallLeft, self.theme.text);
        }
    }

    pub fn g(&self) -> &crate::gfx::Gfx {
        self.gfx.as_ref().unwrap()
    }
    fn hot(&self, h: &Hit) -> bool {
        self.hover.as_ref() == Some(h)
    }
    fn hit(&mut self, q: R, h: Hit) {
        self.hits.push((q, h));
    }

    /// Clickable only where visible inside a scrolled area.
    fn hit_in(&mut self, q: R, clip: R, h: Hit) {
        let (x, y) = (q.x.max(clip.x), q.y.max(clip.y));
        self.hit(r(x, y, (q.right().min(clip.right()) - x).max(0.0), (q.bottom().min(clip.bottom()) - y).max(0.0)), h);
    }

    fn button(&mut self, q: R, glyph: &str, label: &str, h: Hit, on: bool) {
        if on && self.hot(&h) {
            self.g().round(q, 4.0, self.theme.hover);
        }
        let c = if on { self.theme.text } else { self.theme.sub & 0x66ffffff };
        if label.is_empty() {
            self.g().text(glyph, q, F::Icon, c);
        } else {
            self.g().text(glyph, r(q.x + 4.0, q.y, 28.0, q.h), F::Icon, c);
            self.g().text(label, r(q.x + 34.0, q.y, q.w - 38.0, q.h), F::Left, c);
        }
        if on {
            self.hit(q, h);
        }
    }

    fn draw(&mut self, w: f32, h: f32) {
        self.draw_title(w);
        self.draw_nav(w);
        self.draw_cmds(w);
        let top = TITLE_H + NAV_H + CMD_H;
        let low = if self.set.status { STATUS_H } else { 0.0 };
        let bottom = h - low;
        let nav = if self.set.nav_pane { self.set.nav_w.min(w * 0.5) } else { 0.0 };
        let side = if self.set.side != Side::None { self.set.side_w.min(w * 0.45) } else { 0.0 };
        self.content = r(nav, top, (w - nav - side).max(50.0), (bottom - top).max(20.0));
        self.g().fill(r(0.0, top, w, bottom - top), self.theme.panel);
        self.draw_view();
        if nav > 0.0 {
            self.draw_tree(r(0.0, top, nav, bottom - top));
        }
        if side > 0.0 {
            self.draw_side(r(w - side, top, side, bottom - top));
        }
        self.draw_status(r(0.0, bottom, w, low));
        self.draw_words(w, h);
        if let Some(b) = self.band {
            let c = self.theme.accent;
            self.g().fill(b, c & 0x00ffffff | 0x30000000);
            self.g().frame(b, 0.0, c, 1.0);
        }
    }

    pub fn tab_w(&self) -> f32 {
        ((self.client.0 as f32 / self.scale - CAP_W * 3.0 - 90.0) / self.tabs.len() as f32).clamp(60.0, 230.0)
    }

    fn draw_title(&mut self, w: f32) {
        let n = self.tabs.len();
        let tw = self.tab_w();
        let end = 8.0 + n as f32 * (tw + 2.0);
        // A dragged tab follows the pointer, above the others.
        let held = if let Drag::Tab(h) = &self.drag
            && h.moving
        {
            Some((h.left(), h.out))
        } else {
            None
        };
        let cur = self.cur;
        for i in (0..n).filter(|&i| i != cur).chain([cur]) {
            let on = i == self.cur;
            let mut x = 8.0 + i as f32 * (tw + 2.0);
            if let (true, Some((left, false))) = (on, held) {
                x = left.clamp(8.0, end - tw - 2.0);
            }
            let q = r(x, 8.0, tw, TITLE_H - 8.0);
            if on {
                self.g().round(r(q.x, q.y, q.w, q.h + 8.0), 8.0, self.theme.bar);
            } else if self.hot(&Hit::Tab(i)) || self.hot(&Hit::TabClose(i)) {
                self.g().round(q.inset(2.0, 2.0), 6.0, self.theme.hover);
            }
            self.hit(q, Hit::Tab(i));
            let t = &self.tabs[i];
            let (title, path, fs) = (t.title.clone(), t.loc.path.clone(), t.loc.fs);
            self.folder_icon(&path, fs, r(q.x + 10.0, q.y + 8.0, 16.0, 16.0));
            self.g().text(
                &title,
                r(q.x + 34.0, q.y, tw - 64.0, q.h),
                F::Left,
                if on { self.theme.text } else { self.theme.sub },
            );
            let c = r(q.right() - 28.0, q.y + 6.0, 20.0, 20.0);
            if self.hot(&Hit::TabClose(i)) {
                self.g().round(c, 4.0, self.theme.hover);
            }
            self.g().text("\u{E8BB}", c, F::IconSmall, self.theme.sub);
            self.hit(c, Hit::TabClose(i));
            if on && held.is_some_and(|h| h.1) {
                // On its way to another window.
                self.g().fill(q, self.theme.back & 0xffffff | 0x99000000);
            }
        }
        if let Some(k) = self.drop_tab {
            self.g().round(r(6.0 + k as f32 * (tw + 2.0), 10.0, 3.0, TITLE_H - 14.0), 1.5, self.theme.accent);
        }
        self.button(r(end + 4.0, 10.0, 28.0, 26.0), "\u{E710}", "", Hit::Cmd(Cmd::NewTab), true);
        let max = if self.maximized { "\u{E923}" } else { "\u{E922}" };
        for (k, (gl, hh)) in [("\u{E921}", Hit::Min), (max, Hit::Max), ("\u{E8BB}", Hit::Close)].into_iter().enumerate()
        {
            let q = r(w - CAP_W * (3 - k) as f32, 0.0, CAP_W, 32.0);
            let hot = self.hot(&hh);
            let close = hh == Hit::Close;
            if hot {
                self.g().fill(q, if close { 0xffc42b1c } else { self.theme.hover });
            }
            self.g().text(gl, q, F::IconSmall, if hot && close { 0xffffffff } else { self.theme.text });
            self.hit(q, hh);
        }
    }

    fn draw_nav(&mut self, w: f32) {
        let y = TITLE_H;
        self.g().fill(r(0.0, y, w, NAV_H + CMD_H), self.theme.bar);
        let t = &self.tabs[self.cur];
        let (b, f, u) = (!t.back.is_empty(), !t.fwd.is_empty(), t.loc.parent().is_some());
        let by = y + 6.0;
        for (k, (gl, c, on)) in [
            ("\u{E72B}", Cmd::Back, b),
            ("\u{E72A}", Cmd::Forward, f),
            ("\u{E74A}", Cmd::Up, u),
            ("\u{E72C}", Cmd::Refresh, true),
        ]
        .into_iter()
        .enumerate()
        {
            self.button(r(8.0 + k as f32 * 40.0, by, 36.0, 34.0), gl, "", Hit::Cmd(c), on);
        }
        let sw = (w * 0.24).clamp(140.0, 300.0);
        let addr = r(174.0, by + 1.0, (w - 174.0 - sw - 20.0).max(80.0), 32.0);
        let find = r(addr.right() + 8.0, by + 1.0, sw, 32.0);
        for q in [addr, find] {
            self.g().round(q, 4.0, self.theme.field);
            self.g().frame(q, 4.0, self.theme.line, 1.0);
        }
        self.addr_rect = addr;
        self.hit(addr, Hit::Address);
        if !self.addr_open {
            let t = &self.tabs[self.cur];
            let (path, fs) = (t.loc.path.clone(), t.loc.fs);
            let crumbs = t.loc.crumbs();
            self.folder_icon(&path, fs, r(addr.x + 10.0, addr.y + 8.0, 16.0, 16.0));
            let widths: Vec<f32> = crumbs.iter().map(|c| self.g().measure(&c.0, F::Left).min(260.0) + 14.0).collect();
            // Drop leading segments until the rest fits, as Explorer does.
            let room = addr.w - 86.0;
            let mut first = 0;
            while first + 1 < crumbs.len() && widths[first..].iter().map(|w| w + 18.0).sum::<f32>() > room {
                first += 1;
            }
            let mut x = addr.x + 34.0;
            self.left_out = first;
            if first > 0 {
                let q = r(x, addr.y + 3.0, 26.0, 26.0);
                self.button(q, "\u{E712}", "", Hit::Cmd(Cmd::LeftOut), true);
                x = q.right();
            }
            for i in first..crumbs.len() {
                let q = r(x, addr.y + 3.0, widths[i].min((addr.right() - x - 8.0).max(0.0)), 26.0);
                if self.hot(&Hit::Crumb(crumbs[i].1.clone())) {
                    self.g().round(q, 4.0, self.theme.hover);
                }
                self.g().text(&crumbs[i].0, q.inset(6.0, 0.0), F::Left, self.theme.text);
                self.hit(q, Hit::Crumb(crumbs[i].1.clone()));
                let a = r(q.right(), addr.y + 3.0, 18.0, 26.0);
                if a.right() < addr.right() {
                    let hh = Hit::CrumbMenu(crumbs[i].1.clone());
                    if self.hot(&hh) {
                        self.g().round(a, 4.0, self.theme.hover);
                    }
                    self.g().text("\u{E76C}", a, F::IconSmall, self.theme.sub);
                    self.hit(a, hh);
                }
                x = a.right();
            }
        }
        self.g().text("\u{E721}", r(find.x + 4.0, find.y, 26.0, find.h), F::Icon, self.theme.sub);
        let mut edit = r(find.x + 32.0, find.y + 7.0, find.w - 40.0, 19.0);
        if self.tabs[self.cur].searching {
            edit.w -= 24.0;
            self.button(
                r(find.right() - 28.0, find.y + 4.0, 24.0, 24.0),
                "\u{E711}",
                "",
                Hit::Cmd(Cmd::EndSearch),
                true,
            );
        }
        self.place_edits(r(addr.x + 12.0, addr.y + 7.0, addr.w - 24.0, 19.0), edit);
    }

    fn draw_cmds(&mut self, w: f32) {
        let y = TITLE_H + NAV_H + 5.0;
        let t = &self.tabs[self.cur];
        let (sel, one, fs) = (t.sel_count > 0, t.sel_count == 1, t.writable());
        let zipped = t.zip_here().is_some();
        let paste = self.can_paste && fs;
        let bin = t.loc.path == RECYCLE;
        let backs = t.loc.path == crate::model::BACKGROUNDS;
        let picture =
            t.at(t.focus).is_some_and(|i| t.sel[i] && !t.is_folder(i) && crate::backdrop::is_picture(&t.list.ext(i)))
                && !zipped
                && !bin;
        let any = !t.order.is_empty();
        let some = if sel && t.sel_count <= 500 && t.loc.fs { t.selected() } else { vec![] };
        let all =
            |f: &dyn Fn(&str) -> bool| !some.is_empty() && some.iter().all(|&i| !t.is_folder(i) && f(&t.list.ext(i)));
        let packed = all(&crate::app::is_packed);
        let disc = one && all(&|e| matches!(e, ".iso" | ".img" | ".vhd" | ".vhdx"));
        let pictures = all(&|e| matches!(e, ".jpg" | ".jpeg" | ".png" | ".bmp" | ".tif" | ".tiff"));
        let eject = one
            && t.loc.path == crate::model::THIS_PC
            && t.at(t.focus)
                .filter(|&i| t.sel[i])
                .map(|i| t.path(i))
                .is_some_and(|p| p.len() == 3 && matches!(crate::model::drive_kind(&p), 2 | 5));
        let mut x = 10.0;
        // What has no room goes into the last menu, which always has.
        self.spilled.clear();
        let mut put = |a: &mut App, gl: &str, label: &'static str, c: Cmd, on: bool| {
            let bw = if label.is_empty() { 38.0 } else { a.g().measure(label, F::Left) + 44.0 };
            if c == Cmd::MenuMore || a.spilled.is_empty() && x + bw < w - 102.0 {
                a.button(r(x, y, bw, 34.0), gl, label, Hit::Cmd(c), on);
                x += bw + 2.0;
            } else {
                let name = if label.is_empty() {
                    crate::app::cmd_name(c).and_then(|s| s.split(" (").next()).unwrap_or("")
                } else {
                    label
                };
                a.spilled.push((name, c, on));
            }
        };
        put(self, "\u{E710}", "New", Cmd::MenuNew, fs);
        put(self, "\u{E8C6}", "", Cmd::Cut, sel && !backs);
        put(self, "\u{E8C8}", "", Cmd::Copy, sel);
        put(self, "\u{E77F}", "", Cmd::Paste, paste);
        put(self, "\u{E8AC}", "", Cmd::Rename, (one || sel && fs) && !bin && !backs);
        put(self, "\u{E72D}", "", Cmd::Share, sel && !zipped && !bin);
        put(self, "\u{E74D}", "", Cmd::Delete, sel && !backs);
        put(self, "\u{E8CB}", "Sort", Cmd::MenuSort, true);
        put(self, "\u{E8A9}", "View", Cmd::MenuView, true);
        if self.tabs[self.cur].searching {
            put(self, "\u{E721}", "Search options", Cmd::MenuSearch, true);
        }
        if bin {
            put(self, "\u{E74D}", "Empty Recycle Bin", Cmd::EmptyBin, any);
            if sel {
                put(self, "\u{E777}", "Restore the selected items", Cmd::Verb("undelete"), true)
            } else {
                put(self, "\u{E777}", "Restore all items", Cmd::RestoreAll, any)
            }
        }
        if packed || zipped {
            put(self, "\u{F012}", "Extract all", Cmd::Extract, true);
        }
        if disc {
            put(self, "\u{E958}", "Mount", Cmd::Verb("mount"), true);
        }
        if eject {
            put(self, "\u{F847}", "Eject", Cmd::Verb("eject"), true);
        }
        if backs || one && picture {
            put(self, "\u{E771}", "Set as background", Cmd::Backdrop(None), one);
        }
        if pictures {
            put(self, "\u{E80C}", "Rotate left", Cmd::Verb("rotate270"), true);
            put(self, "\u{E7AD}", "Rotate right", Cmd::Verb("rotate90"), true);
        }
        if self.tabs[self.cur].in_sync {
            let gl = self.drive_here().map_or("\u{E753}", |d| d.glyph().0);
            put(self, gl, "OneDrive", Cmd::MenuCloud, true);
        }
        put(self, "\u{E712}", "", Cmd::MenuMore, true);
        let on = self.set.side == Side::Details;
        let q = r(w - 48.0, y, 38.0, 34.0);
        if on {
            self.g().round(q, 4.0, self.theme.hover);
        }
        self.button(q, "\u{E90C}", "", Hit::Cmd(Cmd::DetailsPane), true);
        self.g().fill(r(0.0, TITLE_H + NAV_H + CMD_H - 1.0, w, 1.0), self.theme.line);
    }

    fn draw_tree(&mut self, q: R) {
        self.g().fill(q, self.theme.back);
        self.g().fill(r(q.right() - 1.0, q.y, 1.0, q.h), self.theme.line);
        self.hit(q, Hit::Tree);
        self.g().clip(q);
        let row = 30.0;
        let total: f32 = self.tree.iter().map(|n| if n.gap { row + 14.0 } else { row }).sum::<f32>() + 16.0;
        self.tree_scroll = self.tree_scroll.clamp(0.0, (total - q.h).max(0.0));
        self.tree_h = q.h;
        let mut y = q.y + 8.0 - self.tree_scroll;
        let here = self.tabs[self.cur].loc.path.to_lowercase();
        for i in 0..self.tree.len() {
            let n = self.tree[i].clone();
            if n.gap {
                self.g().fill(r(q.x + 14.0, y + 6.0, q.w - 28.0, 1.0), self.theme.line);
                y += 14.0;
            }
            if y > q.bottom() {
                break;
            }
            if y + row > q.y {
                let c = r(q.x + 6.0, y, q.w - 13.0, row - 2.0);
                let path_lower = n.path.to_lowercase();
                if path_lower == here || self.drop_on.as_deref() == Some(n.path.as_str()) {
                    self.g().round(c, 4.0, self.theme.sel);
                } else if self.hot(&Hit::Node(i)) || self.hot(&Hit::NodeArrow(i)) {
                    self.g().round(c, 4.0, self.theme.hover);
                }
                self.hit_in(c, q, Hit::Node(i));
                if self.tree_on.as_ref().is_some_and(|t| t.0 == i) {
                    self.g().frame(c, 4.0, self.theme.text & 0x00ffffff | 0x90000000, 1.0);
                }
                let x = c.x + 4.0 + n.depth as f32 * 16.0;
                if n.can_open {
                    let a = r(x, y + 4.0, 18.0, 20.0);
                    self.g().text(if n.open { "\u{E70D}" } else { "\u{E76C}" }, a, F::IconSmall, self.theme.sub);
                    self.hit_in(a, q, Hit::NodeArrow(i));
                }
                self.folder_icon(&n.path, false, r(x + 22.0, y + 6.0, 16.0, 16.0));
                let state = self
                    .drive
                    .as_ref()
                    .filter(|d| !d.root.is_empty() && d.root.eq_ignore_ascii_case(&n.path))
                    .map(|d| d.glyph())
                    .filter(|g| g.0 != "\u{E753}");
                if self.renaming_node.as_deref() == Some(n.path.as_str()) {
                    self.place_rename(r(x + 43.0, y + 4.0, c.right() - x - 47.0, 20.0), false);
                    y += row;
                    continue;
                }
                self.g().text(
                    &n.label,
                    r(x + 46.0, y, c.right() - x - 50.0 - if state.is_some() { 24.0 } else { 0.0 }, row - 2.0),
                    F::Left,
                    self.theme.text,
                );
                if let Some((gl, bad)) = state {
                    self.g().text(
                        gl,
                        r(c.right() - 26.0, y, 20.0, row - 2.0),
                        F::IconSmall,
                        if bad { BAD } else { self.theme.sub },
                    );
                }
            }
            y += row;
        }
        self.g().unclip();
        self.hit(r(q.right() - 4.0, q.y, 8.0, q.h), Hit::TreeEdge);
    }

    fn draw_status(&mut self, q: R) {
        self.watch_drive();
        self.g().fill(q, self.theme.back);
        let t = &self.tabs[self.cur];
        let n = t.order.len();
        let mut s = format!(
            "{} item{}",
            crate::engine::format_size(n as u64 * 1024).trim_end_matches(" KB"),
            if n == 1 { "" } else { "s" }
        );
        if t.sel_count > 0 {
            s += &format!("    |    {} selected", t.sel_count);
            let sel = t.selected();
            if sel.len() < 20000 && sel.iter().all(|&i| !t.is_folder(i) || t.list.entries[i].tag == engine::DIR_SIZED) {
                s += &format!("    {}", engine::format_bytes(sel.iter().map(|&i| t.list.entries[i].size).sum()));
            }
        }
        if t.loading {
            s += if t.searching { "    |    Searching…" } else { "    |    Loading…" };
        }
        if !t.note.is_empty() {
            s += &format!("    |    {}", t.note);
        }
        if let Some(d) = self.drive_here() {
            s += &format!("    |    OneDrive: {}", if d.running { &d.text } else { "SwiftDrive is not running" });
        }
        self.g().text(&s, r(14.0, q.y, q.w - 110.0, q.h), F::SmallLeft, self.theme.sub);
        self.status = s;
        for (k, (gl, v)) in [("\u{E8FD}", View::Details), ("\u{E8A9}", View::Large)].into_iter().enumerate() {
            let b = r(q.right() - 72.0 + k as f32 * 32.0, q.y + 1.0, 28.0, 24.0);
            if self.tabs[self.cur].look.view == v {
                self.g().round(b, 4.0, self.theme.hover);
            }
            self.button(b, gl, "", Hit::Cmd(Cmd::View(v)), true);
        }
    }

    // -------------------------------------------------------------- items

    fn draw_view(&mut self) {
        let a = self.content;
        self.hit(a, Hit::Body);
        // Home has no headings: its folders come first, as tiles.
        let details = self.tabs[self.cur].look.view == View::Details && !self.tabs[self.cur].tiles_first();
        let a = self.draw_tip(a);
        let head = if details { HEAD_H } else { 0.0 };
        let pad = if details { 0.0 } else { 10.0 };
        let mut area = r(a.x + pad, a.y + head + pad * 0.6, a.w - pad - 12.0, a.h - head - pad * 0.6);
        // Columns wider than the window: leave room for a bar to reach them.
        let wide = if details { self.widths(area.w).iter().map(|c| c.2).sum() } else { 0.0 };
        let over = (wide - area.w).max(0.0);
        if over > 0.5 {
            area.h = (area.h - 12.0).max(0.0);
        }
        self.items = area;
        let l = layout(&self.tabs[self.cur], area.w, area.h, self.set.compact);
        let page = if l.sideways { area.w } else { area.h };
        let t = &mut self.tabs[self.cur];
        t.scroll = t.scroll.clamp(0.0, (l.total - page + if l.sideways { 0.0 } else { 8.0 }).max(0.0));
        // Narrowing a column must not move the list under the pointer.
        t.pan = t.pan.clamp(0.0, if matches!(self.drag, Drag::Column(..)) { over.max(t.pan) } else { over });
        let (scroll, pan) = (t.scroll, t.pan);
        let (ox, oy) = if l.sideways { (area.x - scroll, area.y) } else { (area.x, area.y - scroll) };
        let cols = self.widths(area.w);

        self.g().clip(r(a.x, area.y, a.w, area.h));
        for crate::model::Sec { group: gi, y, folded, .. } in &l.secs {
            let Some(gi) = gi else { continue };
            let gy = oy + y - GROUP_H;
            if gy > area.bottom() || gy + GROUP_H < area.y {
                continue;
            }
            let (name, s) = self.tabs[self.cur].groups[*gi].clone();
            let q = r(area.x + 12.0, gy, area.w - 24.0, GROUP_H);
            let a = r(q.x - 6.0, gy + 6.0, 20.0, 22.0);
            self.g().text(
                if *folded { "\u{E76C}" } else { "\u{E70D}" },
                a,
                F::IconSmall,
                if self.hot(&Hit::GroupArrow(*gi)) { self.theme.text } else { self.theme.sub },
            );
            self.g().text(
                &format!("{name} ({})", s.len),
                r(q.x + 18.0, q.y, q.w - 18.0, q.h),
                F::Bold,
                self.theme.text,
            );
            self.g().fill(r(q.x, gy + GROUP_H - 4.0, q.w, 1.0), self.theme.line);
            self.hit_in(q, area, Hit::Group(*gi));
            self.hit_in(a, area, Hit::GroupArrow(*gi));
        }
        let view = if l.sideways { r(scroll, 0.0, area.w, area.h) } else { r(0.0, scroll, area.w, area.h) };
        for pos in l.range(view).into_iter().flatten() {
            let c = l.cell(pos);
            self.draw_item(pos, l.view_at(pos), r(c.x + ox, c.y + oy, c.w, c.h), &cols);
        }
        self.g().unclip();
        self.fetch_props();

        let t = &self.tabs[self.cur];
        if t.order.is_empty() {
            let m = match &t.error {
                Some(e) => e.clone(),
                None if t.loading => t.waiting.clone(),
                None if t.filter.is_some() => "No items match the filter.".into(),
                None if t.searching => "No items match your search.".into(),
                None => "This folder is empty.".into(),
            };
            self.g().text(&m, r(a.x + 20.0, a.y + head + 10.0, a.w - 40.0, 40.0), F::Center, self.theme.sub);
        }
        if details {
            self.draw_header(r(a.x, a.y, a.w, HEAD_H), &cols);
        }
        // Scroll bar
        self.bar = None;
        if l.total > page {
            let full = l.total + if l.sideways { 0.0 } else { 8.0 };
            let track = if l.sideways {
                r(area.x, a.bottom() - 11.0, area.w, 10.0)
            } else {
                r(a.right() - 11.0, area.y, 10.0, area.h)
            };
            let len = if l.sideways { track.w } else { track.h };
            let th = (page / full * len).max(28.0);
            let at = scroll / (full - page) * (len - th);
            let hot = self.hot(&Hit::ScrollBar) || matches!(self.drag, Drag::Scroll { .. });
            let k = if hot { 7.0 } else { 3.0 };
            let q = if l.sideways {
                r(track.x + at, track.y + (10.0 - k) / 2.0, th, k)
            } else {
                r(track.x + (10.0 - k) / 2.0, track.y + at, k, th)
            };
            self.g().round(q, k / 2.0, self.theme.sub & 0x00ffffff | 0xa0000000);
            self.hit(track, Hit::ScrollBar);
            self.bar = Some(Bar {
                start: if l.sideways { track.x } else { track.y },
                len,
                thumb: th,
                max: full - page,
                sideways: l.sideways,
            });
        }
        self.pan_bar = None;
        if over > 0.5 {
            let track = r(area.x, a.bottom() - 11.0, area.w, 10.0);
            let th = (area.w / wide * track.w).max(28.0).min(track.w);
            let at = (pan / over).min(1.0) * (track.w - th);
            let k = if self.hot(&Hit::PanBar) || matches!(self.drag, Drag::Pan { .. }) { 7.0 } else { 3.0 };
            self.g().round(
                r(track.x + at, track.y + (10.0 - k) / 2.0, th, k),
                k / 2.0,
                self.theme.sub & 0x00ffffff | 0xa0000000,
            );
            self.hit(track, Hit::PanBar);
            self.pan_bar = Some(Bar { start: track.x, len: track.w, thumb: th, max: over, sideways: true });
        }
    }

    /// Columns as (column, left edge on screen from the list's own, width).
    pub fn widths(&self, w: f32) -> Vec<(Col, f32, f32)> {
        let t = &self.tabs[self.cur];
        let cols = t.columns();
        // Home has no headings to size a column by, so there it always fits.
        let fixed = self.set.name_set && !t.tiles_first();
        let rest: f32 = cols.iter().filter(|c| **c != Col::Name).map(|c| self.set.col_w[c.index()]).sum();
        let mut x = -t.pan;
        cols.into_iter()
            .map(|c| {
                let k = if c == Col::Name && !fixed {
                    self.set.col_w[0].min((w - rest).max(160.0))
                } else {
                    self.set.col_w[c.index()]
                };
                x += k;
                (c, x - k, k)
            })
            .collect()
    }

    fn draw_header(&mut self, q: R, cols: &[(Col, f32, f32)]) {
        self.g().fill(q, self.theme.panel);
        self.hit(q, Hit::Header);
        self.g().clip(q);
        let look = self.tabs[self.cur].look.clone();
        for &(c, x, w) in cols {
            let cq = r(q.x + x, q.y, w, q.h - 1.0);
            if self.hot(&Hit::Column(c)) {
                self.g().fill(cq, self.theme.hover);
            }
            let right = c.number();
            self.g().text(
                c.title(),
                cq.inset(if c != Col::Name { 8.0 } else { self.name_at() }, 0.0),
                if right { F::SmallRight } else { F::SmallLeft },
                self.theme.sub,
            );
            if c.sort() == Some(look.sort) {
                self.g().text(
                    if look.desc { "\u{E70D}" } else { "\u{E70E}" },
                    r(cq.x + w / 2.0 - 8.0, cq.y - 1.0, 16.0, 10.0),
                    F::IconSmall,
                    self.theme.sub,
                );
            } else if let Some((_, desc)) = look.then.filter(|t| c.sort() == Some(t.0)) {
                self.g().text(
                    if desc { "\u{E70D}" } else { "\u{E70E}" },
                    r(cq.x + w / 2.0 - 8.0, cq.y - 1.0, 16.0, 10.0),
                    F::IconSmall,
                    self.theme.sub & 0x00ffffff | 0x70000000,
                );
            }
            self.g().fill(r(cq.right() - 1.0, q.y + 6.0, 1.0, q.h - 12.0), self.theme.line);
            self.hit_in(cq, q, Hit::Column(c));
            // Which groups to show, under the arrow at the end.
            let by = c.group();
            let used = by.is_some() && self.tabs[self.cur].filter.as_ref().map(|f| f.0) == by;
            if by.is_some() && (used || self.hot(&Hit::Column(c)) || self.hot(&Hit::ColumnFilter(c))) {
                let b = r(cq.right() - 22.0, cq.y + 2.0, 18.0, cq.h - 4.0);
                self.g().round(b, 3.0, if self.hot(&Hit::ColumnFilter(c)) { self.theme.sel } else { self.theme.panel });
                self.g().text(
                    if used { "\u{E71C}" } else { "\u{E70D}" },
                    b,
                    F::IconSmall,
                    if used { self.theme.accent } else { self.theme.sub },
                );
            }
            if by.is_some() {
                self.hit_in(r(cq.right() - 22.0, cq.y + 2.0, 18.0, cq.h - 4.0), q, Hit::ColumnFilter(c));
            }
        }
        // One box for all of them.
        if self.set.checks && !cols.is_empty() {
            let t = &self.tabs[self.cur];
            let all = t.sel_count > 0 && t.sel_count == t.order.len();
            let b = r(q.x + cols[0].1 + 8.0, q.y + (q.h - 14.0) / 2.0, 14.0, 14.0);
            self.g().round(b, 3.0, if all { self.theme.accent } else { self.theme.field });
            if all {
                self.g().text("\u{E73E}", b, F::IconSmall, 0xffffffff);
            } else {
                self.g().frame(b, 3.0, self.theme.sub, 1.0);
            }
            self.hit_in(b.inset(-3.0, -5.0), q, Hit::Cmd(if all { Cmd::SelectNone } else { Cmd::SelectAll }));
        }
        if let Drag::MoveColumn(k, at) = self.drag {
            let x = cols
                .iter()
                .filter(|c| c.0 != k && q.x + c.1 + c.2 / 2.0 < at)
                .map(|c| c.1 + c.2)
                .fold(cols[0].1 + cols[0].2, f32::max);
            self.g().fill(r(q.x + x - 1.5, q.y, 3.0, q.h), self.theme.accent);
        }
        for &(c, x, w) in cols {
            self.hit_in(r(q.x + x + w - 4.0, q.y, 8.0, q.h), q, Hit::ColumnEdge(c));
        }
        self.g().unclip();
        self.g().fill(r(q.x, q.bottom() - 1.0, q.w, 1.0), self.theme.line);
    }

    fn draw_item(&mut self, pos: usize, view: View, q: R, cols: &[(Col, f32, f32)]) {
        let t = &self.tabs[self.cur];
        let Some(i) = t.at(pos) else { return };
        let e = t.list.entries[i];
        let (sel, focus, dir) = (t.sel[i], t.focus == pos, t.is_folder(i));
        let path = t.path(i);
        let name = self.display_name(i);
        let t = &self.tabs[self.cur];
        let cut = self.cut.contains(&path);
        let alpha = if cut || e.attrs & engine::ATTR_HIDDEN != 0 { 0.5 } else { 1.0 };
        let cloud = self.cloud_of(i).0;
        let (type_name, folder) = (t.type_of(i).to_string(), t.place(i));
        let space = t.virt.get(i).and_then(|v| v.space);
        let virt = !t.virt.is_empty();
        let file = t.virt.get(i).is_none_or(|v| v.is_fs);
        if crate::cloud::needs_shell(e.attrs, e.tag) {
            self.want_folder_state(i);
        }

        let back = q.inset(if view == View::Details { 4.0 } else { 2.0 }, 1.0);
        if sel || self.drop_on.as_deref() == Some(path.as_str()) {
            self.g().round(back, 4.0, self.theme.sel);
        } else if self.hot(&Hit::Item(pos)) {
            self.g().round(back, 4.0, self.theme.hover);
        }
        if focus && self.keys {
            self.g().frame(back, 4.0, self.theme.text & 0x00ffffff | 0x90000000, 1.0);
        }
        self.hit_in(back, self.items, Hit::Item(pos));
        // The tick box shows on what is picked and under the pointer.
        let check = self.set.checks && (sel || self.hot(&Hit::Item(pos)) || self.hot(&Hit::Check(pos)));
        let editing = self.renaming == Some(i);
        if sel && self.tabs[self.cur].sel_count == 1 {
            // Where a second click means to change the name.
            let long = self.g().measure(&name, F::Left) + 6.0;
            let at = |x: f32, w: f32| r(x, q.y, long.min(w), q.h);
            self.name_rect = Some((
                pos,
                match view {
                    View::Details => cols
                        .iter()
                        .find(|c| c.0 == Col::Name)
                        .map_or(R::default(), |c| at(q.x + c.1 + self.name_at() + 24.0, c.2 - self.name_at() - 28.0)),
                    View::ExtraLarge | View::Large | View::Medium => {
                        r(q.x + 6.0, q.y + view.icon() + 12.0, q.w - 12.0, q.h - view.icon() - 14.0)
                    }
                    View::Small | View::List => at(q.x + 32.0, q.w - 38.0),
                    View::Tiles | View::Content => {
                        r(q.x + view.icon() + 20.0, q.y + 6.0, long.min(q.w - view.icon() - 28.0), 22.0)
                    }
                },
            ));
        }
        let (tc, sc) = if alpha < 1.0 { (self.theme.sub, self.theme.sub) } else { (self.theme.text, self.theme.sub) };

        match view {
            View::Details => {
                let compact = q.h < 28.0;
                for &(c, x, w) in cols {
                    let cq = r(q.x + x, q.y, w, q.h);
                    let inner = cq.inset(8.0, 0.0);
                    match c {
                        Col::Name => {
                            let at = self.name_at();
                            self.item_icon(i, r(cq.x + at, cq.y + (q.h - 16.0) / 2.0, 16.0, 16.0), 16.0, alpha);
                            let nq = r(cq.x + at + 24.0, cq.y, w - at - 28.0, q.h);
                            if editing {
                                self.place_rename(
                                    r(
                                        nq.x - 3.0,
                                        q.y + if compact { 2.0 } else { 5.0 },
                                        nq.w.min(self.items.right() - nq.x),
                                        q.h - if compact { 4.0 } else { 10.0 },
                                    ),
                                    false,
                                );
                            } else {
                                self.g().text(&name, nq, F::Left, tc);
                            }
                        }
                        Col::Status => self.cloud_mark(cloud, r(cq.x + 8.0, cq.y + (q.h - 16.0) / 2.0, 16.0, 16.0)),
                        Col::Folder => self.g().text(&folder, inner, F::Left, sc),
                        Col::Modified => self.g().text(&engine::format_time(e.modified), inner, F::Left, sc),
                        Col::Prop(k) => match self.tabs[self.cur].prop(i, k).map(|v| v.text.clone()) {
                            Some(s) => self.g().text(&s, inner, if c.number() { F::Right } else { F::Left }, sc),
                            None if !virt => self.want_props(i),
                            None => {}
                        },
                        Col::Created => self.g().text(&engine::format_time(e.created), inner, F::Left, sc),
                        Col::Type => self.g().text(&type_name, inner, F::Left, sc),
                        Col::Size => {
                            if !dir || e.tag == engine::DIR_SIZED {
                                if !virt || e.size > 0 {
                                    self.g().text(&engine::format_size(e.size), inner, F::Right, sc);
                                }
                            } else if let Some((free, total)) = space {
                                self.g().text(
                                    &format!("{} free of {}", engine::format_bytes(free), engine::format_bytes(total)),
                                    inner,
                                    F::Right,
                                    sc,
                                );
                            }
                        }
                    }
                }
            }
            View::ExtraLarge | View::Large | View::Medium => {
                let s = view.icon();
                let iq = r(q.x + (q.w - s) / 2.0, q.y + 6.0, s, s);
                self.item_icon(i, iq, s, alpha);
                let nq = r(q.x + 6.0, iq.bottom() + 6.0, q.w - 12.0, q.bottom() - iq.bottom() - 8.0);
                if editing {
                    self.place_rename(r(nq.x, nq.y, nq.w, 22.0), true);
                } else {
                    self.g().text(&name, nq, F::Label, tc);
                }
                if cloud != CloudState::None {
                    self.cloud_mark(cloud, r(q.x + 6.0, iq.bottom() - 14.0, 16.0, 16.0));
                }
            }
            View::Small | View::List => {
                self.item_icon(i, r(q.x + 8.0, q.y + (q.h - 16.0) / 2.0, 16.0, 16.0), 16.0, alpha);
                let nq = r(q.x + 32.0, q.y, q.w - 38.0, q.h);
                if editing {
                    self.place_rename(nq.inset(-3.0, 3.0), false);
                } else {
                    self.g().text(&name, nq, F::Left, tc);
                }
            }
            View::Tiles | View::Content => {
                let s = view.icon();
                self.item_icon(i, r(q.x + 10.0, q.y + (q.h - s) / 2.0, s, s), s, alpha);
                let x = q.x + s + 20.0;
                let tw = if view == View::Tiles { q.right() - x - 8.0 } else { q.w * 0.5 };
                if editing {
                    self.place_rename(r(x - 3.0, q.y + 8.0, tw, 22.0), false);
                } else {
                    self.g().text(&name, r(x, q.y + 8.0, tw, 18.0), F::Left, tc);
                }
                if let Some((free, total)) = space {
                    let b = r(x, q.y + 29.0, tw, 11.0);
                    let used = 1.0 - free as f32 / total.max(1) as f32;
                    self.g().round(b, 2.0, self.theme.line);
                    self.g().round(
                        r(b.x, b.y, b.w * used, b.h),
                        2.0,
                        if used > 0.9 { 0xffda2626 } else { self.theme.accent },
                    );
                    self.g().text(
                        &format!("{} free of {}", engine::format_bytes(free), engine::format_bytes(total)),
                        r(x, q.y + 42.0, tw, 16.0),
                        F::SmallLeft,
                        sc,
                    );
                } else {
                    let under = if type_name.is_empty() && !file {
                        self.tabs[self.cur]
                            .prop(i, crate::columns::at("System.Category"))
                            .map_or(String::new(), |v| v.text.clone())
                    } else if self.tabs[self.cur].tiles_first() {
                        folder.clone()
                    } else {
                        type_name.clone()
                    };
                    self.g().text(&under, r(x, q.y + 26.0, tw, 16.0), F::SmallLeft, sc);
                    if !dir && file {
                        let sq = if view == View::Tiles {
                            r(x, q.y + 42.0, tw, 16.0)
                        } else {
                            r(q.right() - 220.0, q.y + 26.0, 200.0, 16.0)
                        };
                        self.g().text(
                            &engine::format_bytes(e.size),
                            sq,
                            if view == View::Tiles { F::SmallLeft } else { F::SmallRight },
                            sc,
                        );
                    }
                    if view == View::Content {
                        self.g().text(
                            &engine::format_time(e.modified),
                            r(q.right() - 220.0, q.y + 8.0, 200.0, 16.0),
                            F::SmallRight,
                            sc,
                        );
                    }
                }
            }
        }
        if self.set.checks && !editing {
            let q = if view == View::Details { r(q.x + cols[0].1, q.y, q.w, q.h) } else { q };
            self.tick_box(pos, sel, check, q, view);
        }
    }

    /// Where a row begins in the details view: after the tick box, if there is one.
    fn name_at(&self) -> f32 {
        if self.set.checks { 28.0 } else { 14.0 }
    }

    fn tick_box(&mut self, pos: usize, sel: bool, seen: bool, q: R, view: View) {
        let b = if view == View::Details {
            r(q.x + 8.0, q.y + (q.h - 14.0) / 2.0, 14.0, 14.0)
        } else {
            r(q.x + 6.0, q.y + 5.0, 14.0, 14.0)
        };
        if seen {
            self.g().round(b, 3.0, if sel { self.theme.accent } else { self.theme.field });
        }
        if sel && seen {
            self.g().text("\u{E73E}", b, F::IconSmall, 0xffffffff);
        } else if seen {
            self.g().frame(b, 3.0, self.theme.sub, 1.0);
        }
        self.hit_in(b.inset(-2.0, -2.0), self.items, Hit::Check(pos));
    }

    /// Ask for the extra columns of an item on screen.
    fn want_props(&mut self, i: usize) {
        let t = &self.tabs[self.cur];
        let n = t.list.name(i);
        if !t.asked.contains(&n) {
            self.props_want.push((n, t.list.entries[i].attrs & crate::cloud::ATTR_RECALL_ON_DATA != 0));
        }
    }

    /// What a column says about an item.
    pub fn cell_text(&self, i: usize, c: Col) -> String {
        let t = &self.tabs[self.cur];
        let e = t.list.entries[i];
        match c {
            Col::Name => self.display_name(i),
            Col::Status => self.cloud_of(i).0.label().into(),
            Col::Folder => t.place(i),
            Col::Modified => engine::format_time(e.modified),
            Col::Created => engine::format_time(e.created),
            Col::Type => t.type_of(i).into(),
            Col::Size if t.is_folder(i) && e.tag != engine::DIR_SIZED => String::new(),
            Col::Size => engine::format_size(e.size),
            Col::Prop(k) => t.prop(i, k).map_or(String::new(), |v| v.text.clone()),
        }
    }

    /// A line above the list when something keeps it from being complete.
    fn draw_tip(&mut self, a: R) -> R {
        if !(self.hidden_net && self.tabs[self.cur].loc.path == crate::model::NETWORK) {
            return a;
        }
        let q = r(a.x + 10.0, a.y + 8.0, a.w - 20.0, 40.0);
        self.g().round(q, 4.0, self.theme.panel);
        self.g().frame(q, 4.0, self.theme.line, 1.0);
        self.g().text("\u{E946}", r(q.x + 8.0, q.y, 26.0, q.h), F::Icon, self.theme.accent);
        self.g().text(
            "Network discovery is turned off, so other computers and devices don't show here.",
            r(q.x + 42.0, q.y, q.w - 170.0, q.h),
            F::Left,
            self.theme.text,
        );
        self.button(
            r(q.right() - 116.0, q.y + 5.0, 108.0, 30.0),
            "",
            "Open settings",
            Hit::Cmd(Cmd::NetSettings),
            true,
        );
        r(a.x, a.y + 52.0, a.w, a.h - 52.0)
    }

    /// The same marks Explorer's Status column uses.
    fn cloud_mark(&self, s: CloudState, q: R) {
        const GREEN: u32 = 0xff0f9d58;
        let g = self.g();
        match s {
            CloudState::None => {}
            CloudState::AlwaysAvailable => {
                g.round(q, 8.0, GREEN);
                g.text("\u{E73E}", q, F::IconSmall, 0xffffffff);
            }
            CloudState::Available => {
                g.frame(q, 8.0, GREEN, 1.2);
                g.text("\u{E73E}", q, F::IconSmall, GREEN);
            }
            CloudState::OnlineOnly => g.text("\u{E753}", q.inset(-2.0, -2.0), F::Icon, 0xff2f8fdd),
            CloudState::Pending => g.text("\u{E895}", q.inset(-2.0, -2.0), F::Icon, 0xff2f8fdd),
            CloudState::Excluded => g.text("\u{E738}", q, F::IconSmall, self.theme.sub),
            CloudState::Syncing => g.text("\u{E898}", q.inset(-2.0, -2.0), F::Icon, 0xff2f8fdd),
            CloudState::Error => g.text("\u{E783}", q.inset(-2.0, -2.0), F::Icon, BAD),
        }
    }

    // -------------------------------------------------------------- side pane

    fn draw_side(&mut self, q: R) {
        self.g().fill(q, self.theme.back);
        self.g().fill(r(q.x, q.y, 1.0, q.h), self.theme.line);
        self.hit(q, Hit::Side);
        self.side_rect = q;
        let t = &self.tabs[self.cur];
        let sel = t.selected();
        if self.set.side == Side::Preview {
            self.draw_preview(q);
        } else if let [i] = sel[..] {
            let e = t.list.entries[i];
            let dir = t.is_folder(i);
            let mut rows = vec![("Type", t.type_of(i).to_string())];
            if !dir || e.tag == engine::DIR_SIZED {
                rows.push(("Size", engine::format_bytes(e.size)));
            }
            if e.modified > 0 {
                rows.push(("Date modified", engine::format_time(e.modified)));
            }
            if e.created > 0 {
                rows.push(("Date created", engine::format_time(e.created)));
            }
            let (state, text) = self.cloud_of(i);
            if state != CloudState::None {
                rows.push(("Availability", text));
            }
            if self.facts.0 == t.path(i) {
                rows.extend(self.facts.1.iter().map(|(k, v)| (k.as_str(), v.clone())));
            }
            rows.push(("Location", t.path(i).rsplit_once('\\').map_or(String::new(), |x| x.0.to_string())));
            let rows: Vec<(String, String)> = rows.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
            let name = self.display_name(i);
            self.item_icon(i, r(q.x + (q.w - 200.0) / 2.0, q.y + 16.0, 200.0, 200.0), 256.0, 1.0);
            self.g().text(&name, r(q.x + 18.0, q.y + 232.0, q.w - 36.0, 48.0), F::Title, self.theme.text);
            let mut y = q.y + 290.0;
            for (k, v) in rows {
                if y > q.bottom() - 74.0 {
                    break;
                }
                self.g().text(&k, r(q.x + 18.0, y, 96.0, 22.0), F::SmallLeft, self.theme.sub);
                self.g().text(&v, r(q.x + 116.0, y, q.w - 130.0, 22.0), F::SmallLeft, self.theme.text);
                y += 26.0;
            }
            self.side_buttons(q);
        } else {
            let (title, n) = (
                t.title.clone(),
                if sel.is_empty() {
                    format!("{} items", t.order.len())
                } else {
                    format!("{} items selected", sel.len())
                },
            );
            self.g().text(&title, r(q.x + 18.0, q.y + 20.0, q.w - 36.0, 48.0), F::Title, self.theme.text);
            let t = &self.tabs[self.cur];
            // Together, as far as it is known: folders only after they were measured.
            let known = !sel.is_empty()
                && sel.len() < 20000
                && sel.iter().all(|&i| !t.is_folder(i) || t.list.entries[i].tag == engine::DIR_SIZED);
            let size: u64 = if known { sel.iter().map(|&i| t.list.entries[i].size).sum() } else { 0 };
            self.g().text(&n, r(q.x + 18.0, q.y + 70.0, q.w - 36.0, 22.0), F::SmallLeft, self.theme.sub);
            if known {
                self.g().text("Total size", r(q.x + 18.0, q.y + 100.0, 96.0, 22.0), F::SmallLeft, self.theme.sub);
                self.g().text(
                    &engine::format_bytes(size),
                    r(q.x + 116.0, q.y + 100.0, q.w - 130.0, 22.0),
                    F::SmallLeft,
                    self.theme.text,
                );
            }
            self.side_buttons(q);
        }
        self.hit(r(q.x - 4.0, q.y, 8.0, q.h), Hit::SideEdge);
    }

    /// What can be done with it, at the foot of the details pane.
    fn side_buttons(&mut self, q: R) {
        let t = &self.tabs[self.cur];
        let share = t.sel_count > 0 && t.zip_here().is_none() && t.loc.path != RECYCLE;
        let y = q.bottom() - 46.0;
        if y < q.y + 130.0 {
            return;
        }
        self.g().fill(r(q.x + 1.0, y - 8.0, q.w - 1.0, 1.0), self.theme.line);
        let w = self.g().measure("Properties", F::Left) + 44.0;
        self.button(r(q.x + 10.0, y, w, 34.0), "\u{E90F}", "Properties", Hit::Cmd(Cmd::Properties), true);
        if share {
            let s = self.g().measure("Share", F::Left) + 44.0;
            self.button(r(q.x + 14.0 + w, y, s, 34.0), "\u{E72D}", "Share", Hit::Cmd(Cmd::Share), true);
        }
    }

    fn draw_preview(&mut self, q: R) {
        let what = std::mem::replace(&mut self.preview, Preview::None);
        let (text, sub) = (self.theme.text, self.theme.sub);
        let name = self.preview_path.rsplit('\\').find(|s| !s.is_empty()).unwrap_or("").to_string();
        let head = r(q.x + 16.0, q.y + 12.0, q.w - 32.0, 20.0);
        let under = r(q.x + 16.0, q.y + 32.0, q.w - 32.0, 18.0);
        let body = r(q.x + 1.0, q.y + 60.0, q.w - 1.0, q.h - 60.0);
        let max = |h: f32| (h - body.h + 12.0).max(0.0);
        match &what {
            Preview::None | Preview::Handler => {}
            Preview::Note(n) => self.g().text(n, q.inset(16.0, 16.0), F::Center, sub),
            Preview::Picture { image, w, h } => {
                self.g().text(&name, head, F::Bold, text);
                if *w > 0 {
                    self.g().text(&format!("{w} × {h}"), under, F::SmallLeft, sub);
                }
                if self.preview_bmp.is_none() {
                    self.preview_bmp = self.g().bitmap(image);
                }
                if let Some(b) = &self.preview_bmp {
                    self.g().image(b, body.inset(15.0, 6.0), 1.0);
                }
            }
            Preview::Pages(p) => {
                self.g().text(&name, head, F::Bold, text);
                let w = body.w - 30.0;
                let tall = |i: usize| w * p.sizes[i].1 / p.sizes[i].0;
                let all: f32 = (0..p.sizes.len()).map(|i| tall(i) + 10.0).sum();
                self.side_scroll = self.side_scroll.min(max(all));
                let px = (w * self.scale).round().max(16.0) as u32;
                self.g().clip(body);
                let (mut y, mut now, mut near) = (body.y - self.side_scroll, 0, vec![]);
                for i in 0..p.sizes.len() {
                    let q = r(body.x + 15.0, y, w, tall(i));
                    y += q.h + 10.0;
                    if q.y < body.y + body.h / 2.0 {
                        now = i;
                    }
                    // Half a view ahead, so that pages are there when scrolled to.
                    if q.bottom() < body.y - body.h * 0.5 || q.y > body.bottom() + body.h * 0.5 {
                        continue;
                    }
                    near.push(i);
                    if q.bottom() > body.y && q.y < body.bottom() {
                        self.g().fill(q, 0xffffffff);
                        if let Some((_, Some(b))) = self.pages.get(&i) {
                            self.g().image(b, q, 1.0);
                        }
                        self.g().frame(q, 0.0, self.theme.line, 1.0);
                    }
                }
                self.g().unclip();
                self.pages.retain(|i, _| near.contains(i));
                for i in near.into_iter().rev() {
                    let e = self.pages.entry(i).or_default();
                    if e.0 != px {
                        e.0 = px;
                        let _ = p.ask.send((i, px));
                    }
                }
                self.g().text(&format!("Page {} of {}", now + 1, p.sizes.len()), under, F::SmallLeft, sub);
            }
            Preview::Text { lines, cut } => {
                self.g().text(&name, head, F::Bold, text);
                self.g().text(
                    &format!("{} lines{}", lines.len(), if *cut { " (start of the file)" } else { "" }),
                    under,
                    F::SmallLeft,
                    sub,
                );
                self.side_scroll = self.side_scroll.min(max(lines.len() as f32 * 16.0));
                let g = self.g();
                g.clip(body);
                let first = (self.side_scroll / 16.0) as usize;
                for (k, l) in lines.iter().enumerate().skip(first).take((body.h / 16.0) as usize + 2) {
                    g.text(
                        l,
                        r(body.x + 15.0, body.y + k as f32 * 16.0 - self.side_scroll, body.w - 20.0, 16.0),
                        F::Mono,
                        text,
                    );
                }
                g.unclip();
            }
            Preview::Folder { items, folders, files, bytes } => {
                self.g().text(&name, head, F::Bold, text);
                let s = |n: usize, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
                self.g().text(
                    &format!("{}, {}, {}", s(*folders, "folder"), s(*files, "file"), engine::format_bytes(*bytes)),
                    under,
                    F::SmallLeft,
                    sub,
                );
                if items.is_empty() {
                    self.g().text("This folder is empty.", r(body.x, body.y + 20.0, body.w, 24.0), F::Center, sub);
                }
                self.side_scroll = self.side_scroll.min(max(items.len() as f32 * 24.0));
                self.g().clip(body);
                let first = (self.side_scroll / 24.0) as usize;
                let px = (16.0 * self.scale).round() as i32;
                for (k, c) in items.iter().enumerate().skip(first).take((body.h / 24.0) as usize + 2) {
                    let l = r(body.x + 8.0, body.y + k as f32 * 24.0 - self.side_scroll, body.w - 14.0, 24.0);
                    if self.hot(&Hit::Child(k)) {
                        self.g().round(l, 4.0, self.theme.hover);
                    }
                    let ext = c.name.rfind('.').map(|p| c.name[p..].to_lowercase()).unwrap_or_default();
                    let path = crate::shell::join(&self.preview_path, &c.name);
                    let key = if matches!(ext.as_str(), ".exe" | ".ico" | ".lnk" | ".url") {
                        format!("i|{px}|{path}")
                    } else {
                        format!("e|{px}|{}", if c.dir { "\\" } else { &ext })
                    };
                    self.draw_image(key, &path, px, false, false, false, r(l.x + 7.0, l.y + 4.0, 16.0, 16.0), 1.0);
                    let size = if c.dir { String::new() } else { engine::format_bytes(c.size) };
                    let sw = if c.dir { 0.0 } else { 74.0 };
                    self.g().text(&c.name, r(l.x + 30.0, l.y, l.w - 36.0 - sw, l.h), F::Left, text);
                    self.g().text(&size, r(l.right() - 76.0, l.y, 70.0, l.h), F::SmallRight, sub);
                    self.hit_in(l, body, Hit::Child(k));
                }
                self.g().unclip();
            }
        }
        self.preview = what;
    }

    // -------------------------------------------------------------- icons

    fn folder_icon(&mut self, path: &str, plain: bool, q: R) {
        // Plain folders share one icon; known folders and drives have their own.
        let _ = plain;
        let px = (q.w * self.scale).round() as i32;
        self.draw_image(format!("i|{px}|{path}"), path, px, false, false, false, q, 1.0);
    }

    fn item_icon(&mut self, i: usize, q: R, size: f32, alpha: f32) {
        let t = &self.tabs[self.cur];
        let e = t.list.entries[i];
        let path = t.path(i);
        let virt = !t.virt.is_empty();
        let px = (size * self.scale).round() as i32;
        let ext = t.list.ext(i);
        if t.loc.path == crate::model::BACKGROUNDS && t.virt.get(i).is_some_and(|v| !v.is_fs) {
            if !self.draw_image(format!("w|{px}|{path}"), &format!("*{path}"), px, true, false, false, q, alpha) {
                let c = self.theme.sub;
                self.g().text("\u{E771}", q, F::Icon, c);
            }
            return;
        }
        let zipped = t.zip_here().is_some();
        let own = !zipped
            && (virt && (e.is_dir() || t.virt.get(i).is_none_or(|v| !v.is_fs))
                || matches!(
                    ext.as_str(),
                    ".exe"
                        | ".lnk"
                        | ".url"
                        | ".ico"
                        | ".cur"
                        | ".ani"
                        | ".scr"
                        | ".msc"
                        | ".cpl"
                        | ".appref-ms"
                        | ".website"
                        | ".library-ms"
                )
                || e.is_dir() && e.attrs & (1 | engine::ATTR_SYSTEM) != 0); // read-only or system marks a customised folder
        let key =
            if own { format!("i|{px}|{path}") } else { format!("e|{px}|{}", if e.is_dir() { "\\" } else { &ext }) };
        if zipped {
            // There is no such file, only its type.
            self.draw_image(
                key,
                &format!("?{}", if e.is_dir() { "\\" } else { &ext }),
                px,
                false,
                false,
                false,
                q,
                alpha,
            );
            return;
        }
        // Large folder icons show what is inside, as Explorer's do.
        let inside = e.is_dir() && size >= 48.0 && !virt && !self.set.icons_only;
        let real = t.virt.get(i).is_none_or(|v| v.is_fs);
        if size >= 32.0 && !e.is_dir() && real && !self.set.icons_only || inside {
            let tk = format!("t|{px}|{}|{path}", e.modified);
            let online = e.attrs & crate::cloud::ATTR_RECALL_ON_DATA != 0
                || e.is_dir() && (crate::cloud::is_cloud_tag(e.tag) || path.starts_with(r"\\"));
            let cloud = online && !e.is_dir() && crate::drive::pictured(&ext) && self.in_drive(&path);
            if self.draw_image(tk, &path, px, true, online, cloud, q, alpha) {
                return;
            }
        }
        self.draw_image(key, &path, px, false, false, false, q, alpha);
        if ext == ".lnk" || ext == ".url" {
            let s = (size * 0.4).clamp(9.0, 28.0);
            let b = r(q.x, q.bottom() - s, s, s);
            self.g().round(b, 2.0, 0xffffffff);
            self.g().frame(b, 2.0, 0xffb0b0b0, 1.0);
            self.g().text("\u{E8A7}", b, F::IconSmall, 0xff1f6fc4);
        }
    }

    /// Draw a cached image, or queue it. True when something was drawn.
    #[allow(clippy::too_many_arguments)]
    fn draw_image(
        &mut self,
        key: String,
        path: &str,
        size: i32,
        thumb: bool,
        cached_only: bool,
        cloud: bool,
        q: R,
        alpha: f32,
    ) -> bool {
        match self.images.get(&key) {
            Some(Img::Ready(b)) => {
                self.g().image(b, q, alpha);
                true
            }
            Some(Img::Missing) if !thumb => {
                // Unreachable share or a path the shell has no icon for.
                let (f, c) = (F::Icon, self.theme.sub);
                self.g().text("\u{E8B7}", q, f, c);
                true
            }
            Some(_) => false,
            None => {
                if self.images.len() > 6000 {
                    self.images.retain(|_, v| matches!(v, Img::Waiting));
                }
                self.images.insert(key.clone(), Img::Waiting);
                self.pool.push(Job::Image { key, path: path.into(), size, thumb, cached_only, cloud });
                false
            }
        }
    }
}
