//! Wallpapers from Wallpaper Engine, if it is installed. We list them and ask the
//! program to show one, with the commands it offers for that; it does the drawing.
use crate::engine::{Entry, Listing};
use crate::shell::{Pidl, VirtualItem};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use windows::Data::Json::JsonObject;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Threading::*;
use windows_core::{HSTRING, PWSTR, Result};

const APP: &str = "431960";

pub struct Project {
    pub dir: PathBuf,
    pub title: String,
    /// "scene", "video", "web" or "application"; empty for a changed copy of another.
    pub kind: String,
    pub file: String,
    pub preview: String,
}
/// What `project.json` says.
fn read(text: &str, dir: &Path) -> Option<Project> {
    let j = JsonObject::Parse(&HSTRING::from(text.trim_start_matches('\u{feff}'))).ok()?;
    let s = |k: &str| j.GetNamedString(&HSTRING::from(k)).map(|v| v.to_string_lossy()).unwrap_or_default();
    let title = Some(s("title"))
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| dir.file_name().unwrap_or_default().to_string_lossy().into_owned());
    Some(Project { dir: dir.into(), title, kind: s("type").to_lowercase(), file: s("file"), preview: s("preview") })
}
pub fn project(dir: &Path) -> Option<Project> {
    read(&std::fs::read_to_string(dir.join("project.json")).ok()?, dir)
}
/// The picture for a wallpaper's folder. `None`: it is not one.
pub fn preview(dir: &str) -> Option<String> {
    let l = dir.to_lowercase();
    if !l.contains(r"\content\431960\") && !l.contains(r"\wallpaper_engine\projects\") {
        return None;
    }
    let p = project(Path::new(dir))?;
    inside(&p.dir, &p.preview).map(|f| f.to_string_lossy().into_owned())
}
/// A file named in a project, which was made by a stranger: only one of its own.
fn inside(dir: &Path, name: &str) -> Option<PathBuf> {
    let plain = !name.is_empty() && Path::new(name).components().all(|c| matches!(c, std::path::Component::Normal(_)));
    plain.then(|| dir.join(name)).filter(|f| f.is_file())
}

