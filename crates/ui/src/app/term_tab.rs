//! `TermTab` (split panes of one tab), the key, mouse, paste and wheel byte
//! helpers a terminal sends.
//!
//! A child module of `term.rs` (its private parts are used here).

use super::*;

/// What a paste sends when the clipboard holds only a picture: Alt+V, the
/// key Claude Code reads the clipboard image on (Windows).
pub(super) const IMAGE_PASTE: &[u8] = b"\x1bv";

/// What pasting `text` sends: line breaks as Enter (`\r`); in bracketed
/// paste mode (the program asked for it) wrapped in `ESC [ 200 ~` ..
/// `ESC [ 201 ~`, with ESC characters dropped so the text can't end the
/// bracket itself.
pub(super) fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if !bracketed {
        return text.into_bytes();
    }
    let mut bytes = b"\x1b[200~".to_vec();
    bytes.extend(text.replace('\x1b', "").into_bytes());
    bytes.extend(b"\x1b[201~");
    bytes
}

/// Dropped paths as typed text: separated by spaces, each in double quotes
/// when it has a space or a character shells treat specially (Windows
/// Terminal does the same).
pub(super) fn drop_text(paths: &[PathBuf]) -> String {
    let quote = |p: &PathBuf| {
        let s = p.to_string_lossy();
        if s.chars().any(|c| c.is_whitespace() || "&()[]{}^=;!'+,`~$#@%".contains(c)) {
            format!("\"{s}\"")
        } else {
            s.into_owned()
        }
    };
    paths.iter().map(quote).collect::<Vec<_>>().join(" ")
}

/// The arrow keys the wheel sends on the alternate screen (programs like
/// `less`, which don't scroll a history): Up for positive `lines`.
pub(super) fn wheel_arrows(app_cursor: bool, lines: i32) -> Vec<u8> {
    let key = match (lines > 0, app_cursor) {
        (true, true) => "\x1bOA",
        (true, false) => "\x1b[A",
        (false, true) => "\x1bOB",
        (false, false) => "\x1b[B",
    };
    key.repeat(lines.unsigned_abs() as usize).into_bytes()
}

/// Wheel lines per wheel report sent to a program tracking the mouse (one
/// notch; programs scroll a few lines per report themselves).
pub(super) const WHEEL_LINES: i32 = 3;

/// Whether a mouse action goes to the program: it turned on mouse tracking
/// (1000, 1002 or 1003) and Shift isn't held (Shift+click, drag and wheel
/// stay ours: selection, copy/paste, history; the xterm convention).
pub(super) fn reports_mouse(mode: TermMode, mods: keyboard::Modifiers) -> bool {
    mode.intersects(TermMode::MOUSE_MODE) && !mods.shift()
}

/// One mouse report for a program that turned on mouse tracking. `code`:
/// button 0 left, 1 middle, 2 right, 3 none, 64/65 wheel up/down, plus 32
/// for a move; the modifiers add Shift 4, Alt 8, Ctrl 16. At viewport cell
/// `line`, `col`. In SGR form (`ESC [ < b ; col ; row M`, `m` for a
/// release) if the program asked for it, else the legacy X10 form
/// (`ESC [ M` and three bytes, a release is button 3), where cells past 222
/// are clamped (past 2014 in UTF-8 mode, 1005).
pub(super) fn mouse_report(mode: TermMode, code: u8, pressed: bool, line: u16, col: u16, mods: keyboard::Modifiers) -> Vec<u8> {
    let mods = 4 * mods.shift() as u8 + 8 * mods.alt() as u8 + 16 * mods.control() as u8;
    if mode.contains(TermMode::SGR_MOUSE) {
        let end = if pressed { 'M' } else { 'm' };
        return format!("[<{};{};{}{end}", code + mods, col as u32 + 1, line as u32 + 1).into_bytes();
    }
    let code = if pressed { code } else { 3 };
    let mut bytes = vec![0x1b, b'[', b'M', 32 + code + mods];
    for v in [col, line] {
        if mode.contains(TermMode::UTF8_MOUSE) {
            let c = char::from_u32(32 + 1 + v.min(2014) as u32).unwrap_or(' ');
            bytes.extend(c.to_string().into_bytes());
        } else {
            bytes.push((32 + 1 + v.min(222)) as u8);
        }
    }
    bytes
}

