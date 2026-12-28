//! Dragging tabs: along the strip, onto another window's strip, or out into a
//! window of their own. Every window is its own process, so a tab moves by
//! handing over what it needs to open again; it is closed here only after the
//! other window has answered that it has it.
use super::*;
use crate::ui::TITLE_H;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;

/// Posted to the window under a dragged tab. wParam 1: the tab is at the screen
/// point in lParam; 0: it has left.
pub const WM_TAB: u32 = WM_APP + 20;
/// Marks our `WM_COPYDATA`; changes if the text format ever does.
pub const MOVE_TAB: usize = 0x5357_5401;
/// How far outside the strip a tab still counts as being in it.
const SLACK: f32 = 20.0;

#[derive(PartialEq)]
pub struct Held {
    id: u64,
    /// Where in the tab it was grabbed.
    off: f32,
    start: (f32, f32),
    pub x: f32,
    /// Its place before the drag.
    from: usize,
    pub moving: bool,
    pub out: bool,
    /// The other window whose strip it is over.
    over: Option<isize>,
}
impl Held {
    pub fn left(&self) -> f32 {
        self.x - self.off
    }
}

thread_local! {
    /// The picture that follows the pointer, and its live thumbnail.
    static GHOST: RefCell<Option<(HWND, isize)>> = const { RefCell::new(None) };
    /// Set while the whole window is dragged by its only tab.
    static MOVING: RefCell<Option<Option<isize>>> = const { RefCell::new(None) };
}

impl App {
    pub(super) fn grab_tab(&mut self, x: f32, y: f32) {
        let left = 8.0 + self.cur as f32 * (self.tab_w() + 2.0);
        self.drag = Drag::Tab(Held {
            id: self.tabs[self.cur].id,
            off: x - left,
            start: (x, y),
            x,
            from: self.cur,
            moving: false,
            out: false,
            over: None,
        });
    }

    pub(super) fn drag_tab(&mut self, x: f32, y: f32) {
        let (pt, n, cw, tw) = (self.to_screen(x, y), self.tabs.len(), self.client.0 as f32 / self.scale, self.tab_w());
        let Drag::Tab(h) = &mut self.drag else { return };
        if self.tabs[self.cur].id != h.id {
            self.cancel_tab(); // the keyboard changed or closed the tab
            return;
        }
        h.x = x;
        if !h.moving {
            if (x - h.start.0).abs().max((y - h.start.1).abs()) <= 5.0 {
                return;
            }
            h.moving = true;
            if n == 1 {
                self.drag = Drag::None;
                self.acts.push(Act::MoveWindow);
                return;
            }
        }
        h.out = y < -SLACK || y > TITLE_H + SLACK || x < -SLACK || x > cw + SLACK;
        let over = if h.out { strip_under(pt, &[]).filter(|w| *w != self.hwnd.0 as isize) } else { None };
        let was = std::mem::replace(&mut h.over, over);
        if was != over
            && let Some(w) = was
        {
            tell(w, None);
        }
        if let Some(w) = over {
            tell(w, Some(pt));
        }
        let (out, left) = (h.out, h.left());
        if !out {
            let to = ((left - 8.0) / (tw + 2.0)).round().clamp(0.0, (n - 1) as f32) as usize;
            self.put_tab(to);
        }
        self.acts.push(Act::Ghost(out.then_some(pt)));
        self.hover = None;
        self.redraw();
    }

    /// Move the current tab to another place in the strip.
    fn put_tab(&mut self, to: usize) {
        if to != self.cur {
            let t = self.tabs.remove(self.cur);
            self.cur = to.min(self.tabs.len());
            self.tabs.insert(self.cur, t);
        }
    }

    pub(super) fn drop_tab(&mut self, h: Held, x: f32, y: f32) {
        if !h.moving {
            return;
        }
        self.acts.push(Act::Ghost(None));
        if h.out && self.tabs[self.cur].id == h.id {
            let pt = self.to_screen(x, y);
            self.acts.push(match h.over {
                Some(w) => Act::HandTab(w, pt),
                None => Act::TearTab(pt, h.off),
            });
        }
    }

    /// Escape, or something else took the mouse: all as before.
    pub(super) fn cancel_tab(&mut self) -> bool {
        if !matches!(self.drag, Drag::Tab(_)) {
            return false;
        }
        let Drag::Tab(h) = std::mem::replace(&mut self.drag, Drag::None) else { return false };
        unsafe {
            let _ = ReleaseCapture();
        }
        if self.tabs[self.cur].id == h.id {
            self.put_tab(h.from);
        }
        if let Some(w) = h.over {
            tell(w, None);
        }
        self.acts.push(Act::Ghost(None));
        self.redraw();
        h.moving
    }

