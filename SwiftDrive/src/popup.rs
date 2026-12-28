//! The window above the tray icon: status, files on their way, recent files, storage.
use crate::copy::View;
use crate::engine::{Cmd, Shared};
use crate::graph::Move;
use crate::{cf, ipc, shell, time, tray};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{PCWSTR, Result, w};

/// Size in units of 1/96 inch, like everything here.
const W: f32 = 380.0;
const H: f32 = 640.0;
const ROW: f32 = 52.0;
const BIN: &str = "https://onedrive.live.com/?id=root&qt=recyclebin";

type Ask = Box<dyn Fn(Cmd) -> String>;
thread_local!(static POP: RefCell<Option<Pop>> = const { RefCell::new(None) });
/// Asked for when the window opens, at most every five minutes.
static DRIVE: Mutex<Option<Drive>> = Mutex::new(None);

struct Drive {
    at: Instant,
    used: i64,
    total: i64,
    owner: String,
}

#[derive(Clone, PartialEq, Debug)]
enum Act {
    Menu,
    Resume,
    Confirm,
    Restore,
    /// A file, by its path in the synced folder.
    Open(String),
    More(String),
    Folder,
    Web,
    Bin,
}

#[derive(Clone, Copy, PartialEq)]
struct R {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}
fn r(x: f32, y: f32, w: f32, h: f32) -> R {
    R { x, y, w, h }
}
impl R {
    fn has(&self, (x, y): (f32, f32)) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    fn d(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.x + self.w, bottom: self.y + self.h }
    }
}

