//! Compares our OneDrive state with what the Windows property system reports,
//! item by item. Prints only counts and raw attribute values, never names.
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use swiftexplorer::{cloud, engine, shell};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::UI::Shell::IShellItem2;
use windows_core::{GUID, Interface};

fn main() {
    let root = std::env::args().nth(1).or(std::env::var("OneDrive").ok()).expect("no OneDrive folder");
    engine::expose_placeholders();
    shell::com_init();
    // System.StorageProviderState
    let key = PROPERTYKEY { fmtid: GUID::from_u128(0xe77e90df_6271_4f5b_834f_2dd1f245dda4), pid: 3 };
    let mut dirs = vec![root];
    let mut t: BTreeMap<String, u32> = BTreeMap::new();
    let (mut n, mut bad) = (0, 0);
    while let Some(d) = dirs.pop() {
        if n > 600 {
            break;
        }
        let Ok(l) = engine::list_dir(&d, &AtomicBool::new(false), |_| true) else { continue };
        let sync = cloud::in_sync_root(&d);
        for i in 0..l.len().min(80) {
            let e = l.entries[i];
            let p = shell::join(&d, &l.name(i));
            if e.is_dir() && dirs.len() < 60 {
                dirs.insert(0, p.clone());
            }
            let win = shell::item_from_path(&p)
                .and_then(|x| x.cast::<IShellItem2>())
                .and_then(|x| unsafe { x.GetUInt32(&key) });
            let ours = if cloud::needs_shell(e.attrs, e.tag) {
                cloud::folder_state(&p)
            } else {
                cloud::state(e.attrs, e.tag, sync)
            };
            use cloud::CloudState::{self, *};
            let ok = matches!(
                (win.as_ref().ok(), ours),
                (Option::None | Some(0), CloudState::None)
                    | (Some(1), OnlineOnly)
                    | (Some(2), Available)
                    | (Some(3), AlwaysAvailable)
                    | (Some(4 | 5 | 6 | 10), Pending)
                    | (Some(9), Excluded)
            );
            n += 1;
            bad += !ok as u32;
            *t.entry(format!(
                "{} dir={} attrs={:#x} tag={:#x} windows={:?} ours={ours:?}",
                if ok { "ok " } else { "BAD" },
                e.is_dir(),
                e.attrs,
                e.tag,
                win.ok()
            ))
            .or_default() += 1;
        }
    }
    for (k, v) in &t {
        println!("{v:5} {k}");
    }
    println!("{n} items, {bad} mismatches");
}
