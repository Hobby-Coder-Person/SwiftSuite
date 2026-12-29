//! Our own menus: right-click, toolbar drop-downs and breadcrumb folders.
//!
//! `show` runs until something is chosen, like the system's menus do, but the
//! rest of the app keeps running and entries can arrive while it is open.
use crate::app::Cmd;
use crate::exts::{Host, Reply};
use crate::gfx::{F, Gfx, R, Theme, r};
use crate::shell::Image;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::w;

const ROW: f32 = 30.0;
const SEP: f32 = 9.0;
const STRIP: f32 = 46.0;
const PAD: f32 = 5.0;

#[derive(Clone)]
pub enum Kind {
    Sep,
    Note,
    Hidden,
    Cmd(Cmd),
    Path(String),
    /// An entry of another program, and one of the programs in "Open with".
    Ext(u32),
    App(usize),
    Sub(Vec<Row>),
}
#[derive(Clone, Copy, PartialEq)]
pub enum Slot {
    OpenWith,
    New,
}
#[derive(Clone)]
pub struct Row {
    pub label: String,
    pub keys: String,
    pub glyph: &'static str,
    pub image: Option<Image>,
    pub kind: Kind,
    pub enabled: bool,
    pub checked: bool,
    pub slot: Option<Slot>,
    /// Letter that picks this row, lower case.
    letter: Option<char>,
}
impl Row {
    /// `text` may hold "&x" for the letter and "\t" before the shortcut.
    pub fn new(text: &str, kind: Kind) -> Row {
        let (t, keys) = text.split_once('\t').unwrap_or((text, ""));
        let (mut label, mut letter, mut c) = (String::new(), None, t.chars().peekable());
        while let Some(x) = c.next() {
            if x == '&' {
                if let Some(&n) = c.peek() {
                    c.next();
                    label.push(n);
                    if n != '&' {
                        letter = n.to_lowercase().next();
                    }
                }
            } else {
                label.push(x);
            }
        }
        let letter = letter.or_else(|| label.chars().next().and_then(|x| x.to_lowercase().next()));
        Row {
            label,
            keys: keys.into(),
            glyph: "",
            image: None,
            kind,
            enabled: true,
            checked: false,
            slot: None,
            letter,
        }
    }
    pub fn sep() -> Row {
        Row::new("", Kind::Sep)
    }
    pub fn glyph(mut self, g: &'static str) -> Row {
        self.glyph = g;
        self
    }
    pub fn on(mut self, on: bool) -> Row {
        self.enabled = on;
        self
    }
    pub fn check(mut self, on: bool) -> Row {
        self.checked = on;
        self
    }
    pub fn slot(mut self, s: Slot) -> Row {
        self.slot = Some(s);
        self
    }
    fn height(&self) -> f32 {
        match self.kind {
            Kind::Sep => SEP,
            Kind::Hidden => 0.0,
            _ => ROW,
        }
    }
    fn live(&self) -> bool {
        self.enabled && !matches!(self.kind, Kind::Sep | Kind::Hidden | Kind::Note)
    }
}

/// An icon button along the top: glyph, name, command, enabled.
pub type Tool = (&'static str, &'static str, Cmd, bool);

#[derive(Default)]
pub struct Menu {
    pub tools: Vec<Tool>,
    pub rows: Vec<Row>,
    pub host: Option<Host>,
    /// Remembers how many entries other programs add for this kind of item, so
    /// room can be kept and nothing moves when they arrive.
    pub kind: String,
}

struct Level {
    hwnd: HWND,
    /// It stands above the pointer, not below it.
    up: bool,
    g: Gfx,
    path: Vec<usize>,
    /// Screen pixels.
    at: RECT,
    hot: Option<usize>,
    scroll: f32,
    total: f32,
    bmps: HashMap<usize, Option<ID2D1Bitmap>>,
}

const TOOL: usize = 100_000;

