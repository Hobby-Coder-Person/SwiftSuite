//! Direct2D / DirectWrite drawing helpers. All coordinates are DIPs.
use crate::shell::Image;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows_core::{Interface, PCWSTR, Result, w};
use windows_numerics::Vector2;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct R {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}
pub fn r(x: f32, y: f32, w: f32, h: f32) -> R {
    R { x, y, w, h }
}
impl R {
    pub fn has(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    pub fn inset(&self, dx: f32, dy: f32) -> R {
        r(self.x + dx, self.y + dy, (self.w - 2.0 * dx).max(0.0), (self.h - 2.0 * dy).max(0.0))
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn hits(&self, o: &R) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
    fn d(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.right(), bottom: self.bottom() }
    }
}

/// 0xAARRGGBB
pub type Color = u32;
fn col(c: Color) -> D2D1_COLOR_F {
    let f = |s: u32| ((c >> s) & 255) as f32 / 255.0;
    D2D1_COLOR_F { r: f(16), g: f(8), b: f(0), a: f(24) }
}

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub back: Color,
    pub bar: Color,
    pub panel: Color,
    pub field: Color,
    pub text: Color,
    pub sub: Color,
    pub hover: Color,
    pub sel: Color,
    pub line: Color,
    pub accent: Color,
}
impl Theme {
    pub fn new(dark: bool, accent: Color) -> Theme {
        if dark {
            Theme {
                dark,
                back: 0xff202020,
                bar: 0xff2b2b2b,
                panel: 0xff191919,
                field: 0xff333333,
                text: 0xffffffff,
                sub: 0xffa8a8a8,
                hover: 0x14ffffff,
                sel: 0x26ffffff,
                line: 0xff3a3a3a,
                accent,
            }
        } else {
            Theme {
                dark,
                back: 0xfff3f3f3,
                bar: 0xfff9f9f9,
                panel: 0xffffffff,
                field: 0xffffffff,
                text: 0xff1a1a1a,
                sub: 0xff5f5f5f,
                hover: 0x0d000000,
                sel: 0x1f0067c0,
                line: 0xffe5e5e5,
                accent,
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum F {
    Left,
    Right,
    Center,
    /// Two centred lines under an icon.
    Label,
    SmallLeft,
    SmallRight,
    Bold,
    Icon,
    IconSmall,
    Title,
    SmallCenter,
    Mono,
    /// Several small lines from the top left.
    Wrap,
}

pub struct Gfx {
    factory: ID2D1Factory,
    dw: IDWriteFactory,
    fonts: Vec<IDWriteTextFormat>,
    rt: Option<(ID2D1HwndRenderTarget, ID2D1SolidColorBrush)>,
    pub scale: f32,
    /// Bumped when device resources are lost; bitmaps from older epochs are dead.
    pub epoch: u32,
    /// Text drawn this frame, when something is there to read it out.
    pub said: std::cell::RefCell<Vec<(R, String)>>,
}

impl Gfx {
    pub fn new() -> Result<Gfx> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mk = |face: PCWSTR, size: f32, weight, h, v, wrap: bool| -> Result<IDWriteTextFormat> {
                let f = dw.CreateTextFormat(
                    face,
                    None::<&IDWriteFontCollection>,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!(""),
                )?;
                f.SetTextAlignment(h)?;
                f.SetParagraphAlignment(v)?;
                f.SetWordWrapping(if wrap {
                    DWRITE_WORD_WRAPPING_EMERGENCY_BREAK
                } else {
                    DWRITE_WORD_WRAPPING_NO_WRAP
                })?;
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
            let (n, b) = (DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD);
            let (l, rt, c) =
                (DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_ALIGNMENT_CENTER);
            let (m, top) = (DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
            let fonts = vec![
                mk(ui, 12.5, n, l, m, false)?,
                mk(ui, 12.5, n, rt, m, false)?,
                mk(ui, 12.5, n, c, m, false)?,
                mk(ui, 12.5, n, c, top, true)?,
                mk(ui, 11.5, n, l, m, false)?,
                mk(ui, 11.5, n, rt, m, false)?,
                mk(ui, 12.5, b, l, m, false)?,
                mk(ic, 15.0, n, c, m, false)?,
                mk(ic, 10.0, n, c, m, false)?,
                mk(ui, 17.0, b, l, top, true)?,
                mk(ui, 11.0, n, c, m, false)?,
                mk(w!("Cascadia Mono"), 11.5, n, l, m, false)?,
                mk(ui, 12.0, n, l, top, true)?,
            ];
            Ok(Gfx { factory, dw, fonts, rt: None, scale: 1.0, epoch: 0, said: Default::default() })
        }
    }

    /// Another window's drawing surface, sharing fonts.
    pub fn sibling(&self) -> Gfx {
        Gfx {
            factory: self.factory.clone(),
            dw: self.dw.clone(),
            fonts: self.fonts.clone(),
            rt: None,
            scale: self.scale,
            epoch: 0,
            said: Default::default(),
        }
    }

    pub fn begin(&mut self, hwnd: HWND, w: u32, h: u32, back: Color) -> Result<()> {
        unsafe {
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
                        hwnd,
                        pixelSize: D2D_SIZE_U { width: w, height: h },
                        presentOptions: D2D1_PRESENT_OPTIONS_NONE,
                    },
                )?;
                rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
                let b = rt.CreateSolidColorBrush(&col(0), None)?;
                self.rt = Some((rt, b));
            }
            let (rt, _) = self.rt.as_ref().unwrap();
            let s = rt.GetPixelSize();
            if (s.width, s.height) != (w, h) {
                rt.Resize(&D2D_SIZE_U { width: w, height: h })?;
            }
            rt.SetDpi(96.0 * self.scale, 96.0 * self.scale);
            rt.BeginDraw();
            self.said.borrow_mut().clear();
            rt.Clear(Some(&col(back)));
            Ok(())
        }
    }
    pub fn end(&mut self) {
        let lost = self.rt.as_ref().is_some_and(|(rt, _)| unsafe { rt.EndDraw(None, None) }.is_err());
        if lost {
            self.rt = None;
            self.epoch += 1;
        }
    }
    fn on(&self, c: Color) -> Option<(&ID2D1HwndRenderTarget, &ID2D1SolidColorBrush)> {
        let (rt, b) = self.rt.as_ref()?;
        unsafe { b.SetColor(&col(c)) };
        Some((rt, b))
    }
    pub fn fill(&self, q: R, c: Color) {
        if let Some((rt, b)) = self.on(c) {
            unsafe { rt.FillRectangle(&q.d(), b) }
        }
    }
    pub fn round(&self, q: R, rad: f32, c: Color) {
        if let Some((rt, b)) = self.on(c) {
            unsafe { rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: q.d(), radiusX: rad, radiusY: rad }, b) }
        }
    }
    pub fn frame(&self, q: R, rad: f32, c: Color, width: f32) {
        if let Some((rt, b)) = self.on(c) {
            unsafe {
                rt.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: q.inset(0.5, 0.5).d(), radiusX: rad, radiusY: rad },
                    b,
                    width,
                    None::<&ID2D1StrokeStyle>,
                )
            }
        }
    }
    pub fn text(&self, s: &str, q: R, f: F, c: Color) {
        if s.is_empty() || q.w <= 0.0 {
            return;
        }
        if crate::access::on() && !s.chars().all(|c| ('\u{E000}'..='\u{F8FF}').contains(&c)) {
            self.said.borrow_mut().push((q, s.to_string()));
        }
        if let Some((rt, b)) = self.on(c) {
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
    }
    pub fn measure(&self, s: &str, f: F) -> f32 {
        let u: Vec<u16> = s.encode_utf16().collect();
        let mut m = DWRITE_TEXT_METRICS::default();
        unsafe {
            if let Ok(l) = self.dw.CreateTextLayout(&u, &self.fonts[f as usize], 4000.0, 100.0) {
                let _ = l.GetMetrics(&mut m);
            }
        }
        m.widthIncludingTrailingWhitespace.ceil()
    }
    pub fn clip(&self, q: R) {
        if let Some((rt, _)) = &self.rt {
            unsafe { rt.PushAxisAlignedClip(&q.d(), D2D1_ANTIALIAS_MODE_ALIASED) }
        }
    }
    pub fn unclip(&self) {
        if let Some((rt, _)) = &self.rt {
            unsafe { rt.PopAxisAlignedClip() }
        }
    }
    pub fn bitmap(&self, i: &Image) -> Option<ID2D1Bitmap> {
        let (rt, _) = self.rt.as_ref()?;
        if i.w == 0 || i.h == 0 {
            return None;
        }
        unsafe {
            rt.CreateBitmap(
                D2D_SIZE_U { width: i.w, height: i.h },
                Some(i.px.as_ptr() as _),
                i.w * 4,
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
        }
    }
    /// Draw centred in `q`, never enlarged, snapped to device pixels.
    pub fn image(&self, b: &ID2D1Bitmap, q: R, alpha: f32) {
        let Some((rt, _)) = &self.rt else { return };
        unsafe {
            let s = b.GetPixelSize();
            let (w, h) = (s.width as f32 / self.scale, s.height as f32 / self.scale);
            let k = (q.w / w).min(q.h / h).min(1.0);
            let (w, h) = (w * k, h * k);
            let snap = |v: f32| (v * self.scale).round() / self.scale;
            let d = r(snap(q.x + (q.w - w) / 2.0), snap(q.y + (q.h - h) / 2.0), w, h).d();
            rt.DrawBitmap(b, Some(&d), alpha, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
        }
    }
    pub fn line(&self, a: (f32, f32), z: (f32, f32), c: Color) {
        if let Some((rt, b)) = self.on(c) {
            unsafe {
                rt.DrawLine(Vector2 { x: a.0, y: a.1 }, Vector2 { x: z.0, y: z.1 }, b, 1.0, None::<&ID2D1StrokeStyle>)
            }
        }
    }
    pub fn alive(&self) -> bool {
        self.rt.as_ref().is_some_and(|(t, _)| !t.as_raw().is_null())
    }
}

/// Where a Windows text box goes, in pixels, for its letters to stand on the
/// line where [`Gfx::text`] puts those of text in the middle of `q`. Windows
/// draws at the top of the box, so the box is only as high as its font.
pub fn text_box(q: R, scale: f32, font: windows::Win32::Graphics::Gdi::HFONT) -> (i32, i32, i32, i32) {
    use windows::Win32::Graphics::Gdi::*;
    let mut m = TEXTMETRICW::default();
    unsafe {
        let dc = GetDC(None);
        let old = SelectObject(dc, font.into());
        let _ = GetTextMetricsW(dc, &mut m);
        SelectObject(dc, old);
        ReleaseDC(None, dc);
    }
    place(q, scale, m.tmAscent, m.tmHeight)
}
fn place(q: R, scale: f32, ascent: i32, line: i32) -> (i32, i32, i32, i32) {
    /// From the middle of a line down to the letters' feet: half of ascent
    /// less descent, 2210 and 514 in 2048 for Segoe UI and Segoe UI Variable.
    const FEET: f32 = 12.5 * (2210.0 - 514.0) / 2.0 / 2048.0;
    let k = |v: f32| (v * scale).round() as i32;
    (k(q.x), k(q.y + q.h / 2.0 + FEET) - ascent, k(q.w).max(1), line.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_box_stands_on_our_line() {
        // Row at 220 in the list: our letters stand on 240.
        let q = r(319.0, 224.0, 180.0, 22.0);
        assert_eq!(place(q, 1.0, 14, 17), (319, 226, 180, 17));
        for scale in [1.0f32, 1.25, 1.5, 1.75, 2.0, 2.5] {
            let (ascent, line) = ((13.49 * scale).round() as i32, (16.63 * scale).round() as i32);
            let (_, top, _, high) = place(q, scale, ascent, line);
            let (above, below) = (top as f32 - q.y * scale, q.bottom() * scale - (top + high) as f32);
            assert!(above > 0.0 && below > 0.0 && (above - below).abs() <= 2.0, "{scale}: {above} {below}");
        }
    }
}
