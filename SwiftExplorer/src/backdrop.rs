//! Desktop and lock screen backgrounds. Pictures are set through Windows, so its
//! Settings show the same. Videos and animated GIFs play in windows of a process
//! of our own, put between the wallpaper and the icons; closing it brings back
//! what Windows has. Nothing runs inside Explorer.
use crate::engine::{Entry, Listing, wide};
use crate::shell::{self, Pidl, VirtualItem};
use std::collections::HashSet;
use std::os::windows::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::RemoteDesktop::*;
use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{BOOL, BSTR, Error, Interface, PCWSTR, Result, implement, w};

const PICTURES: &[&str] = &[
    ".jpg", ".jpeg", ".jfif", ".png", ".bmp", ".dib", ".tif", ".tiff", ".heic", ".heif", ".avif", ".webp", ".jxr",
    ".wdp",
];
const MOVING: &[&str] = &[".mp4", ".m4v", ".mov", ".wmv", ".webm", ".mkv", ".avi", ".gif"];
/// `ext` with its dot, in small letters.
pub fn is_picture(ext: &str) -> bool {
    PICTURES.contains(&ext)
}
pub fn is_moving(ext: &str) -> bool {
    MOVING.contains(&ext)
}
fn ext_of(p: &str) -> String {
    std::path::Path::new(p).extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default()
}

/// How a picture fills the screen, in the order of Windows' own list.
pub const FITS: [(&str, DESKTOP_WALLPAPER_POSITION); 6] = [
    ("&Fill", DWPOS_FILL),
    ("F&it", DWPOS_FIT),
    ("&Stretch", DWPOS_STRETCH),
    ("&Tile", DWPOS_TILE),
    ("&Centre", DWPOS_CENTER),
    ("S&pan", DWPOS_SPAN),
];

#[derive(Clone, Debug)]
pub struct Screen {
    pub id: String,
    pub rect: RECT,
}

fn desk() -> Result<IDesktopWallpaper> {
    unsafe { CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL) }
}
/// The screens that are on, from left to right, by the names Explorer has for
/// them. Not asked of Explorer: that never answers while it restarts.
pub fn screens() -> Vec<Screen> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, l: LPARAM) -> BOOL {
        unsafe {
            let v = &mut *(l.0 as *mut Vec<Screen>);
            let mut i = MONITORINFOEXW::default();
            i.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            let mut d = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
            if GetMonitorInfoW(m, &mut i as *mut _ as _).as_bool()
                && EnumDisplayDevicesW(PCWSTR(i.szDevice.as_ptr()), 0, &mut d, EDD_GET_DEVICE_INTERFACE_NAME).as_bool()
            {
                let n = d.DeviceID.iter().position(|&c| c == 0).unwrap_or(0);
                v.push(Screen { id: String::from_utf16_lossy(&d.DeviceID[..n]), rect: i.monitorInfo.rcMonitor });
            }
            true.into()
        }
    }
    let mut v: Vec<Screen> = vec![];
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut v as *mut _ as isize)) };
    v.sort_by_key(|s| (s.rect.left, s.rect.top));
    v
}

/// One picture on one or all screens; several become a slide show.
pub fn set_picture(files: &[String], screen: Option<&str>) -> Result<()> {
    let d = desk()?;
    let Some(first) = files.first() else { return Ok(()) };
    if files.len() > 1 {
        let ids: Vec<Pidl> = files.iter().map(|f| Pidl::parse(f)).collect::<Result<_>>()?;
        let v: Vec<_> = ids.iter().map(|p| p.0 as *const _).collect();
        unsafe { d.SetSlideshow(&SHCreateShellItemArrayFromIDLists(&v)?)? };
        return forget(None);
    }
    let id = screen.map(wide);
    // The player would take the change for one made in Settings.
    if let Some(h) = there() {
        unsafe { SendMessageTimeoutW(h, EXPECT, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 1000, None) };
    }
    unsafe {
        d.SetWallpaper(id.as_ref().map_or(PCWSTR::null(), |s| PCWSTR(s.as_ptr())), PCWSTR(wide(first).as_ptr()))?
    };
    forget(screen)
}
pub fn set_fit(i: usize) -> Result<()> {
    unsafe { desk()?.SetPosition(FITS[i].1) }
}
/// The one in use, without asking Explorer, which may be busy.
pub fn fit() -> Option<usize> {
    let get = |n| crate::replace::read(r"Control Panel\Desktop", n);
    let p = match get("WallpaperStyle")?.as_str() {
        "10" => DWPOS_FILL,
        "6" => DWPOS_FIT,
        "2" => DWPOS_STRETCH,
        "22" => DWPOS_SPAN,
        _ if get("TileWallpaper").as_deref() == Some("1") => DWPOS_TILE,
        _ => DWPOS_CENTER,
    };
    FITS.iter().position(|f| f.1 == p)
}
/// The lock screen shows pictures only; Windows lets nobody play anything there.
pub fn set_lock(file: &str) -> Result<()> {
    use windows::Storage::StorageFile;
    use windows::System::UserProfile::LockScreen;
    let f = StorageFile::GetFileFromPathAsync(&file.into())?.join()?;
    LockScreen::SetImageFileAsync(&f)?.join()
}

