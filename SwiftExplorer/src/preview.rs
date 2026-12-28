//! What the preview pane shows: pictures decoded here, text, and the contents
//! of folders. Anything else goes to the preview handler its program installed.
use crate::engine::{self, SortBy, wide};
use crate::shell::{self, Image};
use std::sync::atomic::AtomicBool;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::*;
use windows_core::{Interface, PCWSTR, Result, w};

pub enum Preview {
    None,
    Note(String),
    Picture {
        image: Image,
        w: u32,
        h: u32,
    },
    Text {
        lines: Vec<String>,
        cut: bool,
    },
    Folder {
        items: Vec<Child>,
        folders: usize,
        files: usize,
        bytes: u64,
    },
    Pages(crate::pdf::Pages),
    /// Let the installed preview handler draw it.
    Handler,
}
#[derive(Clone)]
pub struct Child {
    pub name: String,
    pub dir: bool,
    pub size: u64,
}

const PICTURES: &[&str] = &[
    ".png", ".jpg", ".jpeg", ".jpe", ".jfif", ".bmp", ".dib", ".gif", ".tif", ".tiff", ".ico", ".webp", ".heic",
    ".heif", ".avif", ".jxl", ".dds", ".wdp", ".jxr", ".hdp", ".cr2", ".cr3", ".nef", ".arw", ".dng", ".orf", ".rw2",
    ".raf", ".pef",
];
const TEXT_LIMIT: usize = 256 * 1024;

pub fn make(path: &str, dir: bool, hidden: bool, px: (u32, u32)) -> Preview {
    if dir {
        return folder(path, hidden);
    }
    let name = path.rsplit('\\').next().unwrap_or(path);
    let ext = name.rfind('.').map(|p| name[p..].to_lowercase()).unwrap_or_default();
    if PICTURES.contains(&ext.as_str())
        && let Ok((image, w, h)) = picture(path, px)
    {
        return Preview::Picture { image, w, h };
    }
    // Rich formats look better in their own handler than as raw text.
    let own = shell::preview_clsid(&ext).is_some();
    if !matches!(ext.as_str(), ".rtf" | ".svg" | ".html" | ".htm" | ".mht" | ".eml" | ".pdf")
        && let Some((lines, cut)) = text(path)
    {
        return Preview::Text { lines, cut };
    }
    if own {
        return Preview::Handler;
    }
    // A video frame, a font sample, an album cover, ...
    let s = px.0.min(px.1).clamp(256, 1024) as i32;
    match shell::item_from_path(path).ok().and_then(|i| shell::image(&i, s, true, false)) {
        Some(image) => Preview::Picture { image, w: 0, h: 0 },
        None => text(path)
            .map_or(Preview::Note("No preview available.".into()), |(lines, cut)| Preview::Text { lines, cut }),
    }
}

fn folder(path: &str, hidden: bool) -> Preview {
    let l = match engine::list_dir(path, &AtomicBool::new(false), |_| true) {
        Ok(l) => l,
        Err(e) => return Preview::Note(e.message().trim().to_string()),
    };
    listed(l, hidden)
}
pub fn listed(l: engine::Listing, hidden: bool) -> Preview {
    let mut idx: Vec<u32> =
        (0..l.len() as u32).filter(|&i| hidden || l.entries[i as usize].attrs & engine::ATTR_HIDDEN == 0).collect();
    engine::sort(&l, &mut idx, SortBy::Name, false, &|_| 0, false);
    let items: Vec<Child> = idx
        .iter()
        .map(|&i| Child {
            name: l.name(i as usize),
            dir: l.entries[i as usize].is_dir(),
            size: l.entries[i as usize].size,
        })
        .collect();
    let folders = items.iter().filter(|c| c.dir).count();
    let bytes = items.iter().filter(|c| !c.dir).map(|c| c.size).sum();
    Preview::Folder { folders, files: items.len() - folders, bytes, items }
}

