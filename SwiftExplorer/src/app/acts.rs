//! What runs its own message loop or leaves the window, done after the app is no longer borrowed.
use super::*;

/// Archives that can be unpacked.
pub fn is_packed(e: &str) -> bool {
    matches!(e, ".zip" | ".7z" | ".rar" | ".tar" | ".gz" | ".tgz" | ".bz2" | ".xz" | ".zst" | ".cab" | ".iso")
}

/// Turn "shell:Downloads" and the like into a real path.
pub(crate) fn resolve(p: &str) -> String {
    // Windows has two names for Home.
    if p.to_uppercase().contains("{F874310E-B6B7-47DC-BC84-B9E6B38F5903}") {
        return HOME.into();
    }
    if !p.to_lowercase().starts_with("shell:") {
        return p.into();
    }
    Pidl::parse(p).ok().and_then(|p| p.name(SIGDN_DESKTOPABSOLUTEPARSING)).unwrap_or_else(|| p.into())
}

pub(super) fn expand_env(s: &str) -> String {
    let mut b = vec![0u16; 4096];
    let n = unsafe {
        windows::Win32::System::Environment::ExpandEnvironmentStringsW(PCWSTR(wide(s).as_ptr()), Some(&mut b))
    } as usize;
    if n == 0 || n > b.len() { s.into() } else { String::from_utf16_lossy(&b[..n - 1]) }
}

/// Whether something exists, without waiting long for a server that is gone.
pub(super) fn there(p: &str, f: fn(&std::fs::Metadata) -> bool) -> bool {
    let p = p.to_string();
    work::within(1500, move || std::fs::metadata(p).is_ok_and(|m| f(&m))) == Some(true)
}

pub(super) fn link_target(lnk: &str) -> Option<String> {
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        l.cast::<IPersistFile>().ok()?.Load(PCWSTR(wide(lnk).as_ptr()), STGM_READ).ok()?;
        let mut b = [0u16; 1024];
        l.GetPath(&mut b, std::ptr::null_mut(), 0).ok()?;
        let s = String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0)?]);
        (!s.is_empty()).then_some(s)
    }
}

pub(super) fn shortcut_folder(lnk: &str) -> Option<String> {
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        l.cast::<IPersistFile>().ok()?.Load(PCWSTR(wide(lnk).as_ptr()), STGM_READ).ok()?;
        let mut b = [0u16; 1024];
        l.GetPath(&mut b, std::ptr::null_mut(), 0).ok()?;
        let p = String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0)?]);
        std::fs::metadata(&p).ok()?.is_dir().then_some(p)
    }
}

pub(super) fn new_window(p: &str) {
    if let Ok(e) = std::env::current_exe() {
        let _ = std::process::Command::new(e).arg(p).spawn();
    }
}