/// Wheel reports (buttons 64/65): `notches` reports up (positive) or down,
/// at viewport cell `line`, `col` (`mouse_report`).
pub(super) fn wheel_reports(mode: TermMode, notches: i32, line: u16, col: u16, mods: keyboard::Modifiers) -> Vec<u8> {
    let code = if notches > 0 { 64 } else { 65 };
    mouse_report(mode, code, true, line, col, mods).repeat(notches.unsigned_abs() as usize)
}

/// Whether closing a terminal asks first: a program other than the idle
/// shell runs in it.
pub(super) fn close_needs_confirm(program: Option<&str>) -> bool {
    program.is_some()
}

/// The question at quit, if terminals are still running.
pub(super) fn quit_question(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 terminal is still running. Quit anyway?".to_owned()),
        n => Some(format!("{n} terminals are still running. Quit anyway?")),
    }
}

/// A terminal tab: one terminal, or several in split panes.
pub(in super::super) struct TermTab {
    pub(super) panes: pane_grid::State<u64>,
    /// The pane that gets the keys (the one `Screen::Term` names while shown).
    pub(super) focus: pane_grid::Pane,
}

impl TermTab {
    pub(super) fn new(id: u64) -> TermTab {
        let (panes, focus) = pane_grid::State::new(id);
        TermTab { panes, focus }
    }

    /// Its terminals, oldest first.
    pub(super) fn ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self.panes.iter().map(|(_, &id)| id).collect();
        ids.sort_unstable();
        ids
    }

    /// The terminals drawn: all, or the zoomed one.
    pub(super) fn drawn(&self) -> Vec<u64> {
        match self.panes.maximized().and_then(|p| self.panes.get(p)) {
            Some(&id) => vec![id],
            None => self.ids(),
        }
    }

    pub(super) fn pane(&self, id: u64) -> Option<pane_grid::Pane> {
        self.panes.iter().find(|(_, &t)| t == id).map(|(&p, _)| p)
    }

    /// `MoveTerminalLeft/Right/Up/Down`: the focused pane swaps places with
    /// the pane next to it in `direction`; with none there, it moves to that
    /// edge of the entry, across all the others (how a side-by-side pair
    /// becomes a stacked one). `false` if nothing changed.
    pub(super) fn move_focused(&mut self, direction: pane_grid::Direction) -> bool {
        use pane_grid::{Axis, Direction, Edge, Node};
        if self.panes.len() < 2 {
            return false;
        }
        if let Some(next) = self.panes.adjacent(self.focus, direction) {
            self.panes.swap(self.focus, next);
            return true;
        }
        let (edge, axis, first) = match direction {
            Direction::Left => (Edge::Left, Axis::Vertical, true),
            Direction::Right => (Edge::Right, Axis::Vertical, false),
            Direction::Up => (Edge::Top, Axis::Horizontal, true),
            Direction::Down => (Edge::Bottom, Axis::Horizontal, false),
        };
        // Already alone along that edge: moving would only reset the split ratio.
        if let Node::Split { axis: a, a: left, b: right, .. } = self.panes.layout() {
            let side = if first { left } else { right };
            if *a == axis && matches!(**side, Node::Pane(p) if p == self.focus) {
                return false;
            }
        }
        let id = self.focused();
        self.panes.move_to_edge(self.focus, edge);
        // The moved terminal gets a new pane.
        if let Some(pane) = self.pane(id) {
            self.focus = pane;
        }
        true
    }

    /// The focused terminal.
    pub(super) fn focused(&self) -> u64 {
        self.panes.get(self.focus).copied().unwrap_or_default()
    }
}

