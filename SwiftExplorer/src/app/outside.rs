//! The window as other programs see and steer it.
use super::*;

/// What the window shows, as `announce` tells it.
pub(crate) struct Seen {
    pub path: String,
    pub title: String,
    pub loading: bool,
    pub focus: Option<i32>,
}

pub(crate) fn seen() -> Option<Seen> {
    with(|a| {
        let t = &a.tabs[a.cur];
        Seen {
            path: t.loc.path.clone(),
            title: t.title.clone(),
            loading: t.loading,
            focus: (t.focus < t.order.len()).then_some(t.focus as i32),
        }
    })
}

/// The place on screen, if it is another one.
pub(crate) fn moved_from(was: &str) -> Option<String> {
    with(|a| Some(&a.tabs.get(a.cur)?.loc.path).filter(|p| *p != was).cloned()).flatten()
}

pub(crate) fn items(selected: bool) -> Vec<String> {
    with(|a| {
        let t = &a.tabs[a.cur];
        t.order.iter().map(|&i| i as usize).filter(|&i| !selected || t.sel[i]).map(|i| t.path(i)).collect()
    })
    .unwrap_or_default()
}

/// Do something to the window from outside, and what follows from it.
pub(super) fn from_outside(f: impl FnOnce(&mut App)) -> bool {
    let Some(h) = with(|a| {
        f(a);
        a.redraw();
        a.hwnd
    }) else {
        return false;
    };
    let _ = unsafe { PostMessageW(Some(h), WM_NULL, WPARAM(0), LPARAM(0)) }; // runs what is queued
    true
}

pub(crate) fn browse(path: &str) {
    from_outside(|a| a.go(path));
}

pub(crate) fn history(way: i32) {
    from_outside(|a| {
        a.cmd(match way {
            -1 => Cmd::Back,
            1 => Cmd::Forward,
            _ => Cmd::Refresh,
        })
    });
}

/// Select by name, or take the selection away. A folder still being read does it when it is there.
pub(crate) fn choose(names: Vec<String>, on: bool, only: bool) -> bool {
    from_outside(|a| {
        let t = a.tab();
        if t.loading {
            if on {
                match &mut t.pending {
                    Some((v, _)) if !only => v.extend(names),
                    p => *p = Some((names, false)),
                }
            }
            return;
        }
        if only {
            t.clear_sel();
        }
        let want: HashSet<String> = names.iter().map(|n| n.to_lowercase()).collect();
        for p in 0..t.order.len() {
            if want.contains(&t.list.name(t.order[p] as usize).to_lowercase()) {
                t.set(p, on);
                if on {
                    (t.focus, t.anchor) = (p, p);
                }
            }
        }
        a.reveal();
        a.sel_changed();
    })
}

/// Accept what other programs pass to explorer.exe: `/select,C:\\a.txt`,
/// `/e,C:\\folder`, `/root,C:\\folder`. Returns the name to select.
pub(crate) fn explorer_args(a: &mut Vec<String>) -> Option<String> {
    if !a.first()?.starts_with('/') {
        return None;
    }
    // An unquoted path with spaces arrives in pieces.
    let all = a.join(" ");
    a.clear();
    let (mut select, mut path) = (false, String::new());
    for p in all.split(',') {
        match p.trim().to_lowercase().as_str() {
            "/select" => select = true,
            "/e" | "/n" | "/root" | "/separate" | "" => {}
            _ if path.is_empty() => path = p.trim().trim_matches('"').into(),
            _ => path += &format!(",{p}"),
        }
    }
    if path.is_empty() {
        return None;
    }
    if select && let Some((d, n)) = shell::split(&path) {
        a.push(d);
        return Some(n);
    }
    a.push(path);
    None
}