pub(super) fn run_acts(hwnd: HWND) {
    while let Some(a) = with(|a| if a.acts.is_empty() { None } else { Some(a.acts.remove(0)) }).flatten() {
        let note = |r: Result<()>| {
            if let Err(e) = r
                && e.code() != ERROR_CANCELLED.to_hresult()
            {
                with(|a| a.tab().note = e.message().trim().to_string());
            }
        };
        match a {
            Act::Menu(m, pt) => {
                if let Some(Kind::Cmd(c)) = popup(hwnd, &mut Menu { rows: rows(m), ..Default::default() }, pt) {
                    with(|a| a.cmd(c));
                }
            }
            Act::Rows(rows, pt) => match popup(hwnd, &mut Menu { rows, ..Default::default() }, pt) {
                Some(Kind::Cmd(c)) => drop(with(|a| a.cmd(c))),
                Some(Kind::Path(p)) => drop(with(|a| a.show_item(&p))),
                _ => {}
            },
            Act::MapDrive(on) => {
                let Some((g, t, at)) = with(|a| {
                    // A shared folder that is selected or open is the likely one.
                    let share = |p: &str| p.starts_with(r"\\") && p[2..].trim_end_matches('\\').contains('\\');
                    let sel = a.sel_paths();
                    let at = match &sel[..] {
                        [p] if share(p) => p.clone(),
                        _ => Some(a.tabs[a.cur].loc.path.clone()).filter(|p| share(p)).unwrap_or_default(),
                    };
                    a.gfx.as_ref().map(|g| (g.sibling(), a.theme, at))
                })
                .flatten() else {
                    continue;
                };
                crate::netdrive::open(
                    hwnd,
                    on,
                    &at,
                    g,
                    t,
                    |drive| {
                        with(|a| a.go(&drive));
                    },
                    |gone| {
                        with(|a| a.leave(gone));
                    },
                );
            }
            Act::PathMenu(path, pt) => path_menu(hwnd, &path, pt),
            Act::Context { mut menu, target, file, pt, ext, dir, at } => {
                let Some(tx) = with(|a| a.tx.clone()) else { continue };
                if !matches!(&target, Target::Items(v) if v.is_empty()) {
                    menu.host = Some(Host::start(tx, target, ext, file, dir));
                }
                let got = popup(hwnd, &mut menu, pt);
                match (got, menu.host.take()) {
                    (Some(Kind::Cmd(c)), _) => {
                        with(|a| match at {
                            Some(p) => a.cmd_at(c, &p),
                            None => a.cmd(c),
                        });
                    }
                    (Some(Kind::Ext(id)), Some(h)) => h.run(Req::Run(id)),
                    (Some(Kind::App(i)), Some(h)) => h.run(Req::App(i)),
                    _ => {}
                }
            }
            Act::Dropped { files, to, pt } => {
                let item = |l: &str, c: Cmd| Row::new(l, Kind::Cmd(c));
                let mut m = Menu {
                    rows: vec![
                        item("&Copy here", Cmd::CopyHere),
                        item("&Move here", Cmd::MoveHere),
                        item("Create &shortcuts here", Cmd::LinkHere),
                        Row::sep(),
                        Row::new("Cancel", Kind::Path(String::new())),
                    ],
                    ..Default::default()
                };
                let Some(Kind::Cmd(c)) = popup(hwnd, &mut m, pt) else { continue };
                let items: Vec<Pidl> = files.iter().filter_map(|f| Pidl::parse(f).ok()).collect();
                with(|a| match c {
                    Cmd::CopyHere => a.operate(Op::Copy { items, to }, false),
                    Cmd::MoveHere => a.operate(Op::Move { items, to }, false),
                    _ => work::make(a.tx.clone(), to.clone(), false, move || {
                        files.iter().map(|f| crate::info::make_link_in(f, &to)).collect()
                    }),
                });
            }
            // Its properties are those of the computer, which Settings shows.
            Act::Props(p) if p == [THIS_PC] => shell::run("ms-settings:about", "", "", "open"),
            Act::Props(p) => {
                let Some((g, t, log)) = with(|a| a.gfx.as_ref().map(|g| (g.sibling(), a.theme, a.timing))).flatten()
                else {
                    continue;
                };
                props::open(Some(hwnd), p, g, t, log, false);
            }
            Act::Versions(p) => {
                let Some((g, t, log)) = with(|a| a.gfx.as_ref().map(|g| (g.sibling(), a.theme, a.timing))).flatten()
                else {
                    continue;
                };
                props::open(Some(hwnd), vec![p], g, t, log, true);
            }
            Act::Places(rows, pt) => {
                if let Some(Kind::Path(p)) = popup(hwnd, &mut Menu { rows, ..Default::default() }, pt) {
                    with(|a| {
                        if p.starts_with("::") {
                            a.go(&p)
                        } else {
                            a.set_text(E_ADDR, &p);
                            a.go_typed();
                        }
                    });
                }
            }
            Act::New(p, dir, pt) => {
                let Some(tx) = with(|a| a.tx.clone()) else { continue };
                let mut m = Menu {
                    kind: "new".into(),
                    rows: vec![
                        Row::new("&Folder\tCtrl+Shift+N", Kind::Cmd(Cmd::NewFolder)).glyph(glyph(Cmd::NewFolder)),
                        Row::sep(),
                        Row::new("Loading…", Kind::Note),
                    ],
                    ..Default::default()
                };
                m.host = Some(Host::start(tx, Target::Folder(p), false, None, dir));
                match (popup(hwnd, &mut m, pt), m.host.take()) {
                    (Some(Kind::Cmd(c)), _) => drop(with(|a| a.cmd(c))),
                    (Some(Kind::Ext(id)), Some(h)) => h.run(Req::Run(id)),
                    _ => {}
                }
            }
            Act::Type(c) => {
                let Some(e) = with(|a| a.edits[E_FIND]) else { continue };
                unsafe {
                    let _ = SetFocus(Some(e));
                    let n = GetWindowTextLengthW(e);
                    SendMessageW(e, EM_SETSEL, Some(WPARAM(n as usize)), Some(LPARAM(n as isize)));
                    let _ = PostMessageW(Some(e), WM_CHAR, WPARAM(c as usize), LPARAM(1));
                }
            }
            Act::AskOpen(n) => {
                if let Some((look, tx)) = with(|a| (a.look(), a.tx.clone())) {
                    jobs::ask(
                        look,
                        jobs::Dialog {
                            title: format!("Open all {n} items?"),
                            text: "Each of them opens in a window or tab of its own.".into(),
                            buttons: vec![("Open", 1), ("Cancel", 0)],
                            ..Default::default()
                        },
                        move |b| {
                            if b == 1 {
                                tx.send(Msg::OpenAll(false));
                            }
                        },
                    );
                }
            }
            Act::RestoreAll => {
                if let Some((look, tx, p)) = with(|a| {
                    let t = &a.tabs[a.cur];
                    (
                        a.look(),
                        a.tx.clone(),
                        t.virt.iter().filter(|v| !v.pidl.0.is_null()).map(|v| v.pidl.clone()).collect::<Vec<_>>(),
                    )
                }) {
                    jobs::ask(
                        look,
                        jobs::Dialog {
                            title: "Restore everything in the Recycle Bin?".into(),
                            text: "All items go back to where they were deleted from.".into(),
                            buttons: vec![("Restore all", 1), ("Cancel", 0)],
                            ..Default::default()
                        },
                        move |b| {
                            if b == 1 {
                                let error = shell::invoke_verb(HWND::default(), &p, "undelete").err();
                                tx.send(Msg::OpDone {
                                    done: OpDone { undo: vec![], created: vec![], error },
                                    kind: OpKind::Do,
                                    rename: false,
                                    dir: RECYCLE.into(),
                                });
                            }
                        },
                    );
                }
            }
            Act::Drag(p, stand_in) => {
                note(shell::drag(hwnd, &p, stand_in).map(|_| ()));
                with(|a| {
                    a.drag = Drag::None;
                    a.drop_on = None;
                });
            }
            Act::Open(p, dir) => p.iter().for_each(|p| {
                let r = shell::open(hwnd, p, (!dir.is_empty()).then_some(&dir));
                // A device on the network with nothing to open shows what it is.
                match p.name(SIGDN_DESKTOPABSOLUTEPARSING) {
                    Some(n) if r.is_err() && n.starts_with("::") => {
                        with(|a| a.acts.push(Act::Props(vec![n])));
                    }
                    _ => note(r),
                }
            }),
            Act::Verb(p, v) => {
                note(shell::invoke_verb(hwnd, &p, v));
                if v.contains("home") {
                    with(|a| {
                        work::nav(a.tx.clone(), "pins".into(), (false, false));
                        a.reload_all(HOME);
                    });
                }
            }
            Act::Clip(p, cut) => {
                note(shell::clip_set(&p, cut));
                with(|a| a.can_paste = shell::clip_has_files());
            }
            Act::Paste(p, link) => note(shell::paste(hwnd, &p, link)),
            Act::Focus(h) => unsafe {
                if GetFocus() != h {
                    let _ = SetFocus(Some(h));
                }
            },
            Act::Preview(p) => show_preview(hwnd, p),
            Act::EmptyBin => empty_bin(),
            Act::Message(m) => {
                let (title, text) = m.split_once("\n\n").unwrap_or((&m, ""));
                if let Some(look) = with(|a| a.look()) {
                    jobs::ask(
                        look,
                        jobs::Dialog {
                            title: title.into(),
                            text: text.into(),
                            buttons: vec![("OK", 1)],
                            ..Default::default()
                        },
                        |_| {},
                    );
                }
            }
            Act::Full => full_screen(hwnd),
            Act::Ghost(pt) => tabs::ghost(hwnd, pt),
            Act::HandTab(to, pt) => tabs::hand_over(hwnd, to, pt),
            Act::TearTab(pt, off) => tabs::tear_off(hwnd, pt, off),
            Act::MoveWindow => tabs::move_window(hwnd),
            Act::Close => unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
        }
        with(|a| a.redraw());
    }
}