struct Theme {
    back: u32,
    card: u32,
    text: u32,
    sub: u32,
    hover: u32,
    line: u32,
    accent: u32,
    on_accent: u32,
    good: u32,
    warn: u32,
    bad: u32,
}
fn theme() -> (bool, Theme) {
    let dword = |k: PCWSTR, v: PCWSTR| {
        use windows::Win32::System::Registry::*;
        let (mut d, mut n) = (0u32, 4u32);
        unsafe {
            RegGetValueW(HKEY_CURRENT_USER, k, v, RRF_RT_REG_DWORD, None, Some(&mut d as *mut _ as _), Some(&mut n))
        }
        .is_ok()
        .then_some(d)
    };
    let dark = dword(w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"), w!("AppsUseLightTheme"))
        == Some(0)
        || std::env::var_os("SWIFTDRIVE_DARK").is_some();
    let c = dword(w!(r"Software\Microsoft\Windows\DWM"), w!("AccentColor")).unwrap_or(0xffc06700);
    let mut rgb = [c & 255, c >> 8 & 255, c >> 16 & 255];
    // Bars and buttons must stand out from the background whatever colour is set.
    let light = |c: &[u32; 3]| (c[0] * 299 + c[1] * 587 + c[2] * 114) / 1000;
    if dark {
        while light(&rgb) < 130 {
            for v in &mut rgb {
                *v += (255 - *v) / 6 + 1
            }
        }
    } else {
        while light(&rgb) > 130 {
            for v in &mut rgb {
                *v = *v * 5 / 6
            }
        }
    }
    let accent = 0xff000000 | rgb[0] << 16 | rgb[1] << 8 | rgb[2];
    (
        dark,
        if dark {
            Theme {
                back: 0xff202020,
                card: 0xff2b2b2b,
                text: 0xffffffff,
                sub: 0xffb0b0b0,
                hover: 0x14ffffff,
                line: 0xff3a3a3a,
                accent,
                on_accent: 0xff000000,
                good: 0xff6ccb5f,
                warn: 0xfffce100,
                bad: 0xffff99a4,
            }
        } else {
            Theme {
                back: 0xfff9f9f9,
                card: 0xffffffff,
                text: 0xff1a1a1a,
                sub: 0xff5f5f5f,
                hover: 0x0d000000,
                line: 0xffe0e0e0,
                accent,
                on_accent: 0xffffffff,
                good: 0xff0f7b0f,
                warn: 0xff9d5d00,
                bad: 0xffc42b1c,
            }
        },
    )
}

#[derive(Clone, Copy)]
enum F {
    Text,
    Bold,
    Small,
    SmallRight,
    Center,

    Icon,
    IconBig,
}

fn col(c: u32) -> D2D1_COLOR_F {
    let f = |s: u32| (c >> s & 255) as f32 / 255.0;
    D2D1_COLOR_F { r: f(16), g: f(8), b: f(0), a: f(24) }
}

struct Gfx {
    factory: ID2D1Factory,
    fonts: Vec<IDWriteTextFormat>,
    rt: Option<(ID2D1HwndRenderTarget, ID2D1SolidColorBrush)>,
    /// Pictures by file type; they live as long as the surface.
    icons: HashMap<String, Option<ID2D1Bitmap>>,
}
impl Gfx {
    fn new() -> Result<Gfx> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mk = |face: PCWSTR, size: f32, bold: bool, h, wrap: bool| -> Result<IDWriteTextFormat> {
                let f = dw.CreateTextFormat(
                    face,
                    None::<&IDWriteFontCollection>,
                    if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL },
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!(""),
                )?;
                f.SetTextAlignment(h)?;
                f.SetParagraphAlignment(if wrap {
                    DWRITE_PARAGRAPH_ALIGNMENT_NEAR
                } else {
                    DWRITE_PARAGRAPH_ALIGNMENT_CENTER
                })?;
                f.SetWordWrapping(if wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP })?;
                let sign = dw.CreateEllipsisTrimmingSign(&f)?;
                f.SetTrimming(
                    &DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    },
                    &sign,
                )?;
                Ok(f)
            };
            let (ui, ic) = (w!("Segoe UI Variable Text"), w!("Segoe Fluent Icons"));
            let (l, e, c) =
                (DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_ALIGNMENT_CENTER);
            let fonts = vec![
                mk(ui, 13.0, false, l, false)?,
                mk(ui, 14.0, true, l, false)?,
                mk(ui, 12.0, false, l, false)?,
                mk(ui, 12.0, false, e, false)?,
                mk(ui, 12.5, false, c, false)?,
                mk(ic, 16.0, false, c, false)?,
                mk(ic, 24.0, false, c, false)?,
            ];
            Ok(Gfx { factory, fonts, rt: None, icons: HashMap::new() })
        }
    }
    fn begin(&mut self, win: HWND, scale: f32, back: u32) -> Result<()> {
        unsafe {
            let mut c = RECT::default();
            GetClientRect(win, &mut c)?;
            let size = D2D_SIZE_U { width: c.right as u32, height: c.bottom as u32 };
            if self.rt.is_none() {
                let rt = self.factory.CreateHwndRenderTarget(
                    &D2D1_RENDER_TARGET_PROPERTIES {
                        pixelFormat: D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            alphaMode: D2D1_ALPHA_MODE_IGNORE,
                        },
                        ..Default::default()
                    },
                    &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                        hwnd: win,
                        pixelSize: size,
                        presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
                    },
                )?;
                let b = rt.CreateSolidColorBrush(&col(0), None)?;
                self.icons.clear();
                self.rt = Some((rt, b));
            }
            let rt = &self.rt.as_ref().unwrap().0;
            let s = rt.GetPixelSize();
            if (s.width, s.height) != (size.width, size.height) {
                rt.Resize(&size)?
            }
            rt.SetDpi(96.0 * scale, 96.0 * scale);
            rt.BeginDraw();
            rt.Clear(Some(&col(back)));
            Ok(())
        }
    }
    fn end(&mut self) {
        if self.rt.as_ref().is_some_and(|(rt, _)| unsafe { rt.EndDraw(None, None) }.is_err()) {
            self.rt = None
        }
    }
    fn on(&self, c: u32) -> (&ID2D1HwndRenderTarget, &ID2D1SolidColorBrush) {
        let (rt, b) = self.rt.as_ref().expect("between begin and end");
        unsafe { b.SetColor(&col(c)) };
        (rt, b)
    }
    fn fill(&self, q: R, rad: f32, c: u32) {
        let (rt, b) = self.on(c);
        unsafe { rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: q.d(), radiusX: rad, radiusY: rad }, b) }
    }
    fn frame(&self, q: R, rad: f32, c: u32, width: f32) {
        let (rt, b) = self.on(c);
        let q = r(q.x + 0.5, q.y + 0.5, q.w - 1.0, q.h - 1.0);
        unsafe {
            rt.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: q.d(), radiusX: rad, radiusY: rad },
                b,
                width,
                None::<&ID2D1StrokeStyle>,
            )
        }
    }
    fn text(&self, s: &str, q: R, f: F, c: u32) {
        if s.is_empty() || q.w <= 0.0 {
            return;
        }
        let (rt, b) = self.on(c);
        let u: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            rt.DrawText(
                &u,
                &self.fonts[f as usize],
                &q.d(),
                b,
                D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                DWRITE_MEASURING_MODE_NATURAL,
            )
        }
    }
    fn bar(&self, q: R, part: f32, c: u32, line: u32) {
        self.fill(q, q.h / 2.0, line);
        let w = q.w * part.clamp(0.0, 1.0);
        if w > 0.0 {
            self.fill(r(q.x, q.y, w.max(q.h), q.h), q.h / 2.0, c)
        }
    }
    /// The picture Windows shows for this kind of file. The file itself is not touched.
    fn icon(&mut self, name: &str, dir: bool, q: R) {
        let key = if dir {
            "/".into()
        } else {
            std::path::Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
        };
        if !self.icons.contains_key(&key) {
            let b = self.load(&key, dir);
            self.icons.insert(key.clone(), b);
        }
        if let (Some(Some(b)), Some((rt, _))) = (self.icons.get(&key), &self.rt) {
            unsafe { rt.DrawBitmap(b, Some(&q.d()), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None) }
        }
    }
    fn load(&self, ext: &str, dir: bool) -> Option<ID2D1Bitmap> {
        const N: i32 = 32;
        unsafe {
            let name = cf::wides(&if dir { "folder".into() } else { format!("file.{ext}") });
            let mut i = SHFILEINFOW::default();
            let a = if dir { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
            SHGetFileInfoW(
                PCWSTR(name.as_ptr()),
                a,
                Some(&mut i),
                size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES,
            );
            if i.hIcon.is_invalid() {
                return None;
            }
            let dc = CreateCompatibleDC(None);
            let h = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: N,
                    biHeight: -N,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let made = CreateDIBSection(Some(dc), &h, DIB_RGB_COLORS, &mut bits, None, 0).ok().and_then(|bmp| {
                let old = SelectObject(dc, bmp.into());
                let ok = DrawIconEx(dc, 0, 0, i.hIcon, N, N, 0, None, DI_NORMAL).is_ok();
                let _ = GdiFlush();
                let b = ok
                    .then(|| {
                        self.rt
                            .as_ref()?
                            .0
                            .CreateBitmap(
                                D2D_SIZE_U { width: N as u32, height: N as u32 },
                                Some(bits as _),
                                N as u32 * 4,
                                &D2D1_BITMAP_PROPERTIES {
                                    pixelFormat: D2D1_PIXEL_FORMAT {
                                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                                    },
                                    dpiX: 96.0,
                                    dpiY: 96.0,
                                },
                            )
                            .ok()
                    })
                    .flatten();
                SelectObject(dc, old);
                let _ = DeleteObject(bmp.into());
                b
            });
            let _ = DeleteDC(dc);
            let _ = DestroyIcon(i.hIcon);
            made
        }
    }
}

