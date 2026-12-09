//! A native Yes/No message box, for when the app's own window can't draw
//! its dialogs (e.g. the GPU renderer lost its device).

/// Asks a Yes/No question in a Windows message box owned by `window` (an
/// HWND; 0 for none), on top of other windows. Blocks until answered; true
/// for Yes.
#[cfg(windows)]
pub fn ask_yes_no(window: isize, title: &str, text: &str) -> bool {
    use std::ffi::c_void;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_ICONWARNING, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO,
    };

    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (title, text) = (wide(title), wide(text));
    let flags = MB_YESNO | MB_ICONWARNING | MB_SETFOREGROUND | MB_TOPMOST;
    unsafe {
        MessageBoxW(Some(HWND(window as *mut c_void)), PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), flags) == IDYES
    }
}

#[cfg(not(windows))]
pub fn ask_yes_no(_window: isize, _title: &str, _text: &str) -> bool {
    false
}