/// Make files, or a wallpaper of Wallpaper Engine, the background. Screens count
/// from the left.
pub fn apply(files: &[String], screen: Option<usize>) -> Result<()> {
    let all = screens();
    let id = screen.and_then(|i| all.get(i)).map(|s| s.id.as_str());
    match files {
        [f] if is_moving(&ext_of(f)) && std::path::Path::new(f).is_file() => play(f, id),
        [d] if std::path::Path::new(d).join("project.json").is_file() => {
            // Its videos play here too, where it was never set up.
            if let Some(f) = crate::wallengine::film(d).filter(|_| !crate::wallengine::ready()) {
                return play(&f, id);
            }
            let on = numbered(id).unwrap_or_else(|| all.iter().map(|s| s.id.clone()).enumerate().collect());
            crate::wallengine::open(d, &on)?;
            forget(id)
        }
        _ => {
            crate::wallengine::close(numbered(id).as_deref());
            set_picture(files, id)
        }
    }
}

const GROUPS: [&str; 4] = ["Used before", "Pictures", "Videos and GIFs", "From Windows"];
/// Where a group stands in the Backgrounds place.
pub fn place(group: &str) -> u32 {
    GROUPS.iter().position(|g| *g == group).unwrap_or(GROUPS.len()) as u32
}
/// Everything that could be a background.
pub fn list(cancel: &AtomicBool) -> (Listing, Vec<VirtualItem>) {
    let (mut l, mut v, mut seen) = (Listing::default(), vec![], HashSet::new());
    let mut add = |p: PathBuf, m: std::fs::Metadata, group: &str| {
        let full = p.to_string_lossy().into_owned();
        if !m.is_file() || !seen.insert(full.to_lowercase()) {
            return;
        }
        let name: Vec<u16> = p.file_name().unwrap_or_default().to_string_lossy().encode_utf16().collect();
        l.push(
            &name,
            Entry {
                attrs: m.file_attributes(),
                size: m.len(),
                modified: m.last_write_time() as i64,
                created: m.creation_time() as i64,
                ..Default::default()
            },
        );
        v.push(VirtualItem {
            pidl: Pidl(std::ptr::null_mut()),
            parse: full,
            is_fs: true,
            folder: false,
            type_name: group.into(),
            space: None,
            props: vec![],
            pinned: false,
        });
    };
    for i in 0..5 {
        if let Some(p) = crate::replace::read(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\Wallpapers",
            &format!("BackgroundHistoryPath{i}"),
        )
        .map(PathBuf::from)
            && is_picture(&ext_of(&p.to_string_lossy()))
            && let Ok(m) = std::fs::metadata(&p)
        {
            add(p, m, GROUPS[0]);
        }
    }
    let known = |id| shell::known_folder(id).map(PathBuf::from);
    let web = known(&FOLDERID_Windows).map(|w| w.join(r"Web\Wallpaper"));
    for (root, own) in [(known(&FOLDERID_Pictures), true), (known(&FOLDERID_Videos), true), (web, false)] {
        // Not too deep: a whole archive of photographs would be no choice.
        let (mut todo, mut left) = (root.map(|r| (r, 0)).into_iter().collect::<Vec<_>>(), 3000);
        while let Some((d, depth)) = todo.pop() {
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                let (Ok(m), p) = (e.metadata(), e.path()) else { continue };
                if left == 0 || cancel.load(Relaxed) {
                    break;
                }
                let x = ext_of(&p.to_string_lossy());
                if m.is_dir() && !m.file_type().is_symlink() && depth < 2 {
                    todo.push((p, depth + 1));
                } else if m.file_attributes() & 6 == 0 && (is_picture(&x) || is_moving(&x)) {
                    left -= 1;
                    add(
                        p,
                        m,
                        if !own {
                            GROUPS[3]
                        } else if is_moving(&x) {
                            GROUPS[2]
                        } else {
                            GROUPS[1]
                        },
                    );
                }
            }
        }
    }
    crate::wallengine::list(&mut l, &mut v);
    (l, v)
}

