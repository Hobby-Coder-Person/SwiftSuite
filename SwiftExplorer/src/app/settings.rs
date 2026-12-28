//! The settings file.
use super::*;

/// The way a column goes at the first click: newest and largest first.
pub(super) fn starts_down(s: SortBy) -> bool {
    matches!(s, SortBy::Modified | SortBy::Size | SortBy::Created)
        || matches!(s, SortBy::Prop(i) if Col::Prop(i).starts_desc())
}

pub(super) fn settings_path() -> Option<std::path::PathBuf> {
    Some(std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("SwiftExplorer").join("settings.txt"))
}

pub fn load_settings(text: &str) -> (Settings, Option<[i32; 5]>) {
    let adv = |n: &str, d: u32| shell::explorer_setting(n).unwrap_or(d);
    let mut s = Settings {
        nav_pane: true,
        nav_w: 230.0,
        side: Side::None,
        side_w: 320.0,
        compact: adv("UseCompactMode", 0) == 1,
        hidden: adv("Hidden", 2) == 1,
        superhidden: adv("ShowSuperHidden", 0) == 1,
        ext: adv("HideFileExt", 1) == 0,
        fast_index: false,
        checks: adv("AutoCheckSelect", 0) == 1,
        one_click: shell::one_click(),
        icons_only: adv("IconsOnly", 0) == 1,
        tips: adv("ShowInfoTip", 1) == 1,
        status: adv("ShowStatusBar", 1) == 1,
        full_path: shell::full_path(),
        type_search: adv("TypeAhead", 0) == 1,
        start_pc: adv("LaunchTo", 2) == 1,
        nav_libraries: false,
        nav_network: true,
        nav_pc: true,
        nav_follow: adv("NavPaneExpandToCurrentFolder", 0) == 1,
        dark: None,
        col_w: Col::default_widths(),
        name_set: false,
        looks: HashMap::new(),
    };
    let mut place = None;
    for l in text.lines() {
        let Some((k, v)) = l.split_once('=') else { continue };
        let on = v == "1";
        match k {
            "nav_pane" => s.nav_pane = on,
            "nav_w" => s.nav_w = v.parse().unwrap_or(s.nav_w),
            "side" => {
                s.side = match v {
                    "details" => Side::Details,
                    "preview" => Side::Preview,
                    _ => Side::None,
                }
            }
            "side_w" => s.side_w = v.parse().unwrap_or(s.side_w),
            "compact" => s.compact = on,
            "hidden" => s.hidden = on,
            "ext" => s.ext = on,
            "fast_index" => s.fast_index = on,
            "protected" => s.superhidden = on,
            "checks" => s.checks = on,
            "one_click" => s.one_click = on,
            "start_pc" => s.start_pc = on,
            "nav_libraries" => s.nav_libraries = on,
            "nav_network" => s.nav_network = on,
            "nav_pc" => s.nav_pc = on,
            "nav_follow" => s.nav_follow = on,
            "name_set" => s.name_set = on,
            "theme" => {
                s.dark = match v {
                    "dark" => Some(true),
                    "light" => Some(false),
                    _ => None,
                }
            }
            "cols" => v
                .split(',')
                .zip(s.col_w.iter_mut())
                .for_each(|(a, b)| *b = a.parse::<f32>().unwrap_or(*b).clamp(48.0, 1200.0)),
            "window" => {
                let n: Vec<i32> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                place = n.try_into().ok();
            }
            "look" => {
                if let Some(l) = Look::parse(v)
                    && let Some(path) = v.splitn(5, ',').nth(4)
                {
                    s.looks.insert(path.into(), l);
                }
            }
            _ => {}
        }
    }
    (s, place)
}

pub fn settings_text(s: &Settings, place: [i32; 5]) -> String {
    let b = |v: bool| v as u8;
    let side = match s.side {
        Side::None => "none",
        Side::Details => "details",
        Side::Preview => "preview",
    };
    let join = |v: Vec<String>| v.join(",");
    let mut t = format!(
        "nav_pane={}\nnav_w={}\nside={side}\nside_w={}\ncompact={}\nhidden={}\next={}\nfast_index={}\ntheme={}\ncols={}\nwindow={}\n",
        b(s.nav_pane),
        s.nav_w,
        s.side_w,
        b(s.compact),
        b(s.hidden),
        b(s.ext),
        b(s.fast_index),
        match s.dark {
            Some(true) => "dark",
            Some(false) => "light",
            None => "auto",
        },
        join(s.col_w.iter().map(|x| x.to_string()).collect()),
        join(place.iter().map(|x| x.to_string()).collect())
    );
    for (k, v) in [
        ("protected", s.superhidden),
        ("checks", s.checks),
        ("one_click", s.one_click),
        ("start_pc", s.start_pc),
        ("nav_libraries", s.nav_libraries),
        ("nav_network", s.nav_network),
        ("nav_pc", s.nav_pc),
        ("nav_follow", s.nav_follow),
        ("name_set", s.name_set),
    ] {
        t += &format!("{k}={}\n", b(v));
    }
    for (p, l) in &s.looks {
        t += &format!("look={},{p}\n", l.text());
    }
    t
}

pub(super) fn save(h: HWND) {
    let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    unsafe {
        let _ = GetWindowPlacement(h, &mut p);
    }
    let q = p.rcNormalPosition;
    let text = with(|a| {
        (
            a.was.clone(),
            settings_text(
                &a.set,
                [q.left, q.top, q.right - q.left, q.bottom - q.top, (p.showCmd == SW_SHOWMAXIMIZED.0 as u32) as i32],
            ),
        )
    });
    if let (Some(f), Some((was, now))) = (settings_path(), text) {
        let _ = std::fs::create_dir_all(f.parent().unwrap());
        // Another window may have saved since this one started.
        let t = merge_settings(&was, &now, &std::fs::read_to_string(&f).unwrap_or_default());
        let new = f.with_extension(format!("{}.tmp", std::process::id()));
        if std::fs::write(&new, t).and_then(|_| std::fs::rename(&new, &f)).is_err() {
            let _ = std::fs::remove_file(&new);
        }
    }
}

/// What is in the file now, with what changed from `was` to `now` put in.
pub(super) fn merge_settings(was: &str, now: &str, file: &str) -> String {
    // Each folder with its own view has a line of its own.
    fn key(l: &str) -> &str {
        if l.starts_with("look=") { l.splitn(5, ',').nth(4).unwrap_or(l) } else { l.split('=').next().unwrap_or(l) }
    }
    let lines = |t: &str| {
        t.lines().filter(|l| l.contains('=')).map(|l| (key(l).to_string(), l.to_string())).collect::<Vec<_>>()
    };
    let (was, now, file) = (lines(was).into_iter().collect::<HashMap<_, _>>(), lines(now), lines(file));
    let there: HashMap<&String, &String> = file.iter().map(|x| (&x.0, &x.1)).collect();
    let ours: HashSet<&String> = now.iter().map(|x| &x.0).collect();
    let mut out: Vec<&String> = now
        .iter()
        .filter_map(|(k, l)| match (was.get(k) == Some(l), there.get(k)) {
            (true, Some(t)) => Some(*t),
            // Unchanged here and gone from the file: another window dropped it.
            (true, None) if l.starts_with("look=") && !file.is_empty() => None,
            _ => Some(l),
        })
        .collect();
    out.extend(file.iter().filter(|(k, _)| !ours.contains(k) && !was.contains_key(k)).map(|x| &x.1));
    out.iter().map(|l| format!("{l}\n")).collect()
}
