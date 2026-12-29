//! A pretend cloud, to see how the program behaves while an online-only file
//! is downloaded: slow_cloud <new folder> <file> <seconds> [fail]
//! The folder gets the file as an online-only one that takes that long to
//! arrive. Ends, and lets go of the folder, when "stop.txt" appears beside it.
//! Registers a sync folder with Windows, so use a virtual machine.
use std::os::windows::fs::FileExt;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;
use swiftexplorer::engine::wide;
use windows::Win32::Foundation::{NTSTATUS, STATUS_CLOUD_FILE_NETWORK_UNAVAILABLE, STATUS_SUCCESS};
use windows::Win32::Storage::CloudFilters::*;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_NORMAL, FILE_BASIC_INFO};
use windows_core::PCWSTR;

struct Cloud {
    file: std::fs::File,
    pause: Duration,
    fail: bool,
}
static CLOUD: OnceLock<Cloud> = OnceLock::new();
static CANCEL: AtomicBool = AtomicBool::new(false);
const PIECE: i64 = 1 << 20;

struct Job(CF_CONNECTION_KEY, i64, i64, i64, i64);
fn give(j: &Job, status: NTSTATUS, at: i64, data: Option<&[u8]>, len: i64) -> windows_core::Result<()> {
    let info = CF_OPERATION_INFO {
        StructSize: size_of::<CF_OPERATION_INFO>() as u32,
        Type: CF_OPERATION_TYPE_TRANSFER_DATA,
        ConnectionKey: j.0,
        TransferKey: j.1,
        RequestKey: j.2,
        ..Default::default()
    };
    let head = std::mem::offset_of!(CF_OPERATION_PARAMETERS, Anonymous);
    let mut p = CF_OPERATION_PARAMETERS {
        ParamSize: (head + size_of::<CF_OPERATION_PARAMETERS_0_0>()) as u32,
        ..Default::default()
    };
    p.Anonymous.TransferData = CF_OPERATION_PARAMETERS_0_0 {
        Flags: CF_OPERATION_TRANSFER_DATA_FLAG_NONE,
        CompletionStatus: status,
        Buffer: data.map_or(std::ptr::null(), |d| d.as_ptr() as _),
        Offset: at,
        Length: len,
    };
    unsafe { CfExecute(&info, &mut p) }
}
unsafe extern "system" fn on_fetch(info: *const CF_CALLBACK_INFO, p: *const CF_CALLBACK_PARAMETERS) {
    let j = unsafe {
        let (i, d) = (&*info, &(*p).Anonymous.FetchData);
        Job(i.ConnectionKey, i.TransferKey, i.RequestKey, d.RequiredFileOffset, d.RequiredLength)
    };
    println!("asked for {} bytes from {}", j.4, j.3);
    CANCEL.store(false, Relaxed);
    std::thread::spawn(move || {
        let c = CLOUD.get().unwrap();
        let (mut at, end) = (j.3, j.3 + j.4);
        while at < end {
            std::thread::sleep(c.pause);
            if CANCEL.load(Relaxed) {
                return println!("stopped at {at}");
            }
            if c.fail && at > j.3 {
                println!("failing: {:?}", give(&j, STATUS_CLOUD_FILE_NETWORK_UNAVAILABLE, at, None, end - at));
                return;
            }
            let mut b = vec![0; PIECE.min(end - at) as usize];
            let n = c.file.seek_read(&mut b, at as u64).unwrap();
            if let Err(e) = give(&j, STATUS_SUCCESS, at, Some(&b[..n]), n as i64) {
                return println!("not taken at {at}: {e}");
            }
            at += n as i64;
        }
        println!("all sent");
    });
}
unsafe extern "system" fn on_cancel(_: *const CF_CALLBACK_INFO, _: *const CF_CALLBACK_PARAMETERS) {
    println!("told to stop");
    CANCEL.store(true, Relaxed);
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let (root, from) = (Path::new(&a[0]), Path::new(&a[1]));
    let size = std::fs::metadata(from).unwrap().len() as i64;
    let pieces = (size / PIECE + 1) as f64;
    let _ = CLOUD.set(Cloud {
        file: std::fs::File::open(from).unwrap(),
        pause: Duration::from_secs_f64(a[2].parse::<f64>().unwrap() / pieces),
        fail: a.get(3).is_some_and(|x| x == "fail"),
    });
    std::fs::create_dir(root).expect("a folder that does not exist yet");
    let (w, n, v) = (wide(&a[0]), wide("Slow cloud"), wide("1"));
    let r = CF_SYNC_REGISTRATION {
        StructSize: size_of::<CF_SYNC_REGISTRATION>() as u32,
        ProviderName: PCWSTR(n.as_ptr()),
        ProviderVersion: PCWSTR(v.as_ptr()),
        ProviderId: windows_core::GUID::from_u128(0x0f3d5a52_6c1e_4d0b_8a43_7c1b1f0a9e11),
        ..Default::default()
    };
    let p = CF_SYNC_POLICIES {
        StructSize: size_of::<CF_SYNC_POLICIES>() as u32,
        Hydration: CF_HYDRATION_POLICY {
            Primary: CF_HYDRATION_POLICY_PROGRESSIVE,
            Modifier: CF_HYDRATION_POLICY_MODIFIER_NONE,
        },
        Population: CF_POPULATION_POLICY {
            Primary: CF_POPULATION_POLICY_ALWAYS_FULL,
            Modifier: CF_POPULATION_POLICY_MODIFIER_NONE,
        },
        ..Default::default()
    };
    let cb = |t, f| CF_CALLBACK_REGISTRATION { Type: t, Callback: f };
    let table = [
        cb(CF_CALLBACK_TYPE_FETCH_DATA, Some(on_fetch as _)),
        cb(CF_CALLBACK_TYPE_CANCEL_FETCH_DATA, Some(on_cancel as _)),
        cb(CF_CALLBACK_TYPE_NONE, None),
    ];
    let name = wide(&from.file_name().unwrap().to_string_lossy());
    let mut item = [CF_PLACEHOLDER_CREATE_INFO {
        RelativeFileName: PCWSTR(name.as_ptr()),
        FsMetadata: CF_FS_METADATA {
            BasicInfo: FILE_BASIC_INFO { FileAttributes: FILE_ATTRIBUTE_NORMAL.0, ..Default::default() },
            FileSize: size,
        },
        FileIdentity: b"file".as_ptr() as _,
        FileIdentityLength: 4,
        Flags: CF_PLACEHOLDER_CREATE_FLAG_MARK_IN_SYNC,
        ..Default::default()
    }];
    unsafe {
        let d = PCWSTR(w.as_ptr());
        CfRegisterSyncRoot(d, &r, &p, CF_REGISTER_FLAG_DISABLE_ON_DEMAND_POPULATION_ON_ROOT).unwrap();
        let key = CfConnectSyncRoot(d, table.as_ptr(), None, CF_CONNECT_FLAG_NONE).unwrap();
        CfCreatePlaceholders(d, &mut item, CF_CREATE_FLAG_NONE, None).unwrap();
        println!("ready, {size} bytes");
        while !root.with_file_name("stop.txt").exists() {
            std::thread::sleep(Duration::from_millis(200));
        }
        let _ = CfDisconnectSyncRoot(key);
        CfUnregisterSyncRoot(d).unwrap();
    }
}