/// The folders of Steam's libraries, from its `libraryfolders.vdf`.
fn libraries(vdf: &str) -> Vec<PathBuf> {
    vdf.lines()
        .filter_map(|l| {
            let mut p = l.split('"').skip(1).step_by(2);
            (p.next()? == "path").then(|| p.next()).flatten().map(|v| PathBuf::from(v.replace(r"\\", r"\")))
        })
        .collect()
}
fn steam() -> Vec<PathBuf> {
    let Some(s) = crate::replace::read(r"Software\Valve\Steam", "SteamPath") else { return vec![] };
    let root = PathBuf::from(s.replace('/', r"\"));
    let mut v =
        std::fs::read_to_string(root.join(r"steamapps\libraryfolders.vdf")).map(|t| libraries(&t)).unwrap_or_default();
    v.push(root);
    v
}

pub struct Found {
    /// Missing until it was started once: Steam only puts down an installer.
    pub exe: Option<PathBuf>,
    /// Steam has it.
    pub owned: bool,
    /// Folders with a folder for each wallpaper.
    pub roots: Vec<PathBuf>,
}
pub fn find() -> Option<Found> {
    let (mut exe, mut roots, mut owned) = (running(), vec![], false);
    let mut homes: Vec<PathBuf> = vec![];
    for l in steam() {
        // A library it was once in can still have its settings and nothing to run.
        if l.join(format!(r"steamapps\appmanifest_{APP}.acf")).is_file() {
            homes.push(l.join(r"steamapps\common\wallpaper_engine"));
            owned = true;
        }
        roots.push(l.join(format!(r"steamapps\workshop\content\{APP}")));
    }
    let named =
        crate::replace::read(r"Software\WallpaperEngine", "installPath").map(PathBuf::from).filter(|p| p.is_file());
    homes.extend(exe.iter().chain(&named).filter_map(|p| p.parent().map(PathBuf::from)));
    for h in &homes {
        roots.extend([h.join(r"projects\myprojects"), h.join(r"projects\defaultprojects")]);
        for n in ["wallpaper64.exe", "wallpaper32.exe"] {
            exe = exe.or_else(|| Some(h.join(n)).filter(|p| p.is_file()));
        }
    }
    roots.retain(|r| r.is_dir());
    roots.sort();
    roots.dedup_by(|a, b| a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()));
    (exe.is_some() || !roots.is_empty()).then_some(Found { exe, owned, roots })
}
/// The program that is running now.
fn running() -> Option<PathBuf> {
    unsafe {
        let (mut ids, mut n) = (vec![0u32; 4096], 0);
        EnumProcesses(ids.as_mut_ptr(), (ids.len() * 4) as u32, &mut n).ok()?;
        ids.iter().take(n as usize / 4).find_map(|&id| {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id).ok()?;
            let (mut b, mut n) = ([0u16; 1024], 1024);
            let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(b.as_mut_ptr()), &mut n).is_ok();
            let _ = CloseHandle(h);
            let p = PathBuf::from(String::from_utf16_lossy(&b[..if ok { n as usize } else { 0 }]));
            let name = p.file_name()?.to_string_lossy().to_lowercase();
            (name == "wallpaper64.exe" || name == "wallpaper32.exe").then_some(p)
        })
    }
}

pub fn projects(f: &Found) -> Vec<Project> {
    let mut v: Vec<Project> = f
        .roots
        .iter()
        .filter_map(|r| std::fs::read_dir(r).ok())
        .flatten()
        .flatten()
        .filter_map(|d| project(&d.path()))
        .collect();
    v.retain(|p| !p.kind.is_empty() || !p.preview.is_empty());
    v
}
/// Add them to the Backgrounds place.
pub fn list(l: &mut Listing, v: &mut Vec<VirtualItem>) {
    let Some(f) = find() else { return };
    for p in projects(&f) {
        let t = std::fs::metadata(&p.dir).map_or(0, |m| std::os::windows::fs::MetadataExt::last_write_time(&m) as i64);
        l.push(&p.title.encode_utf16().collect::<Vec<_>>(), Entry { modified: t, ..Default::default() });
        let kind = match p.kind.as_str() {
            "video" => "videos",
            "web" => "web pages",
            "application" => "programs",
            "scene" => "scenes",
            _ => "presets",
        };
        v.push(VirtualItem {
            pidl: Pidl(std::ptr::null_mut()),
            parse: p.dir.to_string_lossy().into_owned(),
            is_fs: false,
            folder: false,
            type_name: format!("Wallpaper Engine: {kind}"),
            space: None,
            props: vec![],
            pinned: false,
        });
    }
}

fn control(exe: &Path, args: &[&str]) -> std::io::Result<()> {
    Command::new(exe).current_dir(exe.parent().unwrap()).arg("-control").args(args).spawn().map(|_| ())
}
/// The number it knows a screen by, out of its settings.
fn number(config: &str, id: &str) -> Option<i32> {
    let j = JsonObject::Parse(&HSTRING::from(config.trim_start_matches('\u{feff}'))).ok()?;
    let at = |o: &JsonObject, k: &str| o.GetNamedObject(&HSTRING::from(k)).ok();
    let id = id.replace('\\', "/");
    // One entry for each user of the PC, next to a few of another kind. By
    // reference: the iterator is empty once its object is gone.
    let users: Vec<JsonObject> = (&j).into_iter().filter_map(|u| u.Value().ok()?.GetObject().ok()).collect();
    let maps = users.iter().filter_map(|u| at(&at(&at(u, "general")?, "user")?, "monitormap"));
    let all: Vec<(String, f64)> = maps
        .flat_map(|m| {
            (&m).into_iter()
                .filter_map(|s| {
                    Some((
                        s.Key().ok()?.to_string_lossy(),
                        s.Value().ok()?.GetObject().ok()?.GetNamedNumber(&HSTRING::from("location")).ok()?,
                    ))
                })
                .collect::<Vec<_>>()
        })
        .collect();
    all.iter().find(|x| x.0.eq_ignore_ascii_case(&id)).map(|x| x.1 as i32)
}
/// Screens by their names and places from the left.
fn numbers(exe: &Path, screens: &[(usize, String)]) -> Vec<String> {
    let c = std::fs::read_to_string(exe.with_file_name("config.json")).unwrap_or_default();
    screens.iter().map(|(i, id)| number(&c, id).unwrap_or(*i as i32).to_string()).collect()
}
/// A video that needs nothing but a player.
pub fn film(dir: &str) -> Option<String> {
    let p = project(Path::new(dir)).filter(|p| p.kind == "video")?;
    inside(&p.dir, &p.file).map(|f| f.to_string_lossy().into_owned())
}
pub fn ready() -> bool {
    find().is_some_and(|f| f.exe.is_some())
}
/// Start it if need be, which is when it hears commands.
fn started() -> Result<PathBuf> {
    if let Some(e) = running() {
        return Ok(e);
    }
    let f = find().ok_or_else(missing)?;
    match &f.exe {
        Some(e) => drop(Command::new(e).current_dir(e.parent().unwrap()).arg("-silent").spawn()?),
        None if f.owned => crate::shell::run("steam://rungameid/431960", "", "", "open"),
        None => return Err(missing()),
    }
    let t = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(200));
        if let Some(e) = running() {
            std::thread::sleep(Duration::from_millis(2500));
            return Ok(e);
        }
        if t.elapsed() > Duration::from_secs(if f.exe.is_some() { 10 } else { 60 }) {
            return Err(failed("Wallpaper Engine is still being set up. Try again when it has started."));
        }
    }
}
pub fn open(dir: &str, screens: &[(usize, String)]) -> Result<()> {
    let exe = started()?;
    let file = Path::new(dir).join("project.json").to_string_lossy().into_owned();
    for n in numbers(&exe, screens) {
        control(&exe, &["openWallpaper", "-file", &file, "-monitor", &n])?;
    }
    Ok(())
}
/// Take its wallpapers off these screens, or off all, if it runs.
pub fn close(screens: Option<&[(usize, String)]>) {
    if let Some(exe) = running() {
        match screens {
            Some(s) => numbers(&exe, s).iter().for_each(|n| drop(control(&exe, &["closeWallpaper", "-monitor", n]))),
            None => drop(control(&exe, &["closeWallpaper"])),
        }
    }
}
/// Its own window, for all it can do beyond this.
pub fn window() -> Result<()> {
    let exe = started()?;
    Ok(Command::new(&exe).current_dir(exe.parent().unwrap()).args(["-control", "openWindow"]).spawn().map(|_| ())?)
}
fn failed(s: &str) -> windows_core::Error {
    windows_core::Error::new(windows::Win32::Foundation::E_FAIL, s)
}
fn missing() -> windows_core::Error {
    failed("Wallpaper Engine was not found on this PC.")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_projects_and_libraries() {
        let d = Path::new(r"C:\x\123");
        let p = read(
            "\u{feff}{\"title\":\"A \\u00e9\",\"type\":\"Scene\",\"file\":\"scene.json\",\"preview\":\"p.gif\"}",
            d,
        )
        .unwrap();
        assert_eq!((p.title.as_str(), p.kind.as_str(), p.preview.as_str()), ("A é", "scene", "p.gif"));
        assert_eq!(read("{}", d).unwrap().title, "123");
        assert!(read("nonsense", d).is_none());
        let v = libraries(
            "\"libraryfolders\"\n{\n \"0\"\n {\n  \"path\"\t\t\"C:\\\\Program Files (x86)\\\\Steam\"\n  \"label\" \"\"\n }\n}",
        );
        assert_eq!(v, [PathBuf::from(r"C:\Program Files (x86)\Steam")]);
    }
    #[test]
    fn knows_its_numbers_for_screens() {
        let c = r##"{"?installdirectory":"C:/x","USER":{"general":{"user":{"monitormap":{"//?/DISPLAY#A#5&1&0&UID1#{e6}":{"location":1},"//?/DISPLAY#B#5&1&0&UID2#{e6}":{"location":0}}}}}}"##;
        assert_eq!(number(c, r"\\?\DISPLAY#a#5&1&0&UID1#{e6}"), Some(1));
        assert_eq!(number(c, r"\\?\DISPLAY#B#5&1&0&UID2#{e6}"), Some(0));
        assert_eq!(number(c, r"\\?\DISPLAY#C"), None);
        assert_eq!(number("", "x"), None);
    }
    #[test]
    fn stays_in_the_project() {
        let d = Path::new(r"C:\Windows\System32");
        assert!(inside(d, "notepad.exe").is_some());
        for bad in ["", r"..\explorer.exe", r"C:\Windows\explorer.exe", r"\\server\x\y.png", r"\Windows\explorer.exe"] {
            assert!(inside(d, bad).is_none(), "{bad}");
        }
    }
}