pub(super) fn clear_clip() {
    unsafe {
        let _ = OleSetClipboard(None::<&IDataObject>);
    }
}

/// Ask, then empty the Recycle Bin on every drive.
pub(super) fn empty_bin() {
    let Some((look, tx)) = with(|a| (a.look(), a.tx.clone())) else { return };
    let mut q = SHQUERYRBINFO { cbSize: size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    let _ = unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut q) };
    if q.i64NumItems == 0 {
        return with(|a| {
            a.tab().note = "The Recycle Bin is empty.".into();
            a.redraw();
        })
        .unwrap_or(());
    }
    let title = if q.i64NumItems == 1 {
        "Permanently delete the item in the Recycle Bin?".into()
    } else {
        format!("Permanently delete all {} items in the Recycle Bin?", crate::props::num(q.i64NumItems as u64))
    };
    let d = jobs::Dialog {
        title,
        text: format!("This frees {} and can't be undone.", engine::format_bytes(q.i64Size as u64)),
        buttons: vec![("Empty Recycle Bin", 1), ("Cancel", 0)],
        ..Default::default()
    };
    jobs::ask(look, d, move |b| {
        if b == 1 {
            let error = unsafe { SHEmptyRecycleBinW(None, None, SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI) }.err();
            tx.send(Msg::OpDone {
                done: OpDone { undo: vec![], created: vec![], error },
                kind: OpKind::Do,
                rename: false,
                dir: RECYCLE.into(),
            });
        }
    });
}

