//! Command line control.
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(swiftdrive::ipc::cli(&a));
}