struct Pop {
    win: HWND,
    g: Gfx,
    t: Theme,
    sh: Arc<Shared>,
    ask: Arc<Ask>,
    open: bool,
    closed: Instant,
    scroll: f32,
    room: f32,
    hits: Vec<(R, Act)>,
    mouse: (f32, f32),
    pressed: Option<Act>,
    /// Chosen with the keyboard.
    focus: Option<Act>,
    /// When last measured, bytes then, bytes per second (up, down).
    rate: (Instant, [i64; 2], [f64; 2]),
}

pub fn size(n: i64) -> String {
    let (mut v, mut u) = (n.max(0) as f64, 0);
    while v >= 1023.5 && u < 4 {
        v /= 1024.0;
        u += 1;
    }
    let p = if u > 1 && v < 99.95 { 1 } else { 0 };
    format!("{v:.p$} {}", ["bytes", "KB", "MB", "GB", "TB"][u])
}
pub fn count(n: i64) -> String {
    let s = n.to_string();
    s.bytes()
        .enumerate()
        .map(
            |(i, b)| {
                if i > 0 && (s.len() - i).is_multiple_of(3) {
                    format!(",{}", b as char)
                } else {
                    (b as char).to_string()
                }
            },
        )
        .collect()
}
pub fn ago(secs: i64) -> String {
    let n = |v: i64, u: &str| format!("{v} {u}{} ago", if v == 1 { "" } else { "s" });
    match secs {
        ..60 => "Just now".into(),
        60..3600 => n(secs / 60, "minute"),
        3600..86400 => n(secs / 3600, "hour"),
        _ => n(secs / 86400, "day"),
    }
}
fn files(n: i64) -> String {
    format!("{} file{}", count(n), if n == 1 { "" } else { "s" })
}
/// A length of time in the two largest units.
fn span(s: i64) -> String {
    match s {
        ..60 => format!("{s} s"),
        60..3600 => format!("{} min {} s", s / 60, s % 60),
        3600..86400 => format!("{} h {} min", s / 3600, s % 3600 / 60),
        _ => format!("{} d {} h", s / 86400, s % 86400 / 3600),
    }
}
fn split(rel: &str) -> (&str, &str) {
    rel.rsplit_once('\\').unwrap_or(("", rel))
}
fn said(what: &str, dir: &str) -> String {
    let d = if dir.is_empty() { "SwiftDrive" } else { split(dir).1 };
    match what {
        "Uploaded" | "Downloaded" => format!("{what} to {d}"),
        "Moved" | "Moved here" => format!("Moved to {d}"),
        "Deleted here" | "Deleted from the cloud" | "Kept both copies" => what.into(),
        "Freed up" => format!("Freed up space in {d}"),
        _ => format!("{what} in {d}"),
    }
}

impl Pop {
    fn scale(&self) -> f32 {
        unsafe { GetDpiForWindow(self.win) as f32 / 96.0 }
    }
    fn hot(&self, q: R, a: &Act) -> bool {
        q.has(self.mouse) || self.focus.as_ref() == Some(a)
    }
    fn button(&mut self, q: R, t: &str, a: Act, main: bool) {
        let (hot, th) = (self.hot(q, &a), &self.t);
        self.g.fill(q, 4.0, if main { th.accent } else { th.line });
        if hot {
            self.g.fill(q, 4.0, th.hover)
        }
        self.g.text(t, q, F::Center, if main { th.on_accent } else { th.text });
        self.hit(q, a);
    }
    fn hit(&mut self, q: R, a: Act) {
        if self.focus.as_ref() == Some(&a) {
            self.g.frame(q, 4.0, self.t.text, 2.0)
        }
        self.hits.push((q, a));
    }

    fn measure(&mut self) {
        let dt = self.rate.0.elapsed().as_secs_f64();
        if dt < 0.9 {
            return;
        }
        let now = [self.sh.graph.sent.load(Relaxed), self.sh.graph.down.load(Relaxed)];
        for (i, n) in now.iter().enumerate() {
            let v = (n - self.rate.1[i]) as f64 / dt;
            self.rate.2[i] = if v == 0.0 { 0.0 } else { (self.rate.2[i] + v) / 2.0 };
        }
        (self.rate.0, self.rate.1) = (Instant::now(), now);
    }

    fn draw(&mut self) {
        self.measure();
        self.hits.clear();
        if self.g.begin(self.win, self.scale(), self.t.back).is_err() {
            return;
        }
        self.head();
        let mut top = self.banner();
        if let Some(v) = self.sh.copy.view(&self.sh.graph).filter(|v| v.active || v.files > 0 && v.ended < 1800) {
            top = self.stats(top + 8.0, &v)
        }
        self.list(r(8.0, top + 8.0, W - 16.0, H - 100.0 - top - 8.0));
        self.foot();
        self.g.end();
    }