/// The bytes a terminal sends for a key press, or `None` for keys it
/// doesn't send anything for. `text` is what the key typed (with the
/// keyboard layout and AltGr applied); `app_cursor`: the program asked for
/// application cursor keys (`ESC O A` instead of `ESC [ A`).
pub(in super::super) fn key_bytes(
    key: &keyboard::Key,
    mods: keyboard::Modifiers,
    text: Option<&str>,
    app_cursor: bool,
) -> Option<Vec<u8>> {
    let (ctrl, alt, shift) = (mods.control(), mods.alt(), mods.shift());
    // xterm's modifier parameter: 1 + Shift 1, Alt 2, Ctrl 4.
    let m = 1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8;
    let esc = |s: &str| -> Vec<u8> { if alt { [b"\x1b", s.as_bytes()].concat() } else { s.as_bytes().to_vec() } };
    // Cursor keys: `ESC [ A`, `ESC O A` in app mode, `ESC [ 1 ; m A` with modifiers.
    let cursor = |c: char| -> Vec<u8> {
        if m > 1 {
            format!("\x1b[1;{m}{c}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{c}").into_bytes()
        } else {
            format!("\x1b[{c}").into_bytes()
        }
    };
    // `ESC [ n ~`, `ESC [ n ; m ~` with modifiers.
    let tilde = |n: u8| -> Vec<u8> {
        if m > 1 { format!("\x1b[{n};{m}~").into_bytes() } else { format!("\x1b[{n}~").into_bytes() }
    };
    // F1-F4: `ESC O P`, `ESC [ 1 ; m P` with modifiers.
    let pf = |c: char| -> Vec<u8> {
        if m > 1 { format!("\x1b[1;{m}{c}").into_bytes() } else { format!("\x1bO{c}").into_bytes() }
    };
    match key {
        keyboard::Key::Named(named) => Some(match named {
            Named::Enter => esc("\r"),
            Named::Tab if shift => b"\x1b[Z".to_vec(),
            Named::Tab => esc("\t"),
            Named::Backspace if ctrl => esc("\x08"),
            Named::Backspace => esc("\x7f"),
            Named::Escape => esc("\x1b"),
            Named::Space if ctrl => b"\0".to_vec(),
            Named::Space => esc(" "),
            Named::ArrowUp => cursor('A'),
            Named::ArrowDown => cursor('B'),
            Named::ArrowRight => cursor('C'),
            Named::ArrowLeft => cursor('D'),
            Named::Home => cursor('H'),
            Named::End => cursor('F'),
            Named::Insert => tilde(2),
            Named::Delete => tilde(3),
            Named::PageUp => tilde(5),
            Named::PageDown => tilde(6),
            Named::F1 => pf('P'),
            Named::F2 => pf('Q'),
            Named::F3 => pf('R'),
            Named::F4 => pf('S'),
            Named::F5 => tilde(15),
            Named::F6 => tilde(17),
            Named::F7 => tilde(18),
            Named::F8 => tilde(19),
            Named::F9 => tilde(20),
            Named::F10 => tilde(21),
            Named::F11 => tilde(23),
            Named::F12 => tilde(24),
            _ => return None,
        }),
        keyboard::Key::Character(c) => {
            let typed = text.filter(|t| !t.is_empty() && !t.chars().any(char::is_control));
            // Ctrl+Alt is AltGr on Windows: send what it typed (`@`, `\`, ...).
            if ctrl && alt {
                if let Some(t) = typed {
                    return Some(t.as_bytes().to_vec());
                }
            }
            if ctrl {
                let ch = c.chars().next()?.to_ascii_lowercase();
                let code = match ch {
                    'a'..='z' => ch as u8 - b'a' + 1,
                    '@' | '2' | ' ' => 0,
                    '[' | '3' => 0x1b,
                    '\\' | '4' => 0x1c,
                    ']' | '5' => 0x1d,
                    '^' | '6' => 0x1e,
                    '_' | '-' | '7' => 0x1f,
                    '?' | '8' => 0x7f,
                    _ => return typed.map(esc),
                };
                return Some(if alt { vec![0x1b, code] } else { vec![code] });
            }
            typed.or(Some(c.as_str())).map(esc)
        }
        keyboard::Key::Unidentified => text.filter(|t| !t.is_empty()).map(esc),
    }
}
