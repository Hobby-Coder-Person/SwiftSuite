//! What a screen reader is told about windows: `uia_name <hwnd>...`
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Accessibility::*;
fn main() -> windows_core::Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let u: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
        for h in std::env::args().skip(1).filter_map(|a| a.parse::<isize>().ok()) {
            let e = u.ElementFromHandle(HWND(h as _))?;
            println!(
                "{} {}",
                String::from_utf16_lossy(&e.CurrentLocalizedControlType()?),
                String::from_utf16_lossy(&e.CurrentName()?)
            );
        }
    }
    Ok(())
}