    fn head(&mut self) {
        self.g.text("\u{E753}", r(14.0, 8.0, 32.0, 36.0), F::IconBig, self.t.accent);
        let who = DRIVE.lock().unwrap().as_ref().map(|d| d.owner.clone()).filter(|o| !o.is_empty());
        self.g.text(
            &who.map_or("SwiftDrive".into(), |w| format!("SwiftDrive - {w}")),
            r(54.0, 8.0, W - 110.0, 36.0),
            F::Bold,
            self.t.text,
        );
        let q = r(W - 46.0, 10.0, 34.0, 32.0);
        if self.hot(q, &Act::Menu) {
            self.g.fill(q, 4.0, self.t.hover)
        }
        self.g.text("\u{E713}", q, F::Icon, self.t.text);
        self.hit(q, Act::Menu);
    }

    /// Returns where it ends.
    fn banner(&mut self) -> f32 {
        let (kind, text) = ipc::state(&self.sh);
        let (items, left) = {
            let s = self.sh.status.lock().unwrap();
            (s.items, s.queued + s.running)
        };
        let [up, down] = self.rate.2;
        let copying = self.sh.copy.view(&self.sh.graph).is_some_and(|v| v.active);
        let speed = || {
            let mut v = vec![];
            if down > 0.0 {
                v.push(format!("Downloading at {}/s", size(down as i64)))
            }
            // The panel below shows the upload's own speed.
            if up > 0.0 && !copying {
                v.push(format!("Uploading at {}/s", size(up as i64)))
            }
            v.join("  \u{b7}  ")
        };
        let th = &self.t;
        let (glyph, c, headline, sub) = match kind {
            "ok" => (
                "\u{E73E}",
                th.good,
                "Your files are up to date".to_owned(),
                if self.sh.cfg.readonly {
                    "Read-only: changes made here stay on this PC".into()
                } else if let Some(o) = &self.sh.cfg.only {
                    format!("Uploading only from {o}")
                } else {
                    format!("{} items", count(items))
                },
            ),
            "paused" => (
                "\u{E769}",
                th.sub,
                "Syncing is paused".into(),
                tray::resumes().map_or("Until you resume it".into(), |d| {
                    let m = d.as_secs() / 60 + 1;
                    if m >= 60 {
                        format!("Resumes in {} h {} min", m / 60, m % 60)
                    } else {
                        format!("Resumes in {m} min")
                    }
                }),
            ),
            "error" => ("\u{E783}", th.bad, "SwiftDrive can't sync".into(), text),
            "held" => (
                "\u{E7BA}",
                th.warn,
                "Delete these from OneDrive too?".into(),
                "Deleted on this PC, but still in OneDrive".into(),
            ),
            "starting" => (
                "\u{E895}",
                th.accent,
                "Reading your list of files".into(),
                format!("{} items so far. You can already use them.", count(items)),
            ),
            "problems" => ("\u{E7BA}", th.warn, text, "Everything else is up to date".into()),
            _ => (
                "\u{E895}",
                th.accent,
                text,
                match speed() {
                    s if !s.is_empty() => s,
                    _ => format!("{} left", count(left as i64)),
                },
            ),
        };
        let h = if kind == "held" { 108.0 } else { 64.0 };
        let q = r(12.0, 50.0, W - 24.0, h);
        self.g.fill(q, 6.0, th.card);
        self.g.frame(q, 6.0, th.line, 1.0);
        self.g.text(glyph, r(q.x + 6.0, q.y, 44.0, 64.0), F::IconBig, c);
        let room = q.w - 62.0 - if kind == "paused" { 88.0 } else { 0.0 };
        self.g.text(&headline, r(q.x + 54.0, q.y + 11.0, room, 21.0), F::Bold, th.text);
        self.g.text(&sub, r(q.x + 54.0, q.y + 32.0, room, 20.0), F::Small, th.sub);
        if kind == "paused" {
            self.button(r(q.x + q.w - 88.0, q.y + 17.0, 76.0, 30.0), "Resume", Act::Resume, true)
        }
        if kind == "held" {
            self.button(r(q.x + 54.0, q.y + 66.0, 140.0, 30.0), "Bring them back", Act::Restore, true);
            self.button(r(q.x + 202.0, q.y + 66.0, 140.0, 30.0), "Delete them", Act::Confirm, false);
        }
        q.y + h
    }

