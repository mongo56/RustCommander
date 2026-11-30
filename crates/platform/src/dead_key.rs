//! Forgetting a pending dead key.

/// Clears a dead key the keyboard layout is still holding (on a Slovenian
/// layout the key left of 1 is the dead key `¸`): when that key runs a
/// command instead of typing, the next letter would otherwise come out
/// combined with it (`c` as `ç`, `l` as `¸l`). Translating a space consumes
/// the pending dead key; the result is thrown away. Nothing happens when
/// no dead key is pending (a space alone translates to a space).
#[cfg(windows)]
pub fn clear_dead_key() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{MapVirtualKeyW, ToUnicode, MAPVK_VK_TO_VSC, VK_SPACE};

    let state = [0u8; 256];
    let mut buf = [0u16; 8];
    unsafe {
        let scan = MapVirtualKeyW(u32::from(VK_SPACE.0), MAPVK_VK_TO_VSC);
        let _ = ToUnicode(u32::from(VK_SPACE.0), scan, Some(&state), &mut buf, 0);
    }
}

#[cfg(not(windows))]
pub fn clear_dead_key() {}