thread_local! {
    static SPARE: RefCell<Vec<(HWND, Gfx)>> = const { RefCell::new(Vec::new()) };
    static CANCEL: Cell<bool> = const { Cell::new(false) };
    static DIRTY: Cell<bool> = const { Cell::new(false) };
    static SEEN: RefCell<HashMap<String, usize>> = RefCell::new(HashMap::new());
}

/// Close whatever menu is open (the app lost the foreground).
pub fn cancel() {
    CANCEL.set(true);
    unsafe {
        // Wake the menu's loop so it notices.
        let _ =
            PostThreadMessageW(windows::Win32::System::Threading::GetCurrentThreadId(), WM_NULL, WPARAM(0), LPARAM(0));
    }
}

unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if let Some(r) = crate::access::message(h, m, w, l) {
        DIRTY.set(true);
        return r;
    }
    unsafe {
        match m {
            WM_PAINT => {
                DIRTY.set(true);
                let _ = ValidateRect(Some(h), None);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            _ => DefWindowProcW(h, m, w, l),
        }
    }
}

fn window(owner: HWND, like: &Gfx) -> (HWND, Gfx) {
    if let Some(s) = SPARE.with(|s| s.borrow_mut().pop()) {
        return s;
    }
    unsafe {
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(proc),
            hInstance: inst.into(),
            lpszClassName: w!("SwiftMenu"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let h = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            w!("SwiftMenu"),
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            Some(owner),
            None,
            Some(inst.into()),
            None,
        )
        .unwrap_or_default();
        let round = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(h, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as _, 4);
        (h, like.sibling())
    }
}

/// Create the first windows ahead of time, so the first menu is quick as well.
pub fn warm(owner: HWND, like: &Gfx, back: u32) {
    {
        let mut made: Vec<_> = (0..3).map(|_| window(owner, like)).collect();
        for (h, g) in &mut made {
            g.scale = like.scale;
            if g.begin(*h, 300, 400, back).is_ok() {
                g.end();
            }
        }
        SPARE.with(|s| s.borrow_mut().append(&mut made));
    }
}

/// Let go of the windows kept for reuse, while graphics still work.
pub fn finish() {
    SPARE.with(|s| s.borrow_mut().clear());
}

fn rows_at<'a>(rows: &'a [Row], path: &[usize]) -> &'a [Row] {
    path.iter().fold(rows, |r, &i| match r.get(i).map(|x| &x.kind) {
        Some(Kind::Sub(v)) => v,
        _ => &[],
    })
}

struct Open<'a> {
    m: &'a mut Menu,
    t: Theme,
    s: f32,
    owner: HWND,
    levels: Vec<Level>,
    /// Entries from other programs start here in the top level.
    ext_at: usize,
    keep: usize,
}