    /// The gap between tabs that is nearest to a point.
    pub(super) fn slot(&self, x: f32) -> usize {
        ((x - 8.0) / (self.tab_w() + 2.0)).round().clamp(0.0, self.tabs.len() as f32) as usize
    }

    /// Open a tab that comes from another window.
    pub(super) fn take_tab(&mut self, text: &str, at: usize) -> bool {
        self.drop_tab = None;
        self.next_id += 1;
        let Some(t) = unpack(text, self.next_id) else { return false };
        // A drag of our own would go on with the wrong tab.
        self.cancel_tab();
        let at = at.min(self.tabs.len());
        self.tabs.insert(at, t);
        if self.cur >= at && self.tabs.len() > 1 {
            self.cur += 1;
        }
        self.load(at);
        self.switch(at);
        true
    }
}

// ------------------------------------------------------------------ the text form

/// A tab as text, a field per line, no longer than `room` bytes: the selection
/// goes first if it does not fit, then the oldest history.
pub fn pack(t: &Tab, room: usize) -> String {
    let mut s = format!("path\t{}\nlook\t{}\nscroll\t{}\n", t.loc.path, t.look.text(), t.scroll);
    if t.searching {
        s += &format!("find\t{}\n", t.query);
    }
    let mut add = |k: &str, v: &str| {
        let ok = !v.contains(['\n', '\r']) && s.len() + v.len() + 8 <= room;
        if ok {
            s += &format!("{k}\t{v}\n");
        }
        ok
    };
    // Nearest steps first, so that a full message loses the oldest.
    for (k, v) in [("back", &t.back), ("fwd", &t.fwd)] {
        let _ = v.iter().rev().take(50).all(|x| add(k, &x.path));
    }
    let _ = t.selected().into_iter().take(2000).all(|i| add("sel", &t.list.name(i)));
    s
}

pub fn unpack(s: &str, id: u64) -> Option<Tab> {
    let all =
        |k: &str| s.lines().filter_map(|l| l.split_once('\t').filter(|x| x.0 == k).map(|x| x.1)).collect::<Vec<_>>();
    let one = |k: &str| all(k).first().copied();
    let mut t = Tab::new(id, Loc::new(one("path").filter(|p| !p.is_empty())?), Look::parse(one("look")?)?);
    let steps = |k: &str| all(k).into_iter().rev().map(Loc::new).collect::<Vec<_>>();
    (t.back, t.fwd) = (steps("back"), steps("fwd"));
    t.restore = one("scroll").and_then(|v| v.parse().ok()).filter(|v: &f32| v.is_finite());
    let sel: Vec<String> = all("sel").into_iter().map(Into::into).collect();
    if !sel.is_empty() {
        t.pending = Some((sel, false));
    }
    if let Some(q) = one("find").filter(|q| !q.is_empty()) {
        (t.query, t.searching) = (q.into(), true);
    }
    Some(t)
}

// ------------------------------------------------------------------ other windows

fn tell(w: isize, pt: Option<POINT>) {
    let l = pt.map_or(0, |p| (p.y as i16 as u16 as isize) << 16 | p.x as i16 as u16 as isize);
    unsafe {
        let _ = PostMessageW(Some(HWND(w as _)), WM_TAB, WPARAM(pt.is_some() as usize), LPARAM(l));
    }
}

/// The SwiftExplorer window whose tab strip is what one sees at this point.
fn strip_under(pt: POINT, skip: &[HWND]) -> Option<isize> {
    let ghost = GHOST.with_borrow(|g| g.map(|g| g.0));
    unsafe {
        let mut next = GetTopWindow(None).ok();
        while let Some(w) = next {
            next = GetWindow(w, GW_HWNDNEXT).ok();
            let mut q = RECT::default();
            if skip.contains(&w)
                || Some(w) == ghost
                || !IsWindowVisible(w).as_bool()
                || IsIconic(w).as_bool()
                || GetWindowRect(w, &mut q).is_err()
                || !PtInRect(&q, pt).as_bool()
            {
                continue;
            }
            // Leave out what is not really there: the wide invisible border,
            // windows on other desktops, and overlays that let clicks through.
            let mut gone = 0u32;
            let _ = DwmGetWindowAttribute(w, DWMWA_CLOAKED, &mut gone as *mut _ as _, 4);
            let seen =
                DwmGetWindowAttribute(w, DWMWA_EXTENDED_FRAME_BOUNDS, &mut q as *mut _ as _, size_of::<RECT>() as u32)
                    .is_err()
                    || PtInRect(&q, pt).as_bool();
            if gone != 0 || !seen || GetWindowLongW(w, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 != 0 {
                continue;
            }
            let mut b = [0u16; 32];
            let n = GetClassNameW(w, &mut b) as usize;
            let mut p = pt;
            let _ = ScreenToClient(w, &mut p);
            return (String::from_utf16_lossy(&b[..n]) == "SwiftExplorer"
                && p.y as f32 <= TITLE_H * GetDpiForWindow(w) as f32 / 96.0)
                .then_some(w.0 as isize);
        }
    }
    None
}

/// Give the current tab to another window.
pub(super) fn hand_over(hwnd: HWND, to: isize, pt: POINT) {
    let Some((id, text)) = with(|a| {
        let t = &a.tabs[a.cur];
        (t.id, format!("at\t{},{}\n{}", pt.x, pt.y, pack(t, 200_000)))
    }) else {
        return;
    };
    let to = HWND(to as _);
    let data = COPYDATASTRUCT { dwData: MOVE_TAB, cbData: text.len() as u32, lpData: text.as_ptr() as _ };
    let mut got = 0;
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(to, Some(&mut pid));
        let _ = AllowSetForegroundWindow(pid);
        SendMessageTimeoutW(
            to,
            WM_COPYDATA,
            WPARAM(hwnd.0 as usize),
            LPARAM(&data as *const _ as isize),
            SMTO_ABORTIFHUNG,
            3000,
            Some(&mut got),
        );
    }
    if got == 1 {
        with(|a| a.drop_moved(id));
    } else {
        tell(to.0 as isize, None);
        with(|a| a.tab().note = "That window did not take the tab.".into());
    }
}

