//! The extra columns a list can show: any property Windows knows about a file.
//! They are read in the background, and only for the columns in use.
use crate::shell::{self, take};
use std::sync::OnceLock;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::StructuredStorage::*;
use windows::Win32::UI::Shell::PropertiesSystem::*;
use windows::Win32::UI::Shell::*;
use windows_core::{Interface, PCWSTR};

pub struct Prop {
    /// Windows' own name for it, also used in the settings file.
    pub key: &'static str,
    pub title: &'static str,
    pub width: f32,
    /// Numbers line up on the right and start with the largest.
    pub number: bool,
}
const fn p(key: &'static str, title: &'static str, width: f32, number: bool) -> Prop {
    Prop { key, title, width, number }
}
/// Widths are saved by position: only ever add at the end.
pub const PROPS: &[Prop] = &[
    p("System.Category", "Category", 170.0, false),
    p("System.Computer.Workgroup", "Workgroup", 130.0, false),
    p("System.NetworkLocation", "Network location", 150.0, false),
    p("System.Devices.IpAddress", "IP address", 130.0, false),
    p("System.Recycle.DeletedFrom", "Original location", 260.0, false),
    p("System.Recycle.DateDeleted", "Date deleted", 150.0, false),
    p("System.Capacity", "Total size", 100.0, true),
    p("System.FreeSpace", "Free space", 100.0, true),
    p("System.Volume.FileSystem", "File system", 90.0, false),
    p("System.DateAccessed", "Date accessed", 150.0, false),
    p("System.FileAttributes", "Attributes", 80.0, false),
    p("System.FileOwner", "Owner", 170.0, false),
    p("System.Title", "Title", 200.0, false),
    p("System.Subject", "Subject", 170.0, false),
    p("System.Author", "Authors", 150.0, false),
    p("System.Keywords", "Tags", 150.0, false),
    p("System.Comment", "Comments", 200.0, false),
    p("System.Rating", "Rating", 90.0, false),
    p("System.Copyright", "Copyright", 170.0, false),
    p("System.Company", "Company", 150.0, false),
    p("System.FileDescription", "File description", 200.0, false),
    p("System.FileVersion", "File version", 110.0, false),
    p("System.Software.ProductVersion", "Product version", 110.0, false),
    p("System.Software.ProductName", "Product name", 170.0, false),
    p("System.Image.Dimensions", "Dimensions", 110.0, false),
    p("System.Photo.DateTaken", "Date taken", 150.0, false),
    p("System.Photo.CameraModel", "Camera model", 140.0, false),
    p("System.Photo.CameraManufacturer", "Camera maker", 140.0, false),
    p("System.Media.Duration", "Length", 80.0, true),
    p("System.Video.FrameWidth", "Frame width", 90.0, true),
    p("System.Video.FrameHeight", "Frame height", 90.0, true),
    p("System.Video.FrameRate", "Frame rate", 130.0, true),
    p("System.Audio.EncodingBitrate", "Bit rate", 90.0, true),
    p("System.Music.Artist", "Contributing artists", 170.0, false),
    p("System.Music.AlbumTitle", "Album", 170.0, false),
    p("System.Music.AlbumArtist", "Album artist", 150.0, false),
    p("System.Music.Genre", "Genre", 110.0, false),
    p("System.Music.TrackNumber", "#", 48.0, true),
    p("System.Media.Year", "Year", 60.0, true),
    p("System.Document.PageCount", "Pages", 70.0, true),
    p("System.Document.LastAuthor", "Last saved by", 150.0, false),
    p("System.Document.WordCount", "Word count", 90.0, true),
    p("System.Link.TargetParsingPath", "Link target", 260.0, false),
    p("System.FileExtension", "File extension", 100.0, false),
    p("System.Devices.Manufacturer", "Manufacturer", 150.0, false),
    p("System.Devices.ModelName", "Model", 150.0, false),
];

pub fn index(key: &str) -> Option<u8> {
    PROPS.iter().position(|p| p.key == key).map(|i| i as u8)
}
/// For the names written in this program.
pub fn at(key: &str) -> u8 {
    index(key).expect("a known column")
}