/// Decode a picture no larger than `px`, upright. Returns its full size too.
pub fn picture(path: &str, px: (u32, u32)) -> Result<(Image, u32, u32)> {
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let d = f.CreateDecoderFromFilename(
            PCWSTR(wide(path).as_ptr()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )?;
        decoded(&f, &d, px)
    }
}
pub fn decoded(f: &IWICImagingFactory, d: &IWICBitmapDecoder, px: (u32, u32)) -> Result<(Image, u32, u32)> {
    unsafe {
        // Icons hold several sizes; show the largest.
        let mut best = (d.GetFrame(0)?, 0u32, 0u32);
        best.0.GetSize(&mut best.1, &mut best.2)?;
        if d.GetContainerFormat()? == GUID_ContainerFormatIco {
            for i in 1..d.GetFrameCount()? {
                let (g, mut w, mut h) = (d.GetFrame(i)?, 0, 0);
                g.GetSize(&mut w, &mut h)?;
                if w > best.1 {
                    best = (g, w, h);
                }
            }
        }
        let (frame, w, h) = best;
        let turn = turn_of(&frame);
        let side = turn >= 5;
        let (fw, fh) = if side { (h, w) } else { (w, h) };
        let k = (px.0 as f64 / fw as f64).min(px.1 as f64 / fh as f64).min(1.0);
        let size = |v: u32| ((v as f64 * k).round() as u32).max(1);
        let s = f.CreateBitmapScaler()?;
        s.Initialize(&frame, size(w), size(h), WICBitmapInterpolationModeFant)?;
        let c = f.CreateFormatConverter()?;
        c.Initialize(
            &s,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None::<&IWICPalette>,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let mut src: IWICBitmapSource = c.cast()?;
        if turn > 1 {
            // Turning reads pixels out of order, so decode once first.
            let whole = f.CreateBitmapFromSource(&src, WICBitmapCacheOnLoad)?;
            let r = f.CreateBitmapFlipRotator()?;
            let how = match turn {
                2 => WICBitmapTransformFlipHorizontal,
                3 => WICBitmapTransformRotate180,
                4 => WICBitmapTransformFlipVertical,
                5 => WICBitmapTransformOptions(WICBitmapTransformRotate90.0 | WICBitmapTransformFlipHorizontal.0),
                6 => WICBitmapTransformRotate90,
                7 => WICBitmapTransformOptions(WICBitmapTransformRotate270.0 | WICBitmapTransformFlipHorizontal.0),
                _ => WICBitmapTransformRotate270,
            };
            r.Initialize(&whole, how)?;
            src = r.cast()?;
        }
        let (mut ow, mut oh) = (0, 0);
        src.GetSize(&mut ow, &mut oh)?;
        let mut out = vec![0u8; ow as usize * oh as usize * 4];
        src.CopyPixels(std::ptr::null(), ow * 4, &mut out)?;
        Ok((Image { w: ow, h: oh, px: out }, fw, fh))
    }
}

/// Camera orientation, 1 (upright) to 8.
fn turn_of(f: &IWICBitmapFrameDecode) -> u16 {
    unsafe {
        let Ok(m) = f.GetMetadataQueryReader() else { return 1 };
        [w!("/app1/ifd/{ushort=274}"), w!("/ifd/{ushort=274}")]
            .into_iter()
            .find_map(|q| {
                let mut v = PROPVARIANT::default();
                m.GetMetadataByName(q, &mut v).ok()?;
                u16::try_from(&v).ok()
            })
            .filter(|v| (1..=8).contains(v))
            .unwrap_or(1)
    }
}

/// The start of a text file, or None when it is not text.
fn text(path: &str) -> Option<(Vec<String>, bool)> {
    use std::io::Read;
    let mut b = Vec::new();
    std::fs::File::open(path).ok()?.take(TEXT_LIMIT as u64 + 1).read_to_end(&mut b).ok()?;
    let cut = b.len() > TEXT_LIMIT;
    b.truncate(TEXT_LIMIT);
    let s = decode(&b)?;
    Some((s.lines().map(|l| l.replace('\t', "    ").chars().take(1000).collect()).collect(), cut))
}

fn decode(b: &[u8]) -> Option<String> {
    let u16s = |f: fn([u8; 2]) -> u16| {
        String::from_utf16_lossy(&b[2..].chunks_exact(2).map(|c| f([c[0], c[1]])).collect::<Vec<_>>())
    };
    if b.starts_with(&[0xff, 0xfe]) {
        return Some(u16s(u16::from_le_bytes));
    }
    if b.starts_with(&[0xfe, 0xff]) {
        return Some(u16s(u16::from_be_bytes));
    }
    // Control characters do not occur in text.
    if b.iter().any(|&c| c < 9 || (14..27).contains(&c)) {
        return None;
    }
    let b = b.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(b);
    match std::str::from_utf8(b) {
        Ok(s) => Some(s.into()),
        // Cut in the middle of a character by the size limit.
        Err(e) if e.error_len().is_none() => Some(String::from_utf8_lossy(&b[..e.valid_up_to()]).into()),
        Err(_) => {
            use windows::Win32::Globalization::*;
            let mut w = vec![0u16; b.len()];
            let n = unsafe { MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), b, Some(&mut w)) };
            Some(String::from_utf16_lossy(&w[..n.max(0) as usize]))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn text_is_recognised() {
        assert_eq!(decode("h\u{e9}llo".as_bytes()).unwrap(), "h\u{e9}llo");
        assert_eq!(decode(&[0xff, 0xfe, b'h', 0, b'i', 0]).unwrap(), "hi");
        assert_eq!(decode(b"MZ\x90\0\x03"), None);
        assert_eq!(decode(&"ab\u{20ac}".as_bytes()[..4]).unwrap(), "ab");
        assert_eq!(decode(b"").unwrap(), "");
    }
    #[test]
    fn bitmap_decodes_and_scales() {
        shell::com_init();
        // 4 x 2, 24-bit, blue.
        let mut b =
            vec![b'B', b'M', 78, 0, 0, 0, 0, 0, 0, 0, 54, 0, 0, 0, 40, 0, 0, 0, 4, 0, 0, 0, 2, 0, 0, 0, 1, 0, 24, 0];
        b.resize(54, 0);
        (0..8).for_each(|_| b.extend([255, 0, 0]));
        let p = std::env::temp_dir().join(format!("swx_{}.bmp", std::process::id()));
        std::fs::write(&p, &b).unwrap();
        let (i, w, h) = picture(p.to_str().unwrap(), (100, 100)).unwrap();
        assert_eq!((i.w, i.h, w, h), (4, 2, 4, 2)); // never enlarged
        assert_eq!(i.px[..4], [255, 0, 0, 255]);
        let (i, ..) = picture(p.to_str().unwrap(), (2, 2)).unwrap();
        assert_eq!((i.w, i.h), (2, 1));
        std::fs::remove_file(p).unwrap();
    }
}