// ------------------------------------------------------------------ what plays where

const ALL: &str = "*";
const RUN_NAME: &str = "SwiftExplorer background";
const CLASS: PCWSTR = w!("SwiftExplorerBackdrop");
const RELOAD: u32 = WM_APP + 1;
const PAUSE: u32 = WM_APP + 2;
const READY: u32 = WM_APP + 3;
const EXPECT: u32 = WM_APP + 4;

fn list_path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("SwiftExplorer").join("background.txt"))
}
/// Screen and file, one pair to a line.
fn parse(s: &str) -> Vec<(String, String)> {
    s.lines()
        .filter_map(|l| l.split_once('\t'))
        .filter(|x| !x.0.is_empty() && !x.1.is_empty())
        .map(|(a, b)| (a.into(), b.into()))
        .collect()
}
pub fn playing() -> Vec<(String, String)> {
    list_path().and_then(|p| std::fs::read_to_string(p).ok()).map(|s| parse(&s)).unwrap_or_default()
}
/// The list with one entry changed. `file`: None takes it away.
fn changed(
    mut v: Vec<(String, String)>,
    screens: &[String],
    screen: Option<&str>,
    file: Option<&str>,
) -> Vec<(String, String)> {
    let Some(s) = screen else { return file.map(|f| (ALL.to_string(), f.to_string())).into_iter().collect() };
    // What was for every screen stays on the others.
    if let Some(f) = v.iter().find(|x| x.0 == ALL).map(|x| x.1.clone()) {
        v = screens.iter().map(|s| (s.clone(), f.clone())).collect();
    }
    v.retain(|x| x.0 != s);
    v.extend(file.map(|f| (s.to_string(), f.to_string())));
    v
}
fn save(v: &[(String, String)]) -> Result<()> {
    let p = list_path().ok_or(Error::from(ERROR_PATH_NOT_FOUND))?;
    if v.is_empty() {
        let _ = std::fs::remove_file(&p);
        let _ = crate::replace::at_sign_in(RUN_NAME, None);
        return {
            tell(WM_CLOSE);
            Ok(())
        };
    }
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    std::fs::write(&p, v.iter().map(|(a, b)| format!("{a}\t{b}\n")).collect::<String>())?;
    let exe = std::env::current_exe()?;
    crate::replace::at_sign_in(RUN_NAME, Some(&format!("\"{}\" --background", exe.display())))?;
    if there().is_some() {
        tell(RELOAD);
    } else {
        std::process::Command::new(exe).arg("--background").spawn()?;
    }
    Ok(())
}
fn there() -> Option<HWND> {
    unsafe { FindWindowW(CLASS, None) }.ok()
}
fn tell(m: u32) {
    if let Some(h) = there() {
        let _ = unsafe { PostMessageW(Some(h), m, WPARAM(0), LPARAM(0)) };
    }
}
/// A screen with its place from the left; nothing for all of them.
fn numbered(screen: Option<&str>) -> Option<Vec<(usize, String)>> {
    screen.map(|s| screens().into_iter().map(|x| x.id).enumerate().filter(|x| x.1 == s).collect())
}
/// Play a video or GIF on one or all screens.
pub fn play(file: &str, screen: Option<&str>) -> Result<()> {
    if ext_of(file) != ".gif" {
        can_play(file)?;
    }
    crate::wallengine::close(numbered(screen).as_deref());
    let ids: Vec<String> = screens().into_iter().map(|s| s.id).collect();
    save(&changed(playing(), &ids, screen, Some(file)))
}
/// No longer play on this screen, or on any.
pub fn forget(screen: Option<&str>) -> Result<()> {
    let was = playing();
    if was.is_empty() {
        return Ok(());
    }
    let ids: Vec<String> = screens().into_iter().map(|s| s.id).collect();
    save(&changed(was, &ids, screen, None))
}
pub fn pause() {
    tell(PAUSE);
}
/// Whether Windows can decode it, found out before anything is changed.
fn can_play(file: &str) -> Result<()> {
    let look = || unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let r = MFCreateSourceReaderFromURL(PCWSTR(wide(file).as_ptr()), None)?;
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        r.SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &t)
    };
    look().map_err(|e| Error::new(e.code(), "Windows has no way to play this video. An MP4 file works best."))
}