pub(super) fn full_screen(hwnd: HWND) {
    thread_local!(static WAS: RefCell<Option<WINDOWPLACEMENT>> = const { RefCell::new(None) });
    unsafe {
        let st = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        if let Some(p) = WAS.take() {
            SetWindowLongW(hwnd, GWL_STYLE, (st | WS_OVERLAPPEDWINDOW.0) as i32);
            let _ = SetWindowPlacement(hwnd, &p);
        } else {
            let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            let _ = GetWindowPlacement(hwnd, &mut p);
            WAS.set(Some(p));
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi);
            let q = mi.rcMonitor;
            SetWindowLongW(hwnd, GWL_STYLE, (st & !WS_OVERLAPPEDWINDOW.0) as i32);
            let _ = SetWindowPos(
                hwnd,
                None,
                q.left,
                q.top,
                q.right - q.left,
                q.bottom - q.top,
                SWP_FRAMECHANGED | SWP_NOZORDER,
            );
        }
    }
}

/// Host the preview handler registered for a file, as Explorer's pane does.
pub(super) fn show_preview(hwnd: HWND, path: Option<String>) {
    use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
    if let Some(h) = PREVIEW.take() {
        unsafe {
            let _ = h.Unload();
        }
    }
    let Some(path) = path else { return };
    let Some((q, scale)) = with(|a| (a.side_rect, a.scale)) else { return };
    let ext = path.rsplit('\\').next().and_then(|n| n.rfind('.').map(|p| n[p..].to_lowercase())).unwrap_or_default();
    let run = || -> Result<IPreviewHandler> {
        let none = || windows_core::Error::from(E_NOTIMPL);
        let id = shell::preview_clsid(&ext).ok_or_else(none)?;
        let w = wide(&path);
        unsafe {
            let h: IPreviewHandler = CoCreateInstance(&id, None, CLSCTX_LOCAL_SERVER)?;
            if let Ok(i) = h.cast::<IInitializeWithStream>() {
                i.Initialize(
                    &SHCreateStreamOnFileEx(
                        PCWSTR(w.as_ptr()),
                        (STGM_READ | STGM_SHARE_DENY_NONE).0,
                        0,
                        false,
                        None::<&IStream>,
                    )?,
                    STGM_READ.0,
                )?;
            } else if let Ok(i) = h.cast::<IInitializeWithFile>() {
                i.Initialize(PCWSTR(w.as_ptr()), STGM_READ.0)?;
            } else {
                h.cast::<IInitializeWithItem>()?.Initialize(&shell::item_from_path(&path)?, STGM_READ.0)?;
            }
            let k = |v: f32| (v * scale) as i32;
            let rc = RECT { left: k(q.x + 2.0), top: k(q.y), right: k(q.right()), bottom: k(q.bottom()) };
            h.SetWindow(hwnd, &rc)?;
            h.SetRect(&rc)?;
            h.DoPreview()?;
            Ok(h)
        }
    };
    match run() {
        Ok(h) => PREVIEW.set(Some(h)),
        Err(_) => {
            with(|a| a.preview = Preview::Note("No preview available.".into()));
        }
    }
}
