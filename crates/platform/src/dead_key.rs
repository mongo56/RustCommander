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

/// What the key left of 1 is labelled with on the current keyboard layout
/// (`` ` `` on a US one, `¸` on a Slovenian one, where it is a dead key).
#[cfg(windows)]
pub fn key_left_of_1() -> Option<char> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{MapVirtualKeyW, MAPVK_VK_TO_CHAR, MAPVK_VSC_TO_VK};

    // Scan code 0x29: the key left of 1 on every PC keyboard.
    let code = unsafe {
        let vk = MapVirtualKeyW(0x29, MAPVK_VSC_TO_VK);
        MapVirtualKeyW(vk, MAPVK_VK_TO_CHAR)
    };
    // The top bit marks a dead key; the character is in the low word.
    char::from_u32(code & 0xffff).filter(|c| !c.is_control() && *c != '\0')
}

#[cfg(not(windows))]
pub fn key_left_of_1() -> Option<char> {
    Some('`')
}