impl Open<'_> {
    fn size(&self, rows: &[Row], top: bool, g: &Gfx) -> (f32, f32) {
        let mut w = 200.0f32;
        for x in rows.iter().filter(|x| !matches!(x.kind, Kind::Sep | Kind::Hidden)) {
            let k = if x.keys.is_empty() { 0.0 } else { g.measure(&x.keys, F::SmallLeft) + 28.0 };
            w = w.max(g.measure(&x.label, F::Left) + k + 42.0 + 30.0);
        }
        if top && !self.m.tools.is_empty() {
            w = w.max(self.m.tools.len() as f32 * 44.0 + 2.0 * PAD);
        }
        let mut h: f32 = rows.iter().map(Row::height).sum::<f32>() + 2.0 * PAD;
        if top {
            if !self.m.tools.is_empty() {
                h += STRIP;
            }
            h += self.keep as f32 * ROW;
        }
        (w.min(440.0).ceil(), h.ceil())
    }

    /// Open a level at a screen point, or beside `beside` when given.
    fn push(&mut self, path: Vec<usize>, pt: POINT, beside: Option<RECT>, like: &Gfx) {
        let (hwnd, mut g) = window(self.owner, like);
        g.scale = self.s;
        let rows = rows_at(&self.m.rows, &path);
        let (w, h) = self.size(rows, path.is_empty(), &g);
        let area = work_area(pt);
        let (pw, full) = ((w * self.s) as i32, (h * self.s) as i32);
        let ph = full.min(area.bottom - area.top);
        let mut x = pt.x;
        let mut y = pt.y;
        let up = beside.is_none() && y + ph > area.bottom && pt.y - ph >= area.top;
        if x + pw > area.right {
            x = beside.map_or(pt.x - pw, |b| b.left - pw + 4).max(area.left);
        }
        if y + ph > area.bottom {
            y = if up { pt.y - ph } else { area.bottom - ph };
        }
        let at = RECT { left: x, top: y, right: x + pw, bottom: y + ph };
        let mut l = Level { hwnd, up, g, path, at, hot: None, scroll: 0.0, total: h, bmps: HashMap::new() };
        unsafe {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, pw, ph, SWP_NOACTIVATE);
        }
        self.draw(&mut l);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        self.draw(&mut l);
        self.levels.push(l);
    }

    fn pop_to(&mut self, n: usize) {
        while self.levels.len() > n {
            let l = self.levels.pop().unwrap();
            unsafe {
                let _ = ShowWindow(l.hwnd, SW_HIDE);
            }
            SPARE.with(|s| s.borrow_mut().push((l.hwnd, l.g)));
        }
    }

    /// Entries arrived: resize in place, keeping the top edge where it is. A
    /// menu above the pointer stays next to it, unless an entry is pointed at.
    fn grow(&mut self) {
        let mut ls = std::mem::take(&mut self.levels);
        for l in &mut ls {
            let (w, h) = self.size(rows_at(&self.m.rows, &l.path), l.path.is_empty(), &l.g);
            let area = work_area(POINT { x: l.at.left, y: l.at.top });
            let pw = ((w * self.s) as i32).max(l.at.right - l.at.left).min(area.right - l.at.left);
            let ph = (h * self.s) as i32;
            let top = if l.up && l.hot.is_none() { (l.at.bottom - ph).max(area.top) } else { l.at.top };
            let ph = ph.min(if l.up && l.hot.is_none() { l.at.bottom } else { area.bottom } - top);
            l.total = h;
            l.bmps.clear();
            let at = RECT { left: l.at.left, top, right: l.at.left + pw, bottom: top + ph };
            if at != l.at {
                l.at = at;
                unsafe {
                    let _ = SetWindowPos(l.hwnd, None, at.left, top, pw, ph, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
        }
        self.levels = ls;
        DIRTY.set(true);
    }

    /// Where each row and tool sits, in DIPs from the window's corner.
    fn places(&self, l: &Level) -> Vec<(usize, R)> {
        let w = (l.at.right - l.at.left) as f32 / self.s;
        let mut out = vec![];
        let mut y = PAD - l.scroll;
        if l.path.is_empty() && !self.m.tools.is_empty() {
            let n = self.m.tools.len() as f32;
            let step = (w - 2.0 * PAD) / n;
            out.extend(
                (0..self.m.tools.len())
                    .map(|i| (TOOL + i, r(PAD + i as f32 * step + (step - 40.0) / 2.0, y, 40.0, 36.0))),
            );
            y += STRIP;
        }
        for (i, x) in rows_at(&self.m.rows, &l.path).iter().enumerate() {
            out.push((i, r(PAD, y, w - 2.0 * PAD, x.height())));
            y += x.height();
        }
        out
    }

    fn draw(&self, l: &mut Level) {
        let (w, h) = ((l.at.right - l.at.left) as u32, (l.at.bottom - l.at.top) as u32);
        let t = &self.t;
        l.g.scale = self.s;
        if l.g.begin(l.hwnd, w, h, t.bar).is_err() {
            return;
        }
        let rows = rows_at(&self.m.rows, &l.path);
        for (i, q) in self.places(l) {
            let g = &l.g;
            let hot = l.hot == Some(i);
            if i >= TOOL {
                let (glyph, _, _, on) = self.m.tools[i - TOOL];
                if hot && on {
                    g.round(q, 4.0, t.hover);
                }
                g.text(glyph, q, F::Icon, if on { t.text } else { t.sub & 0x66ffffff });
                continue;
            }
            let x = &rows[i];
            let c = if x.enabled { t.text } else { t.sub & 0x80ffffff };
            match x.kind {
                Kind::Hidden => continue,
                Kind::Sep => {
                    g.fill(r(q.x + 6.0, q.y + 4.0, q.w - 12.0, 1.0), t.line);
                    continue;
                }
                Kind::Note => {
                    if !x.glyph.is_empty() {
                        g.text(x.glyph, r(q.x + 5.0, q.y + (q.h - 24.0) / 2.0, 24.0, 24.0), F::Icon, t.sub);
                    }
                    g.text(&x.label, r(q.x + 37.0, q.y, q.w - 40.0, q.h), F::SmallLeft, t.sub);
                    continue;
                }
                _ => {}
            }
            if hot && x.live() {
                g.round(q.inset(0.0, 1.0), 4.0, t.hover);
            }
            let ic = r(q.x + 9.0, q.y + (q.h - 16.0) / 2.0, 16.0, 16.0);
            if x.checked {
                g.text("\u{E73E}", ic.inset(-4.0, -4.0), F::Icon, t.text);
            } else if let Some(im) = &x.image {
                if let Some(b) = l.bmps.entry(i).or_insert_with(|| g.bitmap(im)) {
                    g.image(b, ic, if x.enabled { 1.0 } else { 0.4 });
                }
            } else if !x.glyph.is_empty() {
                g.text(x.glyph, ic.inset(-4.0, -4.0), F::Icon, c);
            }
            let sub = matches!(x.kind, Kind::Sub(_));
            let kw = if x.keys.is_empty() { 0.0 } else { g.measure(&x.keys, F::SmallLeft) + 8.0 };
            g.text(&x.label, r(q.x + 37.0, q.y, q.w - 45.0 - kw - if sub { 18.0 } else { 0.0 }, q.h), F::Left, c);
            g.text(&x.keys, r(q.right() - kw - 6.0, q.y, kw, q.h), F::SmallRight, t.sub);
            if sub {
                g.text("\u{E76C}", r(q.right() - 24.0, q.y, 20.0, q.h), F::IconSmall, t.sub);
            }
        }
        // More above or below: the wheel and arrow keys reach it.
        let hh = h as f32 / self.s;
        for (more, y, glyph) in
            [(l.scroll > 1.0, 0.0, "\u{E70E}"), (l.total - l.scroll - hh > 1.0, hh - 16.0, "\u{E70D}")]
        {
            if more {
                let q = r(0.0, y, w as f32 / self.s, 16.0);
                l.g.fill(q, t.bar);
                l.g.text(glyph, q, F::IconSmall, t.sub);
            }
        }
        // The name of the icon under the pointer.
        if let Some(i) = l.hot.filter(|&i| i >= TOOL) {
            let name = self.m.tools[i - TOOL].1;
            l.g.text(name, r(0.0, PAD + 32.0 - l.scroll, w as f32 / self.s, 14.0), F::SmallCenter, t.sub);
        }
        l.g.end();
        if crate::access::on() {
            use crate::access::{Item, Role, publish};
            let v = self
                .places(l)
                .into_iter()
                .filter_map(|(i, q)| {
                    let (name, on) = if i >= TOOL {
                        (self.m.tools[i - TOOL].1, self.m.tools[i - TOOL].3)
                    } else {
                        (&rows[i].label[..], rows[i].enabled)
                    };
                    let q = if i >= TOOL { q } else { r(q.x, q.y, q.w, q.h) };
                    let sub = i < TOOL && matches!(rows[i].kind, Kind::Sub(_));
                    (!name.is_empty()).then(|| Item {
                        on,
                        focus: l.hot == Some(i),
                        help: if i < TOOL { rows[i].keys.clone() } else { String::new() },
                        selected: (i < TOOL && rows[i].checked).then_some(true),
                        ..Item::new(
                            &format!("m{i}"),
                            0,
                            Role::MenuItem,
                            &if sub { format!("{name}, sub-menu") } else { name.into() },
                            q,
                        )
                    })
                })
                .collect();
            publish(l.hwnd, "Menu", self.s, v);
        }
    }

    fn take_replies(&mut self) {
        let mut any = false;
        while let Some(rep) = self.m.host.as_ref().and_then(|h| h.rx.try_recv().ok()) {
            any = true;
            let rows = &mut self.m.rows;
            // Of a menu of templates only those are wanted.
            if self.m.kind == "new" {
                match rep {
                    Reply::New(mut v) => {
                        let mut seen: std::collections::HashSet<String> =
                            rows.iter().map(|x| x.label.to_lowercase()).collect();
                        v.retain(|x| matches!(x.kind, Kind::Sep) || seen.insert(x.label.to_lowercase()));
                        rows.retain(|x| !matches!(x.kind, Kind::Note));
                        rows.extend(v);
                        self.ext_at = rows.len();
                    }
                    Reply::Done => rows.retain(|x| !matches!(x.kind, Kind::Note)),
                    _ => continue,
                }
                self.keep = 0;
                tidy(&mut self.m.rows, 0);
                continue;
            }
            let slot = |rows: &mut Vec<Row>, s: Slot, v: Vec<Row>| {
                if let Some(Kind::Sub(have)) = rows.iter_mut().find(|x| x.slot == Some(s)).map(|x| &mut x.kind) {
                    have.retain(|x| !matches!(x.kind, Kind::Note));
                    have.extend(v);
                }
            };
            match rep {
                Reply::Rows(mut v) => {
                    // The same entry may exist twice, ours and a program's.
                    let ours: Vec<String> = rows.iter().filter(|x| x.live()).map(|x| x.label.to_lowercase()).collect();
                    for x in v
                        .iter_mut()
                        .filter(|x| matches!(x.kind, Kind::Ext(_)) && ours.contains(&x.label.to_lowercase()))
                    {
                        x.kind = Kind::Hidden;
                    }
                    if !v.is_empty() {
                        rows.push(Row::sep());
                    }
                    self.ext_at = rows.len();
                    rows.extend(v);
                    self.keep = 0;
                }
                Reply::Fill(n, v) => {
                    if let Some(x) = rows.get_mut(self.ext_at + n) {
                        x.kind = Kind::Sub(v);
                    }
                }
                Reply::Hide(n) => {
                    if let Some(x) = rows.get_mut(self.ext_at + n) {
                        x.kind = Kind::Hidden;
                    }
                }
                Reply::New(mut v) => {
                    let mut seen = std::collections::HashSet::new();
                    v.retain(|x| matches!(x.kind, Kind::Sep) || seen.insert(x.label.clone()));
                    slot(rows, Slot::New, v);
                }
                Reply::Apps(mut a, mut b) => {
                    a.retain(|x| !x.label.is_empty());
                    b.retain(|x| !x.label.is_empty());
                    if !b.is_empty() {
                        if !a.is_empty() {
                            a.push(Row::sep());
                        }
                        a.extend([Row::new("Other programs", Kind::Sub(b))]);
                    }
                    if a.is_empty() {
                        a.push(Row::new("No programs found", Kind::Note));
                    }
                    slot(rows, Slot::OpenWith, a);
                }
                Reply::Done => {
                    self.keep = 0;
                    tidy(rows, self.ext_at);
                    let n = rows[self.ext_at.min(rows.len())..].iter().map(|x| x.height() / ROW).sum::<f32>().ceil()
                        as usize;
                    SEEN.with(|s| s.borrow_mut().insert(self.m.kind.clone(), n));
                }
            }
        }
        if any {
            self.grow();
        }
    }

    fn hit(&self, p: POINT) -> Option<(usize, Option<usize>)> {
        let i = self
            .levels
            .iter()
            .rposition(|l| p.x >= l.at.left && p.x < l.at.right && p.y >= l.at.top && p.y < l.at.bottom)?;
        let l = &self.levels[i];
        let (x, y) = ((p.x - l.at.left) as f32 / self.s, (p.y - l.at.top) as f32 / self.s);
        Some((i, self.places(l).into_iter().find(|(_, q)| q.has(x, y)).map(|x| x.0)))
    }

    /// Open the sub-menu under level `i`'s highlighted row, if it has one.
    fn enter(&mut self, i: usize, first: bool) -> bool {
        let Some(k) = self.levels[i].hot.filter(|&k| k < TOOL) else { return false };
        let l = &self.levels[i];
        let x = &rows_at(&self.m.rows, &l.path)[k];
        if !x.enabled || !matches!(x.kind, Kind::Sub(_)) {
            return false;
        }
        let mut path = l.path.clone();
        path.push(k);
        if self.levels.get(i + 1).is_none_or(|n| n.path != path) {
            self.pop_to(i + 1);
            let l = &self.levels[i];
            let y = self.places(l).iter().find(|p| p.0 == k).map_or(0.0, |p| p.1.y) - PAD;
            let pt = POINT { x: l.at.right - 4, y: l.at.top + (y * self.s) as i32 };
            let (at, like) = (l.at, l.g.sibling());
            self.push(path, pt, Some(at), &like);
        }
        if first {
            self.levels[i + 1].hot = rows_at(&self.m.rows, &self.levels[i + 1].path).iter().position(Row::live);
            DIRTY.set(true);
        }
        true
    }

    fn choose(&mut self, i: usize) -> Option<Kind> {
        let k = self.levels[i].hot?;
        if k >= TOOL {
            let t = self.m.tools[k - TOOL];
            return t.3.then_some(Kind::Cmd(t.2));
        }
        let x = &rows_at(&self.m.rows, &self.levels[i].path)[k];
        if !x.live() || self.enter(i, false) {
            return None;
        }
        Some(rows_at(&self.m.rows, &self.levels[i].path)[k].kind.clone())
    }

    fn step(&mut self, d: i32) {
        let i = self.levels.len() - 1;
        let l = &self.levels[i];
        let live: Vec<usize> = self
            .places(l)
            .iter()
            .map(|p| p.0)
            .filter(|&k| if k >= TOOL { self.m.tools[k - TOOL].3 } else { rows_at(&self.m.rows, &l.path)[k].live() })
            .collect();
        if live.is_empty() {
            return;
        }
        // Down from nothing starts at the first row, not at the icons.
        let n = live.len() as i32;
        let at = match l.hot.and_then(|h| live.iter().position(|&k| k == h)) {
            Some(p) => (p as i32 + d).rem_euclid(n),
            None if d > 0 => live.iter().position(|&k| k < TOOL).unwrap_or(0) as i32,
            None => n - 1,
        };
        let k = live[at as usize];
        let q = self.places(l).iter().find(|p| p.0 == k).unwrap().1;
        let l = &mut self.levels[i];
        l.hot = Some(k);
        let h = (l.at.bottom - l.at.top) as f32 / self.s;
        if q.y < PAD {
            l.scroll += q.y - PAD;
        } else if q.bottom() > h - PAD {
            l.scroll += q.bottom() - h + PAD;
        }
        DIRTY.set(true);
    }

    fn key(&mut self, k: VIRTUAL_KEY) -> Result<Option<Kind>, ()> {
        let top = self.levels.len() - 1;
        match k {
            VK_ESCAPE | VK_LEFT if top > 0 => self.pop_to(top),
            VK_ESCAPE | VK_MENU | VK_F10 => return Err(()),
            VK_DOWN => self.step(1),
            VK_UP => self.step(-1),
            VK_LEFT if self.levels[0].hot.is_some_and(|h| h >= TOOL) => self.step(-1),
            VK_RIGHT if self.levels[0].hot.is_some_and(|h| h >= TOOL) => self.step(1),
            VK_RIGHT => {
                self.enter(top, true);
            }
            VK_RETURN | VK_SPACE => {
                if !self.enter(top, true) {
                    return Ok(self.choose(top));
                }
            }
            _ => {
                if let Some(c) = char::from_u32(k.0 as u32).filter(char::is_ascii_alphanumeric) {
                    let c = c.to_ascii_lowercase();
                    let rows = rows_at(&self.m.rows, &self.levels[top].path);
                    let with: Vec<usize> =
                        (0..rows.len()).filter(|&i| rows[i].live() && rows[i].letter == Some(c)).collect();
                    let hot = self.levels[top].hot;
                    if let Some(&next) = with.iter().find(|&&i| Some(i) > hot).or(with.first()) {
                        self.levels[top].hot = Some(next);
                        DIRTY.set(true);
                        if with.len() == 1 && !self.enter(top, true) {
                            return Ok(self.choose(top));
                        }
                    }
                }
            }
        }
        Ok(None)
    }
}

/// Drop separators left with nothing between them after hiding entries.
fn tidy(rows: &mut [Row], from: usize) {
    let mut open = true; // a separator here would follow another one
    for i in from..rows.len() {
        match rows[i].kind {
            Kind::Sep if open => rows[i].kind = Kind::Hidden,
            Kind::Sep => open = true,
            Kind::Hidden => {}
            _ => open = false,
        }
    }
    if open
        && let Some(i) = (0..rows.len()).rev().find(|&i| !matches!(rows[i].kind, Kind::Hidden))
        && matches!(rows[i].kind, Kind::Sep)
    {
        rows[i].kind = Kind::Hidden;
    }
}

fn work_area(p: POINT) -> RECT {
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST), &mut mi);
    }
    mi.rcWork
}