// ------------------------------------------------------------------ the player process

/// Windows' own layers: the parent for our windows, and the one to be right under.
/// Since Windows 11 24H2 icons and wallpaper are both inside `Progman`; before,
/// the wallpaper had a window of its own behind it.
fn layer() -> Option<(HWND, Option<HWND>)> {
    unsafe {
        let prog = FindWindowW(w!("Progman"), None).ok()?;
        // Asks for the wallpaper to be drawn apart from the icons.
        SendMessageTimeoutW(prog, 0x052C, WPARAM(0xD), LPARAM(1), SMTO_NORMAL, 1000, None);
        if let Ok(icons) = FindWindowExW(Some(prog), None, w!("SHELLDLL_DefView"), None)
            && GetWindowLongPtrW(prog, GWL_EXSTYLE) as u32 & WS_EX_NOREDIRECTIONBITMAP.0 != 0
        {
            return Some((prog, Some(icons)));
        }
        let mut top = None;
        while let Ok(h) = FindWindowExW(None, top, w!("WorkerW"), None) {
            if FindWindowExW(Some(h), None, w!("SHELLDLL_DefView"), None).is_ok() {
                return FindWindowExW(None, Some(h), w!("WorkerW"), None).ok().map(|h| (h, None));
            }
            top = Some(h);
        }
        let icons = FindWindowExW(Some(prog), None, w!("SHELLDLL_DefView"), None).ok();
        Some((prog, icons))
    }
}

#[implement(IMFMediaEngineNotify)]
struct Heard {
    h: isize,
}
impl IMFMediaEngineNotify_Impl for Heard_Impl {
    fn EventNotify(&self, event: u32, _: usize, _: u32) -> Result<()> {
        // Comes on another thread.
        if event == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 as u32
            || event == MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY.0 as u32
        {
            let _ = unsafe { PostMessageW(Some(HWND(self.h as _)), READY, WPARAM(0), LPARAM(0)) };
        }
        Ok(())
    }
}

struct Video {
    engine: IMFMediaEngineEx,
}
impl Video {
    fn new(h: HWND, file: &str) -> Result<Video> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
            let mut a = None;
            MFCreateAttributes(&mut a, 4)?;
            let a = a.ok_or(Error::from(E_FAIL))?;
            let heard: IMFMediaEngineNotify = Heard { h: h.0 as isize }.into();
            a.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &heard)?;
            a.SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, h.0 as u64)?;
            a.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;
            if let Ok(m) = manager() {
                a.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &m)?;
            }
            let f: IMFMediaEngineClassFactory =
                CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let engine: IMFMediaEngineEx = f.CreateInstance(0, &a)?.cast()?;
            engine.SetMuted(true)?;
            engine.SetLoop(true)?;
            engine.SetAutoPlay(true)?;
            engine.SetSource(&BSTR::from(file))?;
            Ok(Video { engine })
        }
    }
    /// Fill the window and cut off what is too much, as the "Fill" of pictures does.
    fn fill(&self, w: i32, h: i32) {
        unsafe {
            let (mut vw, mut vh) = (0, 0);
            if self.engine.GetNativeVideoSize(Some(&mut vw), Some(&mut vh)).is_err() || vw == 0 || vh == 0 || h == 0 {
                return;
            }
            let (l, t) = cut(vw as f32 / vh as f32, w as f32 / h as f32);
            let src = MFVideoNormalizedRect { left: l, top: t, right: 1.0 - l, bottom: 1.0 - t };
            let _ =
                self.engine.UpdateVideoStream(Some(&src), Some(&RECT { left: 0, top: 0, right: w, bottom: h }), None);
        }
    }
}
impl Drop for Video {
    fn drop(&mut self) {
        let _ = unsafe { self.engine.Shutdown() };
    }
}
/// The share to leave out at the left and at the top, for a picture of the shape
/// `have` (width by height) to fill one of the shape `want`.
fn cut(have: f32, want: f32) -> (f32, f32) {
    if have > want { ((1.0 - want / have) / 2.0, 0.0) } else { (0.0, (1.0 - have / want) / 2.0) }
}
/// Decoding on the graphics card, where there is one.
fn manager() -> Result<IMFDXGIDeviceManager> {
    unsafe {
        let mut dev: Option<ID3D11Device> = None;
        for kind in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
            if D3D11CreateDevice(
                None,
                kind,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                None,
            )
            .is_ok()
                || D3D11CreateDevice(
                    None,
                    kind,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    None,
                    None,
                )
                .is_ok()
            {
                break;
            }
        }
        let dev = dev.ok_or(Error::from(E_FAIL))?;
        let _ = dev.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        let (mut token, mut m) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut m)?;
        let m: IMFDXGIDeviceManager = m.ok_or(Error::from(E_FAIL))?;
        m.ResetDevice(&dev, token)?;
        Ok(m)
    }
}