    /// Everything about the upload in one place. Returns where it ends.
    fn stats(&mut self, y: f32, v: &View) -> f32 {
        let th = &self.t;
        let q = r(12.0, y, W - 24.0, 156.0);
        self.g.fill(q, 6.0, th.card);
        self.g.frame(q, 6.0, th.line, 1.0);
        let (x, w) = (q.x + 14.0, q.w - 28.0);
        let part = v.part();
        let head = if v.active { "Upload" } else { "Upload finished" };
        self.g.text(head, r(x, y + 8.0, w, 20.0), F::Bold, th.text);
        let right = match (v.active, part) {
            (true, Some(p)) => format!("{:.1}%", (p * 100.0).min(99.9)),
            (true, None) => "Counting the files\u{2026}".into(),
            _ => ago(v.ended),
        };
        self.g.text(&right, r(x, y + 8.0, w, 20.0), F::SmallRight, th.sub);
        self.g.bar(r(x, y + 33.0, w, 5.0), part.unwrap_or(0.0), if v.active { th.accent } else { th.good }, th.line);
        let of = |a: String, b: Option<String>| match b {
            Some(b) if v.active => format!("{a} of {b}"),
            _ => a,
        };
        let problems = self.sh.status.lock().unwrap().problems.len() as i64;
        let left = [
            ("Files", of(count(v.files), v.left.map(|l| count(v.files + l.0)))),
            ("Data", of(size(v.bytes), v.left.map(|l| size(v.bytes + l.1)))),
            ("Files left", v.left.map_or("\u{2026}".into(), |l| count(l.0))),
            ("Data left", v.left.map_or("\u{2026}".into(), |l| size(l.1))),
            ("Freed up", files(v.freed)),
        ];
        let mean = |n: i64| n as f64 / v.seconds.max(1) as f64;
        let right = [
            (
                if v.active { "Speed" } else { "Average" },
                format!("{}/s", size(if v.active { v.speed } else { mean(v.bytes) } as i64)),
            ),
            ("Files a second", format!("{:.1}", if v.active { v.rate } else { mean(v.files) })),
            ("Sending now", files(v.now)),
            ("Time so far", span(v.seconds)),
            (
                "Time left",
                if !v.active {
                    "None".into()
                } else if self.sh.paused.load(Relaxed) {
                    "Paused".into()
                } else {
                    v.seconds_left.map_or("\u{2026}".into(), |s| format!("About {}", span(s)))
                },
            ),
        ];
        let half = (w - 20.0) / 2.0;
        for (k, col) in [left, right].iter().enumerate() {
            for (i, (name, val)) in col.iter().enumerate() {
                let c = r(x + k as f32 * (half + 20.0), y + 46.0 + i as f32 * 17.0, half, 17.0);
                self.g.text(name, c, F::Small, th.sub);
                self.g.text(val, r(c.x + 44.0, c.y, c.w - 44.0, c.h), F::SmallRight, th.text);
            }
        }
        let (t, c) = if problems > 0 {
            (format!("{} item{} can't be synced", count(problems), if problems == 1 { "" } else { "s" }), th.bad)
        } else {
            ("No problems".into(), th.good)
        };
        self.g.text(&t, r(x, y + 132.0, w, 18.0), F::Small, c);
        q.y + q.h
    }

