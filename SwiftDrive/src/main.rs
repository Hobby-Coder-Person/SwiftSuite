//! The background program. Without arguments: sync, with a tray icon.
#![windows_subsystem = "windows"]
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.is_empty() || a[0] == "run" {
        if let Err(e) = swiftdrive::tray::run() {
            swiftdrive::log(format!("not started: {e}"));
            swiftdrive::tray::message(&e);
        }
    } else {
        // Started from an Explorer menu: no console, so answers go to a window or the clipboard.
        swiftdrive::ipc::verb(&a);
    }
}