/// An animated GIF. Each picture changes only a part of the one before.
struct Gif {
    wic: IWICImagingFactory,
    dec: IWICBitmapDecoder,
    count: u32,
    next: u32,
    size: (u32, u32),
    canvas: Vec<u8>,
    /// The part to clear, or the whole to go back to, before the next one.
    after: After,
    target: ID2D1HwndRenderTarget,
    bmp: ID2D1Bitmap,
}
enum After {
    Keep,
    Clear(u32, u32, u32, u32),
    Restore(Vec<u8>),
}
impl Gif {
    fn new(h: HWND, file: &str, w: u32, hgt: u32) -> Result<Gif> {
        unsafe {
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let dec = wic.CreateDecoderFromFilename(
                PCWSTR(wide(file).as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )?;
            let mut size = (0, 0);
            dec.GetFrame(0)?.GetSize(&mut size.0, &mut size.1)?;
            if let Ok(m) = dec.GetMetadataQueryReader() {
                size = (
                    number(&m, w!("/logscrdesc/Width")).unwrap_or(size.0),
                    number(&m, w!("/logscrdesc/Height")).unwrap_or(size.1),
                );
            }
            let f: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let hw = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: h,
                pixelSize: D2D_SIZE_U { width: w, height: hgt },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let target = f.CreateHwndRenderTarget(
                &D2D1_RENDER_TARGET_PROPERTIES { dpiX: 96.0, dpiY: 96.0, ..Default::default() },
                &hw,
            )?;
            let kind = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            let bmp = target.CreateBitmap(D2D_SIZE_U { width: size.0, height: size.1 }, None, 0, &kind)?;
            let count = dec.GetFrameCount()?;
            Ok(Gif {
                wic,
                dec,
                count,
                next: 0,
                size,
                canvas: vec![0; (size.0 * size.1 * 4) as usize],
                after: After::Keep,
                target,
                bmp,
            })
        }
    }
    /// Show the next picture; how long it stays, in milliseconds.
    fn step(&mut self) -> Result<u32> {
        let (w, h) = self.size;
        match std::mem::replace(&mut self.after, After::Keep) {
            After::Keep => {}
            After::Restore(c) => self.canvas = c,
            After::Clear(x, y, cw, ch) => (y..(y + ch).min(h)).for_each(|r| {
                let at = ((r * w + x.min(w)) * 4) as usize;
                self.canvas[at..at + (cw.min(w - x.min(w)) * 4) as usize].fill(0);
            }),
        }
        if self.next == 0 {
            self.canvas.fill(0);
        }
        unsafe {
            let f = self.dec.GetFrame(self.next)?;
            let m = f.GetMetadataQueryReader()?;
            let n = |k| number(&m, k).unwrap_or(0);
            let (x, y, wait, end) =
                (n(w!("/imgdesc/Left")), n(w!("/imgdesc/Top")), n(w!("/grctlext/Delay")), n(w!("/grctlext/Disposal")));
            let c = self.wic.CreateFormatConverter()?;
            c.Initialize(
                &f,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None::<&IWICPalette>,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
            let (mut fw, mut fh) = (0, 0);
            c.GetSize(&mut fw, &mut fh)?;
            let mut px = vec![0u8; (fw * fh * 4) as usize];
            c.CopyPixels(std::ptr::null(), fw * 4, &mut px)?;
            if end == 3 {
                self.after = After::Restore(self.canvas.clone());
            } else if end == 2 {
                self.after = After::Clear(x, y, fw, fh);
            }
            lay(&mut self.canvas, (w, h), &px, (fw, fh), (x, y));
            self.bmp.CopyFromMemory(None, self.canvas.as_ptr() as _, w * 4)?;
            self.paint()?;
            self.next = (self.next + 1) % self.count.max(1);
            // Browsers take the shortest waits for a mistake, and so do the makers of GIFs.
            Ok(if wait <= 1 { 100 } else { wait * 10 })
        }
    }
    fn paint(&self) -> Result<()> {
        unsafe {
            let s = self.target.GetSize();
            let (l, t) = cut(self.size.0 as f32 / self.size.1 as f32, s.width / s.height.max(1.0));
            let (w, h) = (self.size.0 as f32, self.size.1 as f32);
            self.target.BeginDraw();
            self.target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }));
            let (src, dst) = (
                D2D_RECT_F { left: l * w, top: t * h, right: w - l * w, bottom: h - t * h },
                D2D_RECT_F { left: 0.0, top: 0.0, right: s.width, bottom: s.height },
            );
            self.target.DrawBitmap(&self.bmp, Some(&dst), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, Some(&src));
            self.target.EndDraw(None, None)
        }
    }
}
fn number(m: &IWICMetadataQueryReader, k: PCWSTR) -> Option<u32> {
    unsafe {
        let mut v = Default::default();
        m.GetMetadataByName(k, &mut v).ok()?;
        windows::Win32::System::Com::StructuredStorage::PropVariantToUInt32(&v).ok()
    }
}
/// Put a picture with see-through parts on another one.
fn lay(on: &mut [u8], (w, h): (u32, u32), px: &[u8], (fw, fh): (u32, u32), (x, y): (u32, u32)) {
    for r in 0..fh.min(h.saturating_sub(y)) {
        for c in 0..fw.min(w.saturating_sub(x)) {
            let (s, d) = (((r * fw + c) * 4) as usize, (((y + r) * w + x + c) * 4) as usize);
            if px[s + 3] != 0 {
                on[d..d + 4].copy_from_slice(&px[s..s + 4]);
            }
        }
    }
}