/// A value to read and one to sort by; numbers and dates sort by `num`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Val {
    pub text: String,
    pub num: u64,
}

pub fn key_of(name: &str) -> Option<PROPERTYKEY> {
    let mut k = PROPERTYKEY::default();
    unsafe { PSGetPropertyKeyFromName(PCWSTR(crate::engine::wide(name).as_ptr()), &mut k) }.ok()?;
    Some(k)
}
fn key(i: u8) -> Option<PROPERTYKEY> {
    static KEYS: OnceLock<Vec<Option<PROPERTYKEY>>> = OnceLock::new();
    KEYS.get_or_init(|| PROPS.iter().map(|p| key_of(p.key)).collect()).get(i as usize).copied().flatten()
}

pub fn show(k: &PROPERTYKEY, v: &PROPVARIANT) -> String {
    let s = unsafe { PSFormatForDisplayAlloc(k, v, PDFF_DEFAULT) }.map(take).unwrap_or_default();
    // Invisible direction marks surround dates.
    s.chars().filter(|c| !matches!(c, '\u{200e}' | '\u{200f}')).collect()
}

fn value(s: &IPropertyStore, i: u8) -> Val {
    let Some(k) = key(i) else { return Val::default() };
    let Ok(v) = (unsafe { s.GetValue(&k) }) else { return Val::default() };
    unsafe {
        if let Ok(t) = PropVariantToFileTime(&v, windows::Win32::System::Variant::PSTF_UTC)
            && PROPS[i as usize].key.contains("Date")
        {
            let t = (t.dwHighDateTime as i64) << 32 | t.dwLowDateTime as i64;
            return Val { text: crate::engine::format_time(t), num: t.max(0) as u64 };
        }
        let text = show(&k, &v);
        let num = if PROPS[i as usize].number || PROPS[i as usize].key == "System.Rating" {
            PropVariantToUInt64(&v).unwrap_or(0)
        } else {
            0
        };
        Val { text, num }
    }
}

pub fn of_item(i: &IShellItem2, cols: &[u8], fast: bool) -> Vec<(u8, Val)> {
    if cols.is_empty() {
        return vec![];
    }
    // Devices and drives have no store of their own, but do answer one by one.
    let s: Option<IPropertyStore> =
        unsafe { i.GetPropertyStore(if fast { GPS_FASTPROPERTIESONLY } else { GPS_BESTEFFORT }) }.ok();
    cols.iter()
        .map(|&c| {
            let v = s.as_ref().map(|s| value(s, c)).unwrap_or_default();
            if !v.text.is_empty() {
                return (c, v);
            }
            let v = key(c).and_then(|k| {
                unsafe { i.GetProperty(&k) }
                    .ok()
                    .map(|v| Val { text: show(&k, &v), num: unsafe { PropVariantToUInt64(&v) }.unwrap_or(0) })
            });
            (c, v.unwrap_or_default())
        })
        .collect()
}

/// `fast` never opens the file, for online-only ones.
pub fn of_file(path: &str, cols: &[u8], fast: bool) -> Vec<(u8, Val)> {
    match shell::item_from_path(path).and_then(|i| i.cast::<IShellItem2>()) {
        Ok(i) => of_item(&i, cols, fast),
        Err(_) => cols.iter().map(|&c| (c, Val::default())).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_knows_every_column() {
        shell::com_init();
        for (i, p) in PROPS.iter().enumerate() {
            assert!(key(i as u8).is_some(), "{}", p.key);
            assert_eq!(PROPS.iter().filter(|q| q.key == p.key || q.title == p.title).count(), 1, "{}", p.key);
        }
        let v = of_file(
            r"C:\Windows\System32\notepad.exe",
            &[at("System.Company"), at("System.DateAccessed"), at("System.FileVersion")],
            false,
        );
        assert!(v[0].1.text.contains("Microsoft") && v[1].1.num > 0 && !v[2].1.text.is_empty(), "{v:?}");
    }
}
