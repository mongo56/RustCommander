//! A taskbar button of its own for a window (the detached terminal window).

/// Gives window `window` its own taskbar button: it gets AppUserModelID
/// `app_id` instead of the process's, so the taskbar doesn't group it with
/// the other windows, and shows the window's own icon and title. Pinning
/// it is turned off: a pinned button would have nothing to start.
#[cfg(windows)]
pub fn set_window_app_id(window: isize, app_id: &str) {
    use std::ffi::c_void;
    use std::mem::ManuallyDrop;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Storage::EnhancedStorage::{PKEY_AppUserModel_ID, PKEY_AppUserModel_PreventPinning};
    use windows::Win32::System::Com::CoTaskMemAlloc;
    use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};

    // A PROPVARIANT frees its string with `PropVariantClear` when dropped,
    // so the string has to come from `CoTaskMemAlloc`.
    let wide: Vec<u16> = app_id.encode_utf16().chain([0]).collect();
    let id = unsafe {
        let text = CoTaskMemAlloc(wide.len() * 2) as *mut u16;
        if text.is_null() {
            return;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), text, wide.len());
        PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_LPWSTR,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 { pwszVal: PWSTR(text) },
                }),
            },
        }
    };
    let no_pin = PROPVARIANT::from(true);
    unsafe {
        let Ok(store) = SHGetPropertyStoreForWindow::<IPropertyStore>(HWND(window as *mut c_void)) else { return };
        // PreventPinning has to be set before the id.
        let _ = store.SetValue(&PKEY_AppUserModel_PreventPinning, &no_pin);
        let _ = store.SetValue(&PKEY_AppUserModel_ID, &id);
        let _ = store.Commit();
    }
}

#[cfg(not(windows))]
pub fn set_window_app_id(_window: isize, _app_id: &str) {}