enum Player {
    Video(Video),
    Gif(Gif),
}
struct Stage {
    h: HWND,
    rect: RECT,
    player: Option<Player>,
    still: bool,
}
impl Stage {
    fn new(parent: HWND, under: Option<HWND>, rect: RECT, file: &str) -> Result<Stage> {
        unsafe {
            let inst = GetModuleHandleW(None)?;
            let mut p = [POINT { x: rect.left, y: rect.top }];
            MapWindowPoints(None, Some(parent), &mut p);
            let (w, hgt) = (rect.right - rect.left, rect.bottom - rect.top);
            let h = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("SwiftExplorerStage"),
                w!(""),
                WS_CHILD,
                p[0].x,
                p[0].y,
                w,
                hgt,
                Some(parent),
                None,
                Some(inst.into()),
                None,
            )?;
            SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA)?;
            let made = if ext_of(file) == ".gif" {
                Gif::new(h, file, w as u32, hgt as u32).map(Player::Gif)
            } else {
                Video::new(h, file).map(Player::Video)
            };
            let player = made.inspect_err(|_| drop(DestroyWindow(h)))?;
            SetWindowPos(h, Some(under.unwrap_or(HWND_TOP)), p[0].x, p[0].y, w, hgt, SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
            let mut s = Stage { h, rect, player: Some(player), still: false };
            s.tick();
            Ok(s)
        }
    }
    fn size(&self) -> (i32, i32) {
        (self.rect.right - self.rect.left, self.rect.bottom - self.rect.top)
    }
    fn tick(&mut self) {
        if let Some(Player::Gif(g)) = &mut self.player
            && !self.still
            && let Ok(ms) = g.step()
        {
            unsafe { SetTimer(Some(self.h), 1, ms, None) };
        }
    }
    fn rest(&mut self, on: bool) {
        if self.still == on {
            return;
        }
        self.still = on;
        match &self.player {
            Some(Player::Video(v)) => drop(unsafe { if on { v.engine.Pause() } else { v.engine.Play() } }),
            Some(Player::Gif(_)) => self.tick(),
            None => {}
        }
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        self.player = None; // while there is still a window to draw in
        let _ = unsafe { DestroyWindow(self.h) };
    }
}

#[derive(Default)]
struct Show {
    stages: Vec<Stage>,
    /// By the user, and because nobody can see it.
    paused: bool,
    locked: bool,
    /// What Windows' own background was, to notice a new choice.
    native: String,
}
thread_local! {
    static SHOW: std::cell::RefCell<Show> = Default::default();
}