    fn list(&mut self, q: R) {
        enum Row {
            Move(Arc<Move>),
            Problem(String, String),
            Done(i64, &'static str, String),
        }
        let mut rows: Vec<Row> = self
            .sh
            .graph
            .moves
            .lock()
            .unwrap()
            .iter()
            .filter(|m| !m.rel.is_empty() && (m.size > 1 << 20 || m.since.elapsed() > Duration::from_secs(2)))
            .take(20)
            .cloned()
            .map(Row::Move)
            .collect();
        {
            let s = self.sh.status.lock().unwrap();
            rows.extend(s.problems.iter().take(50).map(|(a, b)| Row::Problem(a.clone(), b.clone())));
            rows.extend(s.activity.iter().map(|(t, w, p)| Row::Done(*t, w, p.clone())));
        }
        if rows.is_empty() {
            self.g.text("Files you open, add or change show up here", q, F::Center, self.t.sub);
            return;
        }
        self.room = (rows.len() as f32 * ROW - q.h).max(0.0);
        self.scroll = self.scroll.clamp(0.0, self.room);
        unsafe { self.g.on(0).0.PushAxisAlignedClip(&q.d(), D2D1_ANTIALIAS_MODE_ALIASED) };
        let now = time::now();
        for (i, row) in rows.iter().enumerate() {
            let y = q.y + i as f32 * ROW - self.scroll;
            if y + ROW <= q.y || y >= q.y + q.h {
                continue;
            }
            let c = r(q.x, y, q.w, ROW);
            // Only the visible part reacts to the mouse.
            let part = r(c.x, y.max(q.y), c.w, (y + ROW).min(q.y + q.h) - y.max(q.y));
            let (rel, gone, dir) = match row {
                Row::Move(m) => (&m.rel, false, false),
                Row::Problem(p, _) => (p, false, false),
                Row::Done(_, w, p) => (p, w.starts_with("Deleted"), *w == "Created folder"),
            };
            let (parent, name) = split(rel);
            let (open, more) = (Act::Open(rel.clone()), Act::More(rel.clone()));
            let dots = r(c.x + c.w - 44.0, y + 10.0, 36.0, 32.0);
            // One path can be in the list several times, so the mouse decides here and not the name.
            let hot =
                !gone && (part.has(self.mouse) || self.focus == Some(open.clone()) || self.focus == Some(more.clone()));
            if hot {
                self.g.fill(r(c.x, y + 1.0, c.w, ROW - 2.0), 4.0, self.t.hover)
            }
            self.g.icon(name, dir, r(c.x + 10.0, y + 12.0, 28.0, 28.0));
            let th = &self.t;
            let mut w = c.w - 58.0 - 48.0;
            let mut color = th.sub;
            let sub;
            match row {
                Row::Move(m) => {
                    let done = m.done.load(Relaxed).min(m.size);
                    sub = format!(
                        "{} {} of {}",
                        if m.up { "Uploading" } else { "Downloading" },
                        size(done),
                        size(m.size)
                    );
                    self.g.bar(
                        r(c.x + 48.0, y + 45.0, c.w - 106.0, 3.0),
                        done as f32 / m.size.max(1) as f32,
                        th.accent,
                        th.line,
                    );
                }
                Row::Problem(_, why) => {
                    sub = why.clone();
                    color = th.bad;
                }
                Row::Done(t, what, _) => {
                    sub = format!("{}  \u{b7}  {}", said(what, parent), ago((now - t) / 10_000_000));
                    if gone {
                        w += 48.0
                    }
                }
            }
            self.g.text(name, r(c.x + 48.0, y + 6.0, w, 20.0), F::Text, th.text);
            self.g.text(&sub, r(c.x + 48.0, y + 25.0, w, 18.0), F::Small, color);
            if gone {
                continue;
            }
            if hot {
                if dots.has(self.mouse) || self.focus.as_ref() == Some(&more) {
                    self.g.fill(dots, 4.0, self.t.hover)
                }
                self.g.text("\u{E712}", dots, F::Icon, self.t.text);
            }
            let (a, b) = (dots.y.max(q.y), (dots.y + dots.h).min(q.y + q.h));
            if b > a {
                self.hit(r(dots.x, a, dots.w, b - a), more)
            }
            self.hit(part, open);
        }
        if self.room > 0.0 {
            let h = (q.h * q.h / (q.h + self.room)).max(24.0);
            self.g.fill(r(q.x + q.w - 3.0, q.y + (q.h - h) * self.scroll / self.room, 3.0, h), 1.5, self.t.line);
        }
        unsafe { self.g.on(0).0.PopAxisAlignedClip() };
    }

    fn foot(&mut self) {
        let y = H - 92.0;
        self.g.fill(r(0.0, y, W, 1.0), 0.0, self.t.line);
        let d = DRIVE.lock().unwrap().as_ref().map(|d| (d.used, d.total));
        match d {
            Some((used, total)) if total > 0 => {
                let part = used as f32 / total as f32;
                let c = if part >= 0.98 {
                    self.t.bad
                } else if part >= 0.9 {
                    self.t.warn
                } else {
                    self.t.accent
                };
                self.g.text(
                    &format!("{} of {} used", size(used), size(total)),
                    r(16.0, y + 7.0, 240.0, 18.0),
                    F::Small,
                    self.t.text,
                );
                self.g.text(
                    &format!("{:.0}%", part * 100.0),
                    r(W - 76.0, y + 7.0, 60.0, 18.0),
                    F::SmallRight,
                    self.t.sub,
                );
                self.g.bar(r(16.0, y + 29.0, W - 32.0, 4.0), part, c, self.t.line);
            }
            _ => self.g.text("Storage: not known yet", r(16.0, y + 7.0, 240.0, 18.0), F::Small, self.t.sub),
        }
        let w = (W - 24.0) / 3.0;
        for (i, (g, t, a)) in [
            ("\u{E8B7}", "Open folder", Act::Folder),
            ("\u{E774}", "View online", Act::Web),
            ("\u{E74D}", "Recycle bin", Act::Bin),
        ]
        .into_iter()
        .enumerate()
        {
            let q = r(12.0 + w * i as f32, y + 42.0, w, 42.0);
            if self.hot(q, &a) {
                self.g.fill(q, 4.0, self.t.hover)
            }
            self.g.text(g, r(q.x + 6.0, q.y, 24.0, q.h), F::Icon, self.t.text);
            self.g.text(t, r(q.x + 34.0, q.y, q.w - 36.0, q.h), F::Small, self.t.text);
            self.hit(q, a);
        }
    }

    fn at(&self) -> Option<Act> {
        self.hits.iter().find(|(q, _)| q.has(self.mouse)).map(|(_, a)| a.clone())
    }
    /// Tab order: by place, and each thing once.
    fn step(&mut self, back: bool) {
        let mut v: Vec<&(R, Act)> = self.hits.iter().collect();
        v.sort_by_key(|a| (a.0.y as i32, a.0.x as i32));
        let mut v: Vec<Act> = v.into_iter().map(|h| h.1.clone()).collect();
        let mut seen = vec![];
        v.retain(|a| {
            !seen.contains(a) && {
                seen.push(a.clone());
                true
            }
        });
        if v.is_empty() {
            return;
        }
        let i = self.focus.as_ref().and_then(|f| v.iter().position(|a| a == f));
        let n = v.len();
        self.focus = Some(
            v[match (i, back) {
                (None, false) => 0,
                (None, true) => n - 1,
                (Some(i), false) => (i + 1) % n,
                (Some(i), true) => (i + n - 1) % n,
            }]
            .clone(),
        );
    }
}

/// Make the window, hidden.
pub fn create(sh: Arc<Shared>, ask: Ask) -> Result<()> {
    unsafe {
        let m = GetModuleHandleW(None)?;
        let c = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: m.into(),
            lpszClassName: w!("SwiftDrivePopup"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&c);
        let win = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            c.lpszClassName,
            w!("SwiftDrive"),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(m.into()),
            None,
        )?;
        let round = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(win, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as _, 4);
        let bytes = [sh.graph.sent.load(Relaxed), sh.graph.down.load(Relaxed)];
        let p = Pop {
            win,
            g: Gfx::new()?,
            t: theme().1,
            sh,
            ask: Arc::new(ask),
            open: false,
            closed: Instant::now() - Duration::from_secs(9),
            scroll: 0.0,
            room: 0.0,
            hits: vec![],
            mouse: (-1.0, -1.0),
            pressed: None,
            focus: None,
            rate: (Instant::now(), bytes, [0.0; 2]),
        };
        POP.set(Some(p));
    }
    Ok(())
}
pub fn destroy() {
    let p = POP.take();
    if let Some(p) = p {
        unsafe {
            let _ = DestroyWindow(p.win);
        }
    }
}

/// Nothing may stay borrowed while Windows is asked to do something with the window:
/// it calls `proc` in the middle of that.
fn with<T>(f: impl FnOnce(&mut Pop) -> T) -> Option<T> {
    POP.with(|p| p.try_borrow_mut().ok()?.as_mut().map(f))
}

