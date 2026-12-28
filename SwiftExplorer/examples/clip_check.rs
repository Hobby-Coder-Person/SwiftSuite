//! Checks cut, copy and paste. Runs on a window station of its own, so it has
//! its own clipboard and never touches the user's. Usage: clip_check <work folder>
use swiftexplorer::shell::{self, Op, Pidl};
use windows::Win32::System::StationsAndDesktops::*;
use windows_core::PCWSTR;

fn main() {
    let r = std::env::args().nth(1).unwrap();
    std::thread::spawn(move || unsafe {
        const ALL: u32 = 0x1000_0000; // GENERIC_ALL
        let ws = CreateWindowStationW(PCWSTR::null(), 0, ALL, None).expect("window station");
        SetProcessWindowStation(ws).expect("switch station");
        let d = CreateDesktopW(windows_core::w!("clip"), PCWSTR::null(), None, Default::default(), ALL, None)
            .expect("desktop");
        SetThreadDesktop(d).expect("switch desktop");
        shell::com_init();
        assert!(!shell::clip_has_files(), "new clipboard should be empty");
        std::fs::create_dir_all(format!("{r}\\to")).unwrap();
        for f in ["a.txt", "b.txt"] {
            std::fs::write(format!("{r}\\{f}"), "x").unwrap();
        }
        let items: Vec<Pidl> = ["a.txt", "b.txt"].iter().map(|f| Pidl::parse(&format!("{r}\\{f}")).unwrap()).collect();
        shell::clip_set(&items, false).unwrap();
        let (f, cut) = shell::clip_files().unwrap();
        println!("copy: {} files, cut={cut}, has_files={}", f.len(), shell::clip_has_files());
        shell::clip_set(&items, true).unwrap();
        let (f, cut) = shell::clip_files().unwrap();
        println!("cut: {} files, cut={cut}", f.len());
        let items = f.iter().map(|p| Pidl::parse(p).unwrap()).collect();
        let done = shell::perform(None, Op::Move { items, to: format!("{r}\\to") });
        println!("paste moved: {} (error {:?})", std::path::Path::new(&format!("{r}\\to\\b.txt")).exists(), done.error);
        shell::clip_text("\"C:\\a b\"");
        println!("text replaces files: {}", !shell::clip_has_files());
    })
    .join()
    .unwrap();
}