/// The other side of `hand_over`.
pub(super) fn receive(h: HWND, l: LPARAM) -> bool {
    let text = unsafe {
        let Some(d) = (l.0 as *const COPYDATASTRUCT).as_ref() else { return false };
        if d.dwData != MOVE_TAB || d.lpData.is_null() || d.cbData > 1 << 20 {
            return false;
        }
        String::from_utf8_lossy(std::slice::from_raw_parts(d.lpData as *const u8, d.cbData as usize)).into_owned()
    };
    let Some((x, y)) = text
        .lines()
        .next()
        .and_then(|t| t.strip_prefix("at\t")?.split_once(','))
        .and_then(|(x, y)| Some((x.parse().ok()?, y.parse().ok()?)))
    else {
        return false;
    };
    let mut p = POINT { x, y };
    unsafe {
        let _ = ScreenToClient(h, &mut p);
    }
    let ok = with(|a| {
        let at = a.slot(p.x as f32 / a.scale);
        a.take_tab(&text, at)
    }) == Some(true);
    if ok {
        unsafe {
            let _ = SetForegroundWindow(h);
        }
    }
    ok
}

/// Give the current tab a window of its own, under the pointer.
pub(super) fn tear_off(hwnd: HWND, pt: POINT, off: f32) {
    // A command line holds 32,767 characters.
    let Some((id, text, scale)) = with(|a| (a.tabs[a.cur].id, pack(&a.tabs[a.cur], 24_000), a.scale)) else { return };
    let place = unsafe {
        let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        let _ = GetWindowPlacement(hwnd, &mut p);
        let q = p.rcNormalPosition;
        let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mut m);
        let d = GetDpiForWindow(hwnd);
        let edge = GetSystemMetricsForDpi(SM_CXFRAME, d) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, d);
        let y = (pt.y - (24.0 * scale) as i32).clamp(m.rcWork.top, (m.rcWork.bottom - 100).max(m.rcWork.top));
        format!("{},{y},{},{}", pt.x - ((off + 8.0) * scale) as i32 - edge, q.right - q.left, q.bottom - q.top)
    };
    let done =
        std::env::current_exe().and_then(|e| std::process::Command::new(e).args(["--tab", &place, &text]).spawn());
    with(|a| match done {
        Ok(_) => a.drop_moved(id),
        Err(e) => a.tab().note = format!("The tab could not get its own window: {e}"),
    });
}

impl App {
    /// A tab that now lives in another window.
    fn drop_moved(&mut self, id: u64) {
        if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
            self.close_tab(i);
        }
    }
}

// ------------------------------------------------------------------ what one sees