pub fn toggle(tray: HWND) {
    // The click that closed it by taking the focus away is the same one that comes here.
    match with(|p| (p.open, p.closed.elapsed() < Duration::from_millis(400))) {
        Some((true, _)) => hide(),
        Some((false, false)) => show(tray),
        _ => {}
    }
}
fn hide() {
    if let Some(w) = with(|p| {
        p.open = false;
        p.closed = Instant::now();
        p.pressed = None;
        p.win
    }) {
        unsafe {
            let _ = KillTimer(Some(w), 1);
            let _ = ShowWindow(w, SW_HIDE);
        }
    }
}
/// Used and total bytes, and the owner's name, as last heard. Never waits: after
/// five minutes a new answer is asked for in the background.
pub fn storage(g: &Arc<crate::graph::Graph>) -> Option<(i64, i64, String)> {
    static ASKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let known = DRIVE
        .lock()
        .unwrap()
        .as_ref()
        .map(|d| (d.at.elapsed() > Duration::from_secs(300), (d.used, d.total, d.owner.clone())));
    if known.as_ref().is_none_or(|k| k.0) && !ASKING.swap(true, Relaxed) {
        let g = g.clone();
        std::thread::spawn(move || {
            if let Ok(v) = g.drive() {
                let n = |k: &str| v["quota"][k].as_i64().unwrap_or(0);
                *DRIVE.lock().unwrap() = Some(Drive {
                    at: Instant::now(),
                    used: n("used"),
                    total: n("total"),
                    owner: v["owner"]["user"]["displayName"].as_str().unwrap_or("").into(),
                });
            }
            ASKING.store(false, Relaxed);
        });
    }
    known.map(|k| k.1)
}
pub fn show(tray: HWND) {
    let (dark, t) = theme();
    let Some((win, sh)) = with(|p| {
        p.t = t;
        p.open = true;
        p.scroll = 0.0;
        p.focus = None;
        p.mouse = (-1.0, -1.0);
        p.rate = (Instant::now(), [p.sh.graph.sent.load(Relaxed), p.sh.graph.down.load(Relaxed)], [0.0; 2]);
        (p.win, p.sh.clone())
    }) else {
        return;
    };
    storage(&sh.graph);
    unsafe {
        let d = windows_core::BOOL(dark as i32);
        let _ = DwmSetWindowAttribute(win, DWMWA_USE_IMMERSIVE_DARK_MODE, &d as *const _ as _, 4);
        place(win, tray);
        SetTimer(Some(win), 1, 100, None);
        let _ = ShowWindow(win, SW_SHOW);
        let _ = SetForegroundWindow(win);
        let _ = InvalidateRect(Some(win), None, false);
    }
}
/// In the corner of the screen where the icon is.
unsafe fn place(win: HWND, tray: HWND) {
    unsafe {
        let id = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: tray,
            uID: 1,
            ..Default::default()
        };
        let q = Shell_NotifyIconGetRect(&id).unwrap_or_else(|_| {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            RECT { left: p.x, top: p.y, right: p.x + 1, bottom: p.y + 1 }
        });
        let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromRect(&q, MONITOR_DEFAULTTONEAREST), &mut m);
        let a = m.rcWork;
        // On that screen first: only then is its scale known.
        let _ = SetWindowPos(win, None, a.left, a.top, 10, 10, SWP_NOACTIVATE | SWP_NOZORDER);
        let s = GetDpiForWindow(win) as f32 / 96.0;
        let gap = (12.0 * s) as i32;
        let (w, h) = ((W * s).round() as i32, ((H * s).round() as i32).min(a.bottom - a.top - 2 * gap));
        let x = if (q.left + q.right) / 2 < (a.left + a.right) / 2 { a.left + gap } else { a.right - w - gap };
        let y = if (q.top + q.bottom) / 2 < (a.top + a.bottom) / 2 { a.top + gap } else { a.bottom - h - gap };
        let _ = SetWindowPos(win, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
    }
}

unsafe extern "system" fn proc(win: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let point = || ((lp.0 & 0xffff) as i16 as f32, (lp.0 >> 16 & 0xffff) as i16 as f32);
        let redraw = || drop(InvalidateRect(Some(win), None, false).ok());
        let mouse = || {
            with(|p| {
                let (s, (x, y)) = (p.scale(), point());
                p.mouse = (x / s, y / s);
            })
        };
        match m {
            WM_PAINT => {
                with(|p| p.draw());
                let _ = ValidateRect(Some(win), None);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_TIMER => redraw(),
            WM_ACTIVATE if wp.0 & 0xffff == WA_INACTIVE as usize => {
                if with(|p| p.open) == Some(true) {
                    hide()
                }
            }
            WM_MOUSEMOVE => {
                mouse();
                with(|p| p.focus = None);
                let mut t = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: win,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut t);
                redraw();
            }
            WM_MOUSELEAVE => {
                with(|p| p.mouse = (-1.0, -1.0));
                redraw();
            }
            WM_LBUTTONDOWN => {
                mouse();
                with(|p| p.pressed = p.at());
            }
            WM_LBUTTONUP => {
                mouse();
                if let Some(a) = with(|p| p.at().filter(|a| p.pressed.take().as_ref() == Some(a))).flatten() {
                    act(win, a, None)
                }
            }
            WM_RBUTTONUP => {
                mouse();
                if let Some(Act::Open(p) | Act::More(p)) = with(|p| p.at()).flatten() {
                    act(win, Act::More(p), None)
                }
            }
            WM_MOUSEWHEEL => {
                let d = (wp.0 >> 16) as i16 as f32 / 120.0;
                with(|p| p.scroll = (p.scroll - d * ROW * 1.5).clamp(0.0, p.room));
                redraw();
            }
            WM_KEYDOWN => {
                let by = |d: f32| {
                    with(|p| p.scroll = (p.scroll + d).clamp(0.0, p.room));
                };
                match VIRTUAL_KEY(wp.0 as u16) {
                    VK_ESCAPE => hide(),
                    VK_TAB => drop(with(|p| p.step(GetKeyState(VK_SHIFT.0 as i32) < 0))),
                    VK_DOWN => by(ROW),
                    VK_UP => by(-ROW),
                    VK_NEXT => by(ROW * 5.0),
                    VK_PRIOR => by(-ROW * 5.0),
                    VK_HOME => by(-1e6),
                    VK_END => by(1e6),
                    VK_RETURN | VK_SPACE => {
                        let f = with(|p| {
                            let a = p.focus.clone()?;
                            let q = p.hits.iter().find(|h| h.1 == a)?.0;
                            Some((a, q))
                        })
                        .flatten();
                        if let Some((a, q)) = f {
                            act(win, a, Some(q))
                        }
                    }
                    _ => {}
                }
                redraw();
            }
            WM_CLOSE => hide(),
            _ => return DefWindowProcW(win, m, wp, lp),
        }
        LRESULT(0)
    }
}