/// Show a menu at a screen point and wait for a choice. `log` prints timings.
pub fn show(owner: HWND, m: &mut Menu, pt: POINT, like: Gfx, t: Theme, log: bool) -> Option<Kind> {
    let start = std::time::Instant::now();
    CANCEL.set(false);
    let keep = if m.host.is_some() { SEEN.with(|s| s.borrow().get(&m.kind).copied().unwrap_or(8)) } else { 0 };
    let s = like.scale;
    let mut o = Open { ext_at: m.rows.len(), m, t, s, owner, levels: vec![], keep };
    o.push(vec![], pt, None, &like);
    if log {
        println!("menu on screen {:.1} ms", start.elapsed().as_secs_f64() * 1000.0);
    }
    let mut told = !log || o.m.host.is_none();
    let timer = 77;
    // Windows reports a pointer at rest too, when a menu opens under it.
    let mut rest = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut rest);
    }
    let out = loop {
        o.take_replies();
        if !told && o.keep == 0 {
            told = true;
            println!("other programs' entries {:.1} ms", start.elapsed().as_secs_f64() * 1000.0);
        }
        if DIRTY.replace(false) {
            let mut ls = std::mem::take(&mut o.levels);
            ls.iter_mut().for_each(|l| o.draw(l));
            o.levels = ls;
        }
        let mut msg = MSG::default();
        if CANCEL.get() {
            break None;
        }
        unsafe {
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                PostQuitMessage(msg.wParam.0 as i32);
                break None;
            }
        }
        let (lx, ly) = ((msg.lParam.0 & 0xffff) as i16 as i32, (msg.lParam.0 >> 16 & 0xffff) as i16 as i32);
        match msg.message {
            WM_KEYDOWN | WM_SYSKEYDOWN => match o.key(VIRTUAL_KEY(msg.wParam.0 as u16)) {
                Err(()) => break None,
                Ok(Some(k)) => break Some(k),
                Ok(None) => {}
            },
            WM_CHAR | WM_SYSCHAR | WM_KEYUP | WM_SYSKEYUP => {}
            WM_TIMER if msg.wParam.0 == timer && msg.hwnd == o.levels[0].hwnd => {
                unsafe {
                    let _ = KillTimer(Some(msg.hwnd), timer);
                }
                // The pointer rested on a row: open its sub-menu, close others.
                if let Some(i) = o.levels.iter().rposition(|l| l.hot.is_some())
                    && !o.enter(i, false)
                {
                    o.pop_to(i + 1);
                }
            }
            WM_MOUSEMOVE..=WM_MOUSELAST | WM_NCMOUSEMOVE..=WM_NCMBUTTONDBLCLK => {
                let mut p = POINT { x: lx, y: ly };
                let nc = msg.message < WM_MOUSEFIRST;
                if !nc && msg.message != WM_MOUSEWHEEL && msg.message != WM_MOUSEHWHEEL {
                    unsafe {
                        let _ = ClientToScreen(msg.hwnd, &mut p);
                    }
                }
                if msg.message == WM_MOUSEMOVE && std::mem::replace(&mut rest, p) == p {
                    continue;
                }
                let hit = o.hit(p);
                match (msg.message, hit) {
                    (WM_MOUSEMOVE, Some((i, k))) => {
                        if o.levels[i].hot != k {
                            // Deeper levels lose their highlight; parents keep theirs.
                            o.levels[i + 1..].iter_mut().for_each(|l| l.hot = None);
                            o.levels[i].hot = k;
                            DIRTY.set(true);
                            unsafe {
                                SetTimer(Some(o.levels[0].hwnd), timer, 140, None);
                            }
                        }
                    }
                    (WM_LBUTTONUP | WM_RBUTTONUP, Some((i, k))) => {
                        o.levels[i].hot = k;
                        if let Some(k) = o.choose(i) {
                            break Some(k);
                        }
                    }
                    (WM_MOUSEWHEEL, Some((i, _))) => {
                        let l = &mut o.levels[i];
                        let room = (l.total - (l.at.bottom - l.at.top) as f32 / s).max(0.0);
                        l.scroll = (l.scroll - (msg.wParam.0 >> 16) as i16 as f32 / 120.0 * 60.0).clamp(0.0, room);
                        DIRTY.set(true);
                    }
                    (
                        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_NCLBUTTONDOWN | WM_NCRBUTTONDOWN
                        | WM_NCMBUTTONDOWN | WM_LBUTTONDBLCLK,
                        None,
                    ) => {
                        // A click elsewhere closes the menu and then counts as usual.
                        unsafe {
                            let _ = PostMessageW(Some(msg.hwnd), msg.message, msg.wParam, msg.lParam);
                        }
                        break None;
                    }
                    _ => {}
                }
            }
            _ => unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
    };
    unsafe {
        let _ = KillTimer(Some(o.levels[0].hwnd), timer);
    }
    if log {
        fn dump(v: &[Row], d: usize) {
            for x in v.iter().filter(|x| !matches!(x.kind, Kind::Hidden)) {
                println!(
                    "{}{} {}",
                    "    ".repeat(d + 1),
                    if matches!(x.kind, Kind::Sep) { "---" } else { &x.label },
                    if x.enabled { "" } else { "(off)" }
                );
                if let Kind::Sub(s) = &x.kind {
                    dump(s, d + 1);
                }
            }
        }
        dump(&o.m.rows, 0);
    }
    o.pop_to(0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn labels_and_letters() {
        let x = Row::new("Cu&t\tCtrl+X", Kind::Note);
        assert_eq!((x.label.as_str(), x.keys.as_str(), x.letter), ("Cut", "Ctrl+X", Some('t')));
        let x = Row::new("R && D", Kind::Note);
        assert_eq!((x.label.as_str(), x.letter), ("R & D", Some('r')));
    }
    #[test]
    fn separators_collapse() {
        let k = |s: &str| Row::new(s, Kind::Path(s.into()));
        let mut v = vec![k("own"), Row::sep(), Row::sep(), k("a"), Row::sep(), Row::sep(), k("b"), Row::sep()];
        tidy(&mut v, 2);
        let left: String = v
            .iter()
            .filter_map(|x| match x.kind {
                Kind::Sep => Some('-'),
                Kind::Hidden => None,
                _ => Some('x'),
            })
            .collect();
        assert_eq!(left, "x-x-x");
        let mut v = vec![k("own"), Row::sep()];
        tidy(&mut v, 2);
        assert!(matches!(v[1].kind, Kind::Hidden));
    }
}