/// Picture, colour, slide show or Spotlight, and which picture.
fn native() -> String {
    let kind =
        crate::replace::number(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Wallpapers", "BackgroundType");
    let mut b = [0u16; 600];
    let _ = unsafe {
        SystemParametersInfoW(SPI_GETDESKWALLPAPER, b.len() as u32, Some(b.as_mut_ptr() as _), Default::default())
    };
    let n = b.iter().position(|&c| c == 0).unwrap_or(0);
    format!("{}|{}", kind.unwrap_or(0), String::from_utf16_lossy(&b[..n]))
}

impl Show {
    fn build(&mut self) {
        self.stages.clear();
        let list = playing();
        self.native = native();
        let Some((parent, under)) = layer() else { return };
        for s in screens() {
            if let Some((_, f)) = list.iter().find(|x| x.0 == s.id).or_else(|| list.iter().find(|x| x.0 == ALL)) {
                match Stage::new(parent, under, s.rect, f) {
                    Ok(x) => self.stages.push(x),
                    Err(e) => eprintln!("{f}: {e}"),
                }
            }
        }
        self.look();
    }
    /// Rest where a window covers the whole screen.
    fn look(&mut self) {
        let mut p = SYSTEM_POWER_STATUS::default();
        let saver = unsafe { GetSystemPowerStatus(&mut p) }.is_ok() && p.SystemStatusFlag == 1;
        let all = self.paused || self.locked || saver;
        let over = if all { vec![] } else { big_windows() };
        for s in &mut self.stages {
            let r = work_area(&s.rect);
            let hidden =
                over.iter().any(|o| o.left <= r.left && o.top <= r.top && o.right >= r.right && o.bottom >= r.bottom);
            s.rest(all || hidden);
        }
    }
}
fn work_area(r: &RECT) -> RECT {
    unsafe {
        let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(MonitorFromRect(r, MONITOR_DEFAULTTONEAREST), &mut i).as_bool() { i.rcWork } else { *r }
    }
}
/// Where ordinary windows are, without the see-through ones.
fn big_windows() -> Vec<RECT> {
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        unsafe {
            let v = &mut *(l.0 as *mut Vec<RECT>);
            let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(h, GWL_EXSTYLE) as u32);
            if !IsWindowVisible(h).as_bool()
                || IsIconic(h).as_bool()
                || ex.contains(WS_EX_TRANSPARENT)
                || ex.contains(WS_EX_TOOLWINDOW)
            {
                return true.into();
            }
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
            let c = crate::handover::class_of(h);
            let mut r = RECT::default();
            if cloaked == 0
                && c != "Progman"
                && c != "WorkerW"
                && GetWindowRect(h, &mut r).is_ok()
                && r.right - r.left > 600
            {
                v.push(r);
            }
            true.into()
        }
    }
    let mut v: Vec<RECT> = vec![];
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut v as *mut _ as isize)) };
    v
}

unsafe extern "system" fn stage_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let with = |f: &dyn Fn(&mut Stage)| {
        SHOW.with(|s| {
            if let Ok(mut s) = s.try_borrow_mut()
                && let Some(x) = s.stages.iter_mut().find(|x| x.h == h)
            {
                f(x);
            }
        })
    };
    match m {
        WM_TIMER => with(&|s| s.tick()),
        READY => with(&|s| {
            let (w, h) = s.size();
            if let Some(Player::Video(v)) = &s.player {
                v.fill(w, h);
            }
        }),
        // Explorer went and took our windows, being their parent, with it. A video
        // that lost its window never lets go of it, so begin again.
        WM_DESTROY if SHOW.with(|s| s.try_borrow().is_ok()) => again(),
        WM_NCHITTEST => return LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => return LRESULT(1),
        _ => return unsafe { DefWindowProcW(h, m, w, l) },
    }
    LRESULT(0)
}

fn again() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg("--background").spawn();
    }
    crate::engine::leave();
}

