//! What Windows tells about each item of a shell folder, as it finds them.
//! Usage: net_probe <parsing name>
use std::time::Instant;
use swiftexplorer::columns;
use swiftexplorer::shell::{self, Pidl};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::UI::Shell::*;
use windows_core::Interface;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    shell::com_init();
    let t = Instant::now();
    shell::each_virtual(&Pidl::parse(&a[1]).unwrap(), &[], &mut |n, _, v| unsafe {
        println!("== {} at {:.1?}\n   {}", String::from_utf16_lossy(n), t.elapsed(), v.parse);
        println!("   again from its name: {}", Pidl::parse(&v.parse).is_ok());
        let i: IShellItem2 = v.pidl.item().unwrap().cast().unwrap();
        let g = windows_core::GUID::from_u128(0x656a3bb3_ecc0_43fd_8477_4ae0404a96cd);
        for pid in (8192..8200).chain(12288..12304) {
            let k = PROPERTYKEY { fmtid: g, pid };
            if let Ok(x) = i.GetProperty(&k) {
                println!("   pnpx {pid} = {}", columns::show(&k, &x));
            }
        }
        for n in [
            "Category",
            "PresentationUrl",
            "Manufacturer",
            "ModelName",
            "ModelNumber",
            "SerialNumber",
            "IpAddress",
            "FriendlyName",
            "PhysicalDeviceLocation",
            "DeviceDescription1",
            "WiFiDirect.DeviceAddress",
            "NetworkName",
            "DiscoveryMethod",
        ] {
            let n = format!("System.Devices.{n}");
            match columns::key_of(&n) {
                None => println!("   {n}: no such property"),
                Some(k) => {
                    if let Ok(x) = i.GetProperty(&k) {
                        println!("   {n} = {}", columns::show(&k, &x));
                    }
                }
            }
        }
        true
    })
    .unwrap();
}
