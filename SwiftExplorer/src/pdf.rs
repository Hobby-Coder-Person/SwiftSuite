//! Pages of a PDF, drawn by the engine that is part of Windows. A thread keeps
//! the document and draws the pages it is asked for.
use crate::preview::decoded;
use crate::shell::Image;
use std::sync::mpsc::{Receiver, Sender, channel};
use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
use windows::Storage::Streams::IRandomAccessStream;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::WinRT::{BSOS_DEFAULT, CreateRandomAccessStreamOverStream};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows_core::{Error, Interface, Result};

/// Read whole, so that the file can still be renamed or deleted meanwhile.
const LIMIT: u64 = 256 << 20;
const PROTECTED: u32 = 0x8007052B;

pub struct Pages {
    /// Width and height of every page, in points.
    pub sizes: Vec<(f32, f32)>,
    /// Which page, and how wide in pixels.
    pub ask: Sender<(usize, u32)>,
}
pub struct Book {
    doc: PdfDocument,
    asked: Receiver<(usize, u32)>,
}

pub fn open(path: &str) -> std::result::Result<(Pages, Book), Option<String>> {
    let len = std::fs::metadata(path).map_err(|_| None)?.len();
    if len == 0 || len > LIMIT {
        return Err(None);
    }
    let b = std::fs::read(path).map_err(|e| Some(Error::from(e).message().trim().to_string()))?;
    let run = || -> Result<(PdfDocument, Vec<(f32, f32)>)> {
        let s = unsafe { SHCreateMemStream(Some(&b)) }.ok_or_else(Error::from_thread)?;
        let s: IRandomAccessStream = unsafe { CreateRandomAccessStreamOverStream(&s, BSOS_DEFAULT) }?;
        let doc = PdfDocument::LoadFromStreamAsync(&s)?.join()?;
        let sizes = (0..doc.PageCount()?)
            .map(|i| {
                let z = doc.GetPage(i)?.Size()?;
                Ok((z.Width.max(1.0), z.Height.max(1.0)))
            })
            .collect::<Result<_>>()?;
        Ok((doc, sizes))
    };
    match run() {
        Ok((doc, sizes)) if !sizes.is_empty() => {
            let (ask, asked) = channel();
            Ok((Pages { sizes, ask }, Book { doc, asked }))
        }
        Err(e) if e.code().0 as u32 == PROTECTED => Err(Some("This PDF needs a password. Open it to view it.".into())),
        _ => Err(None),
    }
}

impl Book {
    /// Draw pages until nobody can ask for more.
    pub fn serve(self, done: impl Fn(usize, Option<Image>)) {
        while let Ok(first) = self.asked.recv() {
            let mut want = vec![first];
            loop {
                want.extend(self.asked.try_iter());
                // The latest wish first; older ones may have scrolled away.
                let Some((i, w)) = want.pop() else { break };
                want.retain(|x| x.0 != i);
                done(i, self.page(i as u32, w).ok());
            }
        }
    }
    fn page(&self, i: u32, w: u32) -> Result<Image> {
        let p = self.doc.GetPage(i)?;
        let z = p.Size()?;
        // Very long pages would take more memory than they are worth.
        let w = w.clamp(16, 4096).min((40e6 / (z.Height / z.Width.max(1.0)).max(0.01)).sqrt() as u32);
        let o = PdfPageRenderOptions::new()?;
        o.SetDestinationWidth(w)?;
        o.SetBitmapEncoderId(CLSID_WICBmpEncoder)?;
        unsafe {
            let s = SHCreateMemStream(None).ok_or_else(Error::from_thread)?;
            let r: IRandomAccessStream = CreateRandomAccessStreamOverStream(&s, BSOS_DEFAULT)?;
            p.RenderWithOptionsToStreamAsync(&r, &o)?.join()?;
            s.Seek(0, STREAM_SEEK_SET, None)?;
            let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let d =
                f.CreateDecoderFromStream(&s.cast::<IStream>()?, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
            Ok(decoded(&f, &d, (u32::MAX, u32::MAX))?.0)
        }
    }
}

#[cfg(test)]
pub fn sample(pages: usize) -> Vec<u8> {
    let mut b = b"%PDF-1.4\n".to_vec();
    let mut at = vec![];
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 3 + i * 2)).collect();
    let mut objs = vec![
        "<</Type/Catalog/Pages 2 0 R>>".to_string(),
        format!("<</Type/Pages/Count {pages}/Kids[{}]>>", kids.join(" ")),
    ];
    for i in 0..pages {
        objs.push(format!(
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 {}]/Contents {} 0 R>>",
            100 + i * 100,
            4 + i * 2
        ));
        let c = "1 0 0 rg 0 0 100 50 re f";
        objs.push(format!("<</Length {}>>stream\n{c}\nendstream", c.len()));
    }
    for (i, o) in objs.iter().enumerate() {
        at.push(b.len());
        b.extend(format!("{} 0 obj{o}endobj\n", i + 1).bytes());
    }
    let x = b.len();
    b.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).bytes());
    at.iter().for_each(|a| b.extend(format!("{a:010} 00000 n \n").bytes()));
    b.extend(format!("trailer<</Size {}/Root 1 0 R>>\nstartxref\n{x}\n%%EOF", objs.len() + 1).bytes());
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pages_are_drawn() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let f = std::env::temp_dir().join(format!("swx_pdf_{}.pdf", std::process::id()));
        std::fs::write(&f, sample(2)).unwrap();
        let (p, b) = open(f.to_str().unwrap()).ok().unwrap();
        // The file is free again at once.
        std::fs::remove_file(&f).unwrap();
        assert_eq!(p.sizes.len(), 2);
        assert!((p.sizes[1].1 / p.sizes[1].0 - 1.0).abs() < 0.01);
        p.ask.send((0, 400)).unwrap();
        p.ask.send((1, 400)).unwrap();
        drop(p);
        let got = std::cell::RefCell::new(vec![]);
        b.serve(|i, im| got.borrow_mut().push((i, im.unwrap())));
        let g = got.into_inner();
        assert_eq!(g.iter().map(|x| x.0).collect::<Vec<_>>(), [1, 0]);
        let im = &g[1].1;
        assert_eq!((im.w, im.h), (400, 200));
        let at = |x: u32, y: u32| im.px[((y * im.w + x) * 4) as usize..][..4].to_vec();
        assert_eq!(at(50, 150), [0, 0, 255, 255]); // red, at the bottom left
        assert_eq!(at(300, 50), [255, 255, 255, 255]);
        std::fs::write(&f, "not a pdf").unwrap();
        assert!(matches!(open(f.to_str().unwrap()), Err(None)));
        std::fs::remove_file(&f).unwrap();
    }
}