/// A small live picture of this window beside the pointer.
pub(super) fn ghost(hwnd: HWND, at: Option<POINT>) {
    let Some(pt) = at else {
        if let Some((h, t)) = GHOST.take() {
            unsafe {
                let _ = DwmUnregisterThumbnail(t);
                let _ = DestroyWindow(h);
            }
        }
        return;
    };
    unsafe {
        let k = GetDpiForWindow(hwnd) as f32 / 96.0;
        if GHOST.with_borrow(|g| g.is_none()) {
            let mut c = RECT::default();
            let _ = GetClientRect(hwnd, &mut c);
            let w = (260.0 * k) as i32;
            let t = w * c.bottom.max(1) / c.right.max(1);
            let inst = GetModuleHandleW(None).unwrap_or_default();
            unsafe extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
                unsafe { DefWindowProcW(h, m, w, l) }
            }
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(plain),
                hInstance: inst.into(),
                lpszClassName: w!("SwiftGhost"),
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let Ok(h) = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                w!("SwiftGhost"),
                w!(""),
                WS_POPUP,
                0,
                0,
                w,
                t,
                Some(hwnd),
                None,
                Some(inst.into()),
                None,
            ) else {
                return;
            };
            let round = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(h, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as _, 4);
            let thumb = DwmRegisterThumbnail(h, hwnd).unwrap_or(0);
            let p = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_SOURCECLIENTAREAONLY,
                rcDestination: RECT { left: 0, top: 0, right: w, bottom: t },
                fVisible: true.into(),
                fSourceClientAreaOnly: true.into(),
                ..Default::default()
            };
            let _ = DwmUpdateThumbnailProperties(thumb, &p);
            GHOST.set(Some((h, thumb)));
        }
        if let Some((h, _)) = GHOST.with_borrow(|g| *g) {
            let _ = SetWindowPos(
                h,
                Some(HWND_TOPMOST),
                pt.x + (14.0 * k) as i32,
                pt.y + (18.0 * k) as i32,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }
}

/// The only tab drags the whole window, with Windows' own move and its snapping.
/// Let go over another window's strip, it joins that window.
pub(super) fn move_window(hwnd: HWND) {
    unsafe {
        let _ = ReleaseCapture();
        if GetKeyState(VK_LBUTTON.0 as i32) >= 0 {
            return;
        }
        let place = || {
            let mut q = RECT::default();
            let _ = GetWindowRect(hwnd, &mut q);
            q
        };
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let was = place();
        MOVING.set(Some(None));
        SendMessageW(
            hwnd,
            WM_SYSCOMMAND,
            Some(WPARAM((SC_MOVE | HTCAPTION) as usize)),
            Some(LPARAM((pt.y as i16 as u16 as isize) << 16 | pt.x as i16 as u16 as isize)),
        );
        let over = MOVING.take().flatten();
        see_through(hwnd, false);
        let Some(to) = over else { return };
        let _ = GetCursorPos(&mut pt);
        // Escape puts the window back; then it stays.
        if place() == was {
            tell(to, None);
        } else {
            hand_over(hwnd, to, pt);
        }
    }
}

/// `WM_MOVING`: show where the tab would go.
pub(super) fn moving(hwnd: HWND) {
    let Some(was) = MOVING.with_borrow(|m| *m) else { return };
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let over = strip_under(pt, &[hwnd]);
    if was != over {
        if let Some(w) = was {
            tell(w, None);
        }
        // Or this window would hide the strip it is about to join.
        see_through(hwnd, over.is_some());
        MOVING.set(Some(over));
    }
    if let Some(w) = over {
        tell(w, Some(pt));
    }
}

fn see_through(h: HWND, on: bool) {
    unsafe {
        let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        if on == (ex & WS_EX_LAYERED.0 != 0) {
            return;
        }
        SetWindowLongW(h, GWL_EXSTYLE, (ex ^ WS_EX_LAYERED.0) as i32);
        if on {
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 110, LWA_ALPHA);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tab_as_text() {
        let look =
            Look { cols: None, view: View::Tiles, sort: SortBy::Size, desc: true, then: None, group: GroupBy::Type };
        let mut t = Tab::new(1, Loc::new(r"C:\a b\ü, ='%"), look.clone());
        t.back = [THIS_PC, r"C:\", r"C:\a b"].map(Loc::new).into();
        t.fwd = vec![Loc::new(r"\\srv\share\x")];
        t.scroll = 123.5;
        let s = pack(&t, 24_000);
        let u = unpack(&s, 7).unwrap();
        let paths = |v: &[Loc]| v.iter().map(|l| l.path.clone()).collect::<Vec<_>>();
        assert_eq!((u.id, &u.loc.path, &u.look, u.restore), (7, &t.loc.path, &look, Some(123.5)));
        assert_eq!((paths(&u.back), paths(&u.fwd)), (paths(&t.back), paths(&t.fwd)));
        assert!(!u.searching && u.pending.is_none());
        (t.query, t.searching) = ("*.rs".into(), true);
        let u = unpack(&pack(&t, 24_000), 7).unwrap();
        assert!(u.searching && u.query == "*.rs");
        // Too long: still whole lines, and the newest steps survive.
        t.back = (0..500).map(|i| Loc::new(&format!(r"C:\{}\{i}", "x".repeat(200)))).collect();
        let s = pack(&t, 3000);
        assert!(s.len() <= 3000);
        assert!(unpack(&s, 1).unwrap().back.last().unwrap().path.ends_with(r"\499"));
        for bad in ["", "path\t\n", "path\tC:\\\nlook\tno", "look\tDetails,Name,false,None"] {
            assert!(unpack(bad, 1).is_none(), "{bad}");
        }
    }
}