unsafe extern "system" fn main_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let with = |f: &dyn Fn(&mut Show)| {
        SHOW.with(|s| {
            if let Ok(mut s) = s.try_borrow_mut() {
                f(&mut s)
            }
        });
    };
    unsafe {
        match m {
            RELOAD => with(&|s| s.build()),
            EXPECT => with(&|s| s.native.clear()),
            PAUSE => with(&|s| {
                s.paused = !s.paused;
                s.look();
            }),
            WM_TIMER if w.0 == 1 => with(&|s| s.look()),
            // Screens come and go one after the other.
            WM_TIMER => {
                let _ = KillTimer(Some(h), w.0);
                with(&|s| s.build());
            }
            WM_DISPLAYCHANGE => {
                SetTimer(Some(h), 2, 800, None);
            }
            WM_WTSSESSION_CHANGE => with(&|s| {
                s.locked = match w.0 as u32 {
                    WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT => true,
                    WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => false,
                    _ => s.locked,
                };
                s.look();
            }),
            // Another background was chosen in Windows' Settings: that is what is wanted
            // now. A slide show or Spotlight moves on by itself and means nothing.
            WM_SETTINGCHANGE if w.0 as u32 == SPI_SETDESKWALLPAPER.0 => {
                let now = native();
                let other = SHOW.with(|s| s.try_borrow().is_ok_and(|s| !s.native.is_empty() && s.native != now))
                    && (now.starts_with("0|") || now.starts_with("1|"));
                if other {
                    let _ = forget(None);
                }
            }
            WM_DESTROY => PostQuitMessage(0),
            _ if m != 0 && m == RegisterWindowMessageW(w!("TaskbarCreated")) => again(),
            _ => return DefWindowProcW(h, m, w, l),
        }
    }
    LRESULT(0)
}

pub fn run() {
    unsafe {
        let Ok(one) = CreateMutexW(None, false, w!("Local\\SwiftExplorerBackdrop")) else { return };
        // The one before may be on its way out.
        if WaitForSingleObject(one, 3000) == WAIT_TIMEOUT || playing().is_empty() {
            return;
        }
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        shell::com_init();
        let inst = GetModuleHandleW(None).unwrap_or_default();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(stage_proc),
            hInstance: inst.into(),
            lpszClassName: w!("SwiftExplorerStage"),
            ..Default::default()
        });
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(main_proc),
            hInstance: inst.into(),
            lpszClassName: CLASS,
            ..Default::default()
        });
        let Ok(h) =
            CreateWindowExW(WS_EX_TOOLWINDOW, CLASS, w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst.into()), None)
        else {
            return;
        };
        let _ = WTSRegisterSessionNotification(h, NOTIFY_FOR_THIS_SESSION);
        // At sign-in the desktop may not be there yet.
        for _ in 0..60 {
            if FindWindowW(w!("Progman"), None).is_ok() && !screens().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        SHOW.with(|s| s.borrow_mut().build());
        SetTimer(Some(h), 1, 700, None);
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            DispatchMessageW(&m);
        }
        SHOW.with(|s| s.borrow_mut().stages.clear());
        let _ = WTSUnRegisterSessionNotification(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn knows_screens_as_windows_does() {
        shell::com_init();
        let Ok(d) = desk() else { return };
        for s in screens() {
            let r = unsafe { d.GetMonitorRECT(PCWSTR(wide(&s.id).as_ptr())) }.expect(&s.id);
            assert!(r.right > r.left);
        }
    }
    #[test]
    fn remembers_what_plays_where() {
        let ids = ["a".to_string(), "b".to_string()];
        let v = changed(vec![], &ids, None, Some("x.mp4"));
        assert_eq!(v, [(ALL.to_string(), "x.mp4".to_string())]);
        // One screen gets another film, the other keeps the first.
        let v = changed(v, &ids, Some("b"), Some("y.gif"));
        assert_eq!(v, [("a".to_string(), "x.mp4".to_string()), ("b".to_string(), "y.gif".to_string())]);
        assert_eq!(changed(v.clone(), &ids, Some("a"), None), [("b".to_string(), "y.gif".to_string())]);
        assert!(changed(v.clone(), &ids, None, None).is_empty());
        assert_eq!(parse(&v.iter().map(|(a, b)| format!("{a}\t{b}\n")).collect::<String>()), v);
        assert!(parse("rubbish\n\tx\ny\t\n").is_empty());
    }
    #[test]
    fn cuts_what_does_not_fit() {
        assert_eq!(cut(2.0, 1.0), (0.25, 0.0));
        assert_eq!(cut(1.0, 2.0), (0.0, 0.25));
        assert_eq!(cut(1.5, 1.5), (0.0, 0.0));
    }
    #[test]
    fn lays_parts_on_top() {
        let mut on = vec![9u8; 4 * 4];
        // Two by two; a part that is half see-through and sticks out.
        lay(&mut on, (2, 2), &[1, 1, 1, 255, 2, 2, 2, 0, 3, 3, 3, 255, 4, 4, 4, 255], (2, 2), (1, 0));
        assert_eq!(on, [9, 9, 9, 9, 1, 1, 1, 255, 9, 9, 9, 9, 3, 3, 3, 255]);
    }
}