/// `q`: where the thing is, when it was chosen with the keyboard.
fn act(win: HWND, a: Act, q: Option<R>) {
    let Some((sh, ask, s)) = with(|p| (p.sh.clone(), p.ask.clone(), p.scale())) else { return };
    let full = |rel: &str| sh.cfg.root.join(rel).to_string_lossy().into_owned();
    let place = || {
        let mut p = POINT::default();
        unsafe {
            match q {
                Some(q) => {
                    p = POINT { x: ((q.x + q.w) * s) as i32, y: ((q.y + q.h) * s) as i32 };
                    let _ = ClientToScreen(win, &mut p);
                }
                None => drop(GetCursorPos(&mut p)),
            }
        }
        p
    };
    match a {
        Act::Menu => tray::menu(win, place(), true),
        Act::Resume => sh.pause(false),
        Act::Confirm => drop(ask(Cmd::ConfirmDeletes)),
        Act::Restore => drop(ask(Cmd::RestoreDeletes)),
        Act::Folder => {
            hide();
            shell::open(&sh.cfg.root.to_string_lossy());
        }
        Act::Web => {
            hide();
            shell::open(crate::graph::HOME);
        }
        Act::Bin => {
            hide();
            shell::open(BIN);
        }
        Act::Open(rel) => {
            hide();
            let p = full(&rel);
            // Opening an online-only file can wait for its download.
            std::thread::spawn(move || shell::open(&p));
        }
        Act::More(rel) => {
            let p = full(&rel);
            match pick(
                win,
                place(),
                &[
                    "Open",
                    "Show in folder",
                    "",
                    "Copy link",
                    "View online",
                    "",
                    "Always keep on this device",
                    "Free up space",
                ],
            ) {
                1 => act(win, Act::Open(rel), None),
                2 => {
                    hide();
                    use std::os::windows::process::CommandExt;
                    let _ = std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{p}\"")).spawn();
                }
                4 => drop(std::thread::spawn(move || ipc::verb(&["link".into(), p]))),
                5 => {
                    hide();
                    std::thread::spawn(move || ipc::verb(&["web".into(), p]));
                }
                n @ (7 | 8) => drop(std::thread::spawn(move || {
                    if let Err(e) = cf::set_pin(p.as_ref(), n == 7, true) {
                        tray::message(&e.to_string())
                    }
                })),
                _ => {}
            }
        }
    }
    unsafe {
        let _ = InvalidateRect(Some(win), None, false);
    }
}

/// A small menu; answers with the number of the line, from 1.
fn pick(win: HWND, at: POINT, lines: &[&str]) -> i32 {
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return 0 };
        for (i, t) in lines.iter().enumerate() {
            let w = cf::wides(t);
            let _ = if t.is_empty() {
                AppendMenuW(m, MF_SEPARATOR, 0, None)
            } else {
                AppendMenuW(m, MF_STRING, i + 1, PCWSTR(w.as_ptr()))
            };
        }
        let n = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, at.x, at.y, None, win, None).0;
        let _ = DestroyMenu(m);
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn words() {
        assert_eq!(
            (size(0), size(1536), size(902553), size(5 << 30)),
            ("0 bytes".into(), "2 KB".into(), "881 KB".into(), "5.0 GB".into())
        );
        assert_eq!(
            (size(1023), size((1 << 20) - 1), size(1 << 40)),
            ("1023 bytes".into(), "1.0 MB".into(), "1.0 TB".into())
        );
        assert_eq!((count(7), count(151996), count(1234567)), ("7".into(), "151,996".into(), "1,234,567".into()));
        assert_eq!(
            (ago(-5), ago(60), ago(7300), ago(90000)),
            ("Just now".into(), "1 minute ago".into(), "2 hours ago".into(), "1 day ago".into())
        );
        assert_eq!(
            (span(59), span(61), span(7300), span(190000)),
            ("59 s".into(), "1 min 1 s".into(), "2 h 1 min".into(), "2 d 4 h".into())
        );
        assert_eq!(
            (said("Uploaded", ""), said("Downloaded", r"a\b"), said("Deleted here", "a")),
            ("Uploaded to SwiftDrive".into(), "Downloaded to b".into(), "Deleted here".into())
        );
    }
}
