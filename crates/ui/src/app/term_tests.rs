//! Tests of `term.rs` and its child modules.
//!
//! A child module of `term.rs` (its private parts are used here).

use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use iced::keyboard::Key;
    use iced::keyboard::Modifiers as M;

    /// Measures how the grid's font resolves: run with
    /// `cargo test -p rustcommander measure_fonts -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn measure_fonts() {
        use iced::advanced::graphics::text::{font_system, Paragraph};
        use iced::advanced::text::Paragraph as _;
        load_fonts();
        let fonts = [
            ("MONOSPACE", Font::MONOSPACE),
            ("bundled", BUNDLED_FONT),
            ("Consolas", Font::with_name("Consolas")),
        ];
        for (name, base) in fonts {
            for (style, w, it) in [("regular", Weight::Normal, false), ("bold", Weight::Bold, false),
                ("italic", Weight::Normal, true), ("bold italic", Weight::Bold, true)] {
                let font = Font { weight: w, style: if it { FontStyle::Italic } else { FontStyle::Normal }, ..base };
                let sample = "0".repeat(100);
                let p = Paragraph::with_text(iced::advanced::Text {
                    content: sample.as_str(),
                    bounds: Size::INFINITE,
                    size: Pixels(14.0),
                    line_height: LineHeight::Absolute(Pixels(18.0)),
                    font,
                    align_x: iced::advanced::text::Alignment::Left,
                    align_y: alignment::Vertical::Top,
                    shaping: Shaping::Basic,
                    wrapping: Wrapping::None,
                });
                let mut face = String::new();
                let mut y = 0.0;
                if let Some(run) = p.buffer().layout_runs().next() {
                    y = run.line_y;
                    if let Some(g) = run.glyphs.first() {
                        let mut fs = font_system().write().unwrap();
                        if let Some(f) = fs.raw().db().face(g.font_id) {
                            face = format!("{} ({:?} {:?})", f.post_script_name, f.weight, f.style);
                        }
                    }
                }
                println!("{name:14} {style:12} w={:.4} baseline={y:.2} face={face}", p.min_width() / 100.0);
            }
        }
        for base in [Font::MONOSPACE, BUNDLED_FONT] {
            let m = Metrics::new(base, 14.0);
            for (bold, italic) in [(true, false), (false, true), (true, true)] {
                let (font, synthetic) = m.style_font(bold, italic);
                println!("bold={bold} italic={italic}: drawn with {font:?}, synthetic bold {synthetic}");
            }
        }
    }

    #[test]
    fn scripts_are_known_by_extension() {
        assert_eq!(script_kind(Path::new(r"C:\a\b.ps1")), Some(Script::PowerShell));
        assert_eq!(script_kind(Path::new(r"C:\a\B.PS1")), Some(Script::PowerShell));
        assert_eq!(script_kind(Path::new("run.Cmd")), Some(Script::Batch));
        assert_eq!(script_kind(Path::new("run.BAT")), Some(Script::Batch));
        for no in ["a.psm1", "a.ps1.txt", "ps1", "a.exe", "cmd", "a."] {
            assert_eq!(script_kind(Path::new(no)), None, "{no}");
        }
    }

    #[test]
    fn shell_families() {
        assert_eq!(shell_family("powershell.exe -NoLogo"), ShellFamily::WindowsPowerShell);
        assert_eq!(shell_family(r#""C:\Program Files\PowerShell\7\pwsh.exe" -NoLogo"#), ShellFamily::Pwsh);
        assert_eq!(shell_family("PWSH"), ShellFamily::Pwsh);
        assert_eq!(shell_family(r"C:\Windows\System32\CMD.EXE /k"), ShellFamily::Cmd);
        assert_eq!(shell_family("bash.exe -l"), ShellFamily::Other);
        assert_eq!(shell_family(""), ShellFamily::Other);
    }

    #[test]
    fn script_lines() {
        let dir = Path::new(r"C:\Scripts");
        let (shell, line) = script_run("powershell.exe -NoLogo", Script::PowerShell, dir, "it's.ps1");
        assert_eq!(shell, "powershell.exe -NoLogo -ExecutionPolicy Bypass");
        assert_eq!(line, "& '.\\it''s.ps1'");
        let (shell, line) = script_run("pwsh -NoLogo", Script::PowerShell, dir, "build-all_2.ps1");
        assert_eq!((shell.as_str(), line.as_str()), ("pwsh -NoLogo -ExecutionPolicy Bypass", ".\\build-all_2.ps1"));
        // A policy of its own or a trailing command: left as it is.
        assert_eq!(script_run("pwsh -ep RemoteSigned", Script::PowerShell, dir, "a.ps1").0, "pwsh -ep RemoteSigned");
        assert_eq!(script_run("pwsh -NoExit -Command x", Script::PowerShell, dir, "a.ps1").0, "pwsh -NoExit -Command x");
        // Batch files need no policy.
        assert_eq!(script_run("pwsh", Script::Batch, dir, "go.cmd"), ("pwsh".into(), ".\\go.cmd".into()));
        assert_eq!(script_run("pwsh", Script::Batch, dir, "x & y.cmd").1, "& '.\\x & y.cmd'");
        assert_eq!(script_run("pwsh", Script::Batch, dir, "\u{2019}q.bat").1, "& '.\\\u{2019}\u{2019}q.bat'");
        assert_eq!(script_run("cmd.exe", Script::Batch, dir, "x & y.cmd"), ("cmd.exe".into(), "\"x & y.cmd\"".into()));
        assert_eq!(
            script_run("cmd.exe", Script::PowerShell, dir, "a b.ps1").1,
            "powershell -NoProfile -ExecutionPolicy Bypass -File \"a b.ps1\""
        );
        // cmd can't be in a UNC folder: the full path.
        let unc = Path::new(r"\\server\share\tools");
        assert_eq!(script_run("cmd", Script::Batch, unc, "go.bat").1, r#""\\server\share\tools\go.bat""#);
        // Another shell: one that runs the script.
        assert_eq!(script_run("bash -l", Script::Batch, dir, "go.bat"), ("cmd.exe".into(), "\"go.bat\"".into()));
        let (shell, line) = script_run("bash -l", Script::PowerShell, dir, "go.ps1");
        assert_eq!(shell, format!("{} -ExecutionPolicy Bypass", crate::config::DEFAULT_BUILTIN_SHELL));
        assert_eq!(line, ".\\go.ps1");
    }

    #[test]
    fn external_script_commands() {
        let dir = Path::new(r"C:\Scripts");
        assert_eq!(
            external_script_command(Script::PowerShell, dir, "a b.ps1"),
            ("powershell.exe", "-NoExit -ExecutionPolicy Bypass -File \"a b.ps1\"".to_owned())
        );
        assert_eq!(external_script_command(Script::Batch, dir, "x&y.cmd"), ("cmd.exe", "/k \"\"x&y.cmd\"\"".to_owned()));
        let unc = Path::new(r"\\srv\s");
        assert_eq!(external_script_command(Script::Batch, unc, "a.bat").1, r#"/k ""\\srv\s\a.bat"""#);
    }

    #[test]
    fn powershell_quoting() {
        assert_eq!(ps_quote("a"), "'a'");
        assert_eq!(ps_quote("it's"), "'it''s'");
        assert_eq!(ps_quote("\u{2018}x\u{201b}"), "'\u{2018}\u{2018}x\u{201b}\u{201b}'");
        assert_eq!(ps_quote("$a `b\""), "'$a `b\"'");
    }

    #[test]
    fn cd_lines() {
        let dir = Path::new(r"C:\My Files");
        let ps = r"Set-Location -LiteralPath 'C:\My Files'";
        assert_eq!(cd_line(ShellFamily::WindowsPowerShell, dir), ps);
        assert_eq!(cd_line(ShellFamily::Pwsh, dir), ps);
        assert_eq!(cd_line(ShellFamily::WindowsPowerShell, Path::new(r"C:\it's")), r"Set-Location -LiteralPath 'C:\it''s'");
        assert_eq!(cd_line(ShellFamily::Cmd, dir), r#"cd /d "C:\My Files""#);
        assert_eq!(cd_line(ShellFamily::Cmd, Path::new(r"C:\a&b\100%")), r#"cd /d "C:\a&b\100%""#);
        assert_eq!(cd_line(ShellFamily::Cmd, Path::new(r"\\srv\share\x")), r#"pushd "\\srv\share\x""#);
        assert_eq!(cd_line(ShellFamily::Other, Path::new("/home/a b")), "cd -- '/home/a b'");
        assert_eq!(cd_line(ShellFamily::Other, Path::new("/home/it's")), r"cd -- '/home/it'\''s'");
        assert_eq!(cd_line(ShellFamily::Other, Path::new("/srv/ünïcode")), "cd -- '/srv/ünïcode'");
    }

    fn named(n: Named, m: M) -> Option<Vec<u8>> {
        key_bytes(&Key::Named(n), m, None, false)
    }

    fn ch(c: &str, m: M, text: Option<&str>) -> Option<Vec<u8>> {
        key_bytes(&Key::Character(c.into()), m, text, false)
    }

    #[test]
    fn key_tip_lists_bound_keys() {
        let k = |s: &str| Some(s.to_owned());
        let same = [k("Alt+Shift+Left"), k("Alt+Shift+Right"), k("Alt+Shift+Up"), k("Alt+Shift+Down")];
        assert_eq!(arrow_keys(same), ["Alt+Shift+arrows"]);
        assert_eq!(arrow_keys([k("Ctrl+Left"), None, k("Alt+Up"), None]), ["Ctrl+Left", "Alt+Up"]);
        let keymap = keymap::Keymap::new(&Default::default()).unwrap();
        let bindings = keymap.bindings();
        let key = |cmd| keymap::Keymap::keys_for(&bindings, cmd).first().map(|k| k.to_string());
        let tip = term_key_tip(&key);
        let find = |action: &str| tip.iter().find(|h| h.action == action).map(|h| h.keys.clone());
        assert_eq!(find("move the pane (swap, or to that edge)").unwrap(), ["Ctrl+Alt+Shift+arrows"]);
        assert_eq!(find("find text in the scrollback").unwrap(), ["Ctrl+Shift+F"]);
        assert!(find("back to the panels").is_some());
    }

    #[test]
    fn scrollback_search() {
        assert_eq!(regex_escape("a.b*(c)"), "a\\.b\\*\\(c\\)");
        // 30 lines on a 5-line grid: most are in the history.
        let text: String = (0..30).map(|i| format!("line {i} x.y\r\n")).collect();
        let mut term = small_term(20, 5, &text);
        let found = |term: &Term<Proxy>| {
            let r = term.selection.as_ref().and_then(|s| s.to_range(term)).unwrap();
            (r.start.line.0, r.start.column.0, r.end.column.0)
        };
        // The newest match first; the last line written is the empty prompt line.
        assert!(search(&mut term, "x.y", None));
        let newest = found(&term);
        assert_eq!((newest.1, newest.2), (8, 10));
        // Older goes up a line, into the history, and scrolls there.
        assert!(search(&mut term, "x.y", Some(true)));
        assert_eq!(found(&term).0, newest.0 - 1);
        // Case-insensitive for lower-case text; refining keeps the match.
        term.selection = None;
        assert!(search(&mut term, "line 1", None));
        let (line, col, _) = found(&term);
        assert_eq!(col, 0);
        assert!(search(&mut term, "line 1", Some(true)));
        assert!(found(&term).0 < line);
        assert!(search(&mut term, "line 1", Some(false)));
        assert_eq!(found(&term).0, line);
        assert!(term.grid().display_offset() > 0);
        // A literal dot: "x.y" matches, "xzy" doesn't; capitals make it case-sensitive.
        assert!(!search(&mut term, "xzy", None));
        assert!(!search(&mut term, "X.Y", None));
        assert!(search(&mut term, "x.y", None));
    }

    fn small_term(cols: usize, lines: usize, input: &str) -> Term<Proxy> {
        let (tx, _rx) = std_mpsc::channel();
        let proxy = Proxy { tx, wakeup: Arc::new(AtomicBool::new(false)) };
        let mut term = Term::new(TermConfig::default(), &TermSize::new(cols, lines), proxy);
        let mut parser: alacritty_terminal::vte::ansi::Processor = Default::default();
        parser.advance(&mut term, input.as_bytes());
        term
    }

    #[test]
    fn split_tabs_track_focus_and_zoom() {
        let mut tab = TermTab::new(3);
        assert_eq!((tab.ids(), tab.focused()), (vec![3], 3));
        let (pane, _) = tab.panes.split(pane_grid::Axis::Vertical, tab.focus, 8).unwrap();
        tab.focus = pane;
        assert_eq!((tab.ids(), tab.focused(), tab.drawn()), (vec![3, 8], 8, vec![3, 8]));
        assert_eq!(tab.panes.adjacent(tab.focus, pane_grid::Direction::Left).and_then(|p| tab.panes.get(p)), Some(&3));
        tab.panes.maximize(tab.focus);
        assert_eq!(tab.drawn(), vec![8]);
        let (_, sibling) = tab.panes.close(pane).unwrap();
        assert_eq!((tab.panes.get(sibling), tab.drawn()), (Some(&3), vec![3]));
        assert_eq!(tab.pane(8), None);
    }

    #[test]
    fn split_panes_move() {
        use pane_grid::{Axis, Direction, Node};
        let at = |tab: &TermTab, d| tab.panes.adjacent(tab.focus, d).and_then(|p| tab.panes.get(p)).copied();
        let mut tab = TermTab::new(3);
        assert!(!tab.move_focused(Direction::Left));
        // 3 | 8, focus on 8.
        let (pane, _) = tab.panes.split(Axis::Vertical, tab.focus, 8).unwrap();
        tab.focus = pane;
        // Swap with the left neighbour: 8 | 3, focus stays on 8.
        assert!(tab.move_focused(Direction::Left));
        assert_eq!((tab.focused(), at(&tab, Direction::Right)), (8, Some(3)));
        // Already alone on the left edge: nothing to do.
        assert!(!tab.move_focused(Direction::Left));
        // Nothing below: to the bottom edge, 3 over 8.
        assert!(tab.move_focused(Direction::Down));
        assert_eq!((tab.focused(), at(&tab, Direction::Up)), (8, Some(3)));
        assert!(matches!(tab.panes.layout(), Node::Split { axis: Axis::Horizontal, .. }));
        assert!(!tab.move_focused(Direction::Down));
        // Back up: 8 over 3, then to the right edge: 3 | 8.
        assert!(tab.move_focused(Direction::Up));
        assert_eq!(at(&tab, Direction::Down), Some(3));
        assert!(tab.move_focused(Direction::Right));
        assert_eq!((tab.focused(), at(&tab, Direction::Left)), (8, Some(3)));
        assert_eq!(tab.ids(), vec![3, 8]);
    }

    #[test]
    fn ctrl_tab_cycles_terminals_only() {
        assert_eq!(next_terminal(&[5], 5, 1), None);
        assert_eq!(next_terminal(&[], 5, 1), None);
        assert_eq!(next_terminal(&[5, 7, 9], 5, 1), Some(7));
        assert_eq!(next_terminal(&[5, 7, 9], 9, 1), Some(5));
        assert_eq!(next_terminal(&[5, 7, 9], 5, -1), Some(9));
        assert_eq!(next_terminal(&[5, 7, 9], 7, -1), Some(5));
    }

    #[test]
    fn paste_without_bracketed_mode() {
        assert_eq!(paste_bytes("a\r\nb\nc\rd", false), b"a\rb\rc\rd");
        assert_eq!(paste_bytes("x\x1by", false), b"x\x1by");
    }

    #[test]
    fn dropped_paths_are_quoted_when_needed() {
        let paths = [PathBuf::from(r"C:\img\shot.png"), PathBuf::from(r"C:\My Files\a b.txt"), PathBuf::from(r"D:\x&y")];
        assert_eq!(drop_text(&paths), r#"C:\img\shot.png "C:\My Files\a b.txt" "D:\x&y""#);
        assert_eq!(drop_text(&[]), "");
    }

    #[test]
    fn paste_in_bracketed_mode() {
        assert_eq!(paste_bytes("ls\r\npwd", true), b"\x1b[200~ls\rpwd\x1b[201~");
        // An ESC can't end the bracket early.
        assert_eq!(paste_bytes("a\x1b[201~b", true), b"\x1b[200~a[201~b\x1b[201~");
    }

    #[test]
    fn minimized_window_doesnt_resize_the_grid() {
        // A minimized window lays the grid out at 0x0: no resize is sent.
        let m = Metrics::new(Font::MONOSPACE, 14.0);
        assert!(!m.fits_grid(Size::ZERO));
        assert!(!m.fits_grid(Size::new(800.0, 0.0)));
        assert!(!m.fits_grid(Size::new(0.0, 600.0)));
        assert!(m.fits_grid(Size::new(800.0, 600.0)));
        // The smallest area that fits gives the smallest grid, 2x1.
        let side = 2.0 * PAD + crate::scrollbar::WIDTH;
        let min = Size::new(side + 2.0 * m.cell_w + 0.5, 2.0 * PAD + m.cell_h + 0.5);
        assert!(m.fits_grid(min));
        assert_eq!(m.grid_size(min), (2, 1));
    }

    #[test]
    fn wheel_in_full_screen_programs_sends_arrows() {
        assert_eq!(wheel_arrows(false, 3), b"\x1b[A\x1b[A\x1b[A");
        assert_eq!(wheel_arrows(true, -2), b"\x1bOB\x1bOB");
    }

    #[test]
    fn wheel_reports_for_mouse_tracking_programs() {
        let sgr = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
        let none = M::empty();
        assert_eq!(wheel_reports(sgr, 2, 4, 9, none), b"\x1b[<64;10;5M\x1b[<64;10;5M");
        assert_eq!(wheel_reports(sgr, -1, 0, 0, none), b"\x1b[<65;1;1M");
        assert_eq!(wheel_reports(sgr, 0, 0, 0, none), b"");
        assert_eq!(wheel_reports(sgr, 1, 0, 0, M::CTRL), b"\x1b[<80;1;1M");
        let x10 = TermMode::MOUSE_DRAG;
        assert_eq!(wheel_reports(x10, 1, 0, 300, none), [0x1b, b'[', b'M', 96, 255, 33]);
    }

    #[test]
    fn mouse_reports_sgr_and_x10() {
        let none = M::empty();
        let sgr = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
        // Press and release, left/middle/right; columns then rows, from 1.
        assert_eq!(mouse_report(sgr, 0, true, 4, 9, none), b"\x1b[<0;10;5M");
        assert_eq!(mouse_report(sgr, 0, false, 4, 9, none), b"\x1b[<0;10;5m");
        assert_eq!(mouse_report(sgr, 1, true, 0, 0, none), b"\x1b[<1;1;1M");
        assert_eq!(mouse_report(sgr, 2, false, 0, 0, none), b"\x1b[<2;1;1m");
        // Drag (+32), a move with no button (35), modifiers.
        assert_eq!(mouse_report(sgr, 32, true, 1, 2, none), b"\x1b[<32;3;2M");
        assert_eq!(mouse_report(sgr, 35, true, 1, 2, none), b"\x1b[<35;3;2M");
        assert_eq!(mouse_report(sgr, 0, true, 0, 0, M::SHIFT), b"\x1b[<4;1;1M");
        assert_eq!(mouse_report(sgr, 0, true, 0, 0, M::ALT | M::CTRL), b"\x1b[<24;1;1M");
        // SGR doesn't clamp.
        assert_eq!(mouse_report(sgr, 0, true, 0, 499, none), b"\x1b[<0;500;1M");
        // X10: 32 + button, 32 + 1 + cell; a release is button 3.
        let x10 = TermMode::MOUSE_REPORT_CLICK;
        assert_eq!(mouse_report(x10, 0, true, 4, 9, none), [0x1b, b'[', b'M', 32, 42, 37]);
        assert_eq!(mouse_report(x10, 2, false, 4, 9, none), [0x1b, b'[', b'M', 35, 42, 37]);
        assert_eq!(mouse_report(x10, 32, true, 0, 0, M::CTRL), [0x1b, b'[', b'M', 80, 33, 33]);
        assert_eq!(mouse_report(x10, 0, true, 300, 300, none), [0x1b, b'[', b'M', 32, 255, 255]);
        // UTF-8 (1005): cells past 94 as two-byte characters (300 -> U+014D).
        let utf8 = TermMode::MOUSE_REPORT_CLICK | TermMode::UTF8_MOUSE;
        assert_eq!(mouse_report(utf8, 0, true, 0, 300, none), [0x1b, b'[', b'M', 32, 0xc5, 0x8d, 33]);
    }

    #[test]
    fn shift_keeps_the_mouse_ours_while_a_program_tracks_it() {
        for tracking in [TermMode::MOUSE_REPORT_CLICK, TermMode::MOUSE_DRAG, TermMode::MOUSE_MOTION] {
            let mode = tracking | TermMode::SGR_MOUSE | TermMode::ALT_SCREEN;
            assert!(reports_mouse(mode, M::empty()));
            assert!(reports_mouse(mode, M::CTRL | M::ALT));
            assert!(!reports_mouse(mode, M::SHIFT));
        }
        // No tracking: always ours.
        let plain = TermMode::SGR_MOUSE | TermMode::ALT_SCREEN;
        assert!(!reports_mouse(plain, M::empty()));
        assert!(!reports_mouse(TermMode::empty(), M::empty()));
    }

    #[test]
    fn selection_text_and_cells() {
        let mut term = small_term(20, 3, "hello world\r\nsecond line");
        let at = |line, col| GridPoint::new(Line(line), GridColumn(col));
        let mut selection = Selection::new(SelectionType::Simple, at(0, 6), Side::Left);
        selection.update(at(0, 10), Side::Right);
        term.selection = Some(selection);
        assert_eq!(term.selection_to_string().as_deref(), Some("world"));
        let range = term.selection.as_ref().and_then(|s| s.to_range(&term)).unwrap();
        assert_eq!(selection_cells(&range, 0, 20, 3), vec![(0, 6, 5)]);
        // A word (double-click) and a line (triple-click).
        term.selection = Some(Selection::new(SelectionType::Semantic, at(0, 7), Side::Left));
        assert_eq!(term.selection_to_string().as_deref(), Some("world"));
        term.selection = Some(Selection::new(SelectionType::Lines, at(1, 3), Side::Left));
        assert_eq!(term.selection_to_string().as_deref(), Some("second line\n"));
        // A click without a drag selects nothing.
        let click = Selection::new(SelectionType::Simple, at(0, 2), Side::Left);
        assert!(click.is_empty());
    }

    #[test]
    fn copy_joins_lines_filled_to_the_edge() {
        let at = |line, col| GridPoint::new(Line(line), GridColumn(col));
        let select = |term: &mut Term<Proxy>, from: (i32, usize), to: (i32, usize)| {
            let mut selection = Selection::new(SelectionType::Simple, at(from.0, from.1), Side::Left);
            selection.update(at(to.0, to.1), Side::Right);
            term.selection = Some(selection);
            selection_text(term).unwrap()
        };
        // A hard break after a full line (as ConPTY sends a soft wrap) joins;
        // a short line keeps its break, without its trailing spaces.
        let mut term = small_term(10, 4, "C:\\Users\\a\r\nb\\c   \r\nnext");
        assert_eq!(select(&mut term, (0, 0), (2, 3)), "C:\\Users\\ab\\c\nnext");
        // A real soft wrap joins too (alacritty marks it).
        let mut term = small_term(5, 3, "abcdefgh");
        assert_eq!(select(&mut term, (0, 0), (1, 4)), "abcdefgh");
        // A rule across the window ends its line.
        let mut term = small_term(4, 3, "\u{2500}\u{2500}\u{2500}\u{2500}\r\nx");
        assert_eq!(select(&mut term, (0, 0), (1, 0)), "\u{2500}\u{2500}\u{2500}\u{2500}\nx");
        // A whole-line selection keeps its final break.
        let mut term = small_term(10, 3, "one\r\ntwo");
        term.selection = Some(Selection::new(SelectionType::Lines, at(1, 0), Side::Left));
        assert_eq!(selection_text(&term).as_deref(), Some("two\n"));
    }

    #[test]
    fn copy_as_one_line_drops_breaks_and_indentation() {
        assert_eq!(join_lines("C:\\Users\\a\\AppData\\  \n  Local\\Temp\n"), "C:\\Users\\a\\AppData\\Local\\Temp");
        assert_eq!(join_lines("  cargo build\r\n    --release"), "cargo build--release");
        assert_eq!(join_lines("one"), "one");
        let mut term = small_term(12, 3, "path: C:\\a\\\r\n  b\\c.txt");
        let mut selection = Selection::new(SelectionType::Simple, GridPoint::new(Line(0), GridColumn(6)), Side::Left);
        selection.update(GridPoint::new(Line(1), GridColumn(8)), Side::Right);
        term.selection = Some(selection);
        assert_eq!(join_lines(&selection_text(&term).unwrap()), "C:\\a\\b\\c.txt");
    }

    #[test]
    fn styles_keep_the_cell_grid() {
        // Whatever face each style ends up with, it has the regular advance
        // and baseline (else bold/italic text drifts off the cells). The
        // bundled font has real bold and italic faces.
        load_fonts();
        for base in [Font::MONOSPACE, BUNDLED_FONT] {
            let m = Metrics::new(base, 14.0);
            let regular = measure(base, 14.0, 18.0);
            for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
                let (font, synthetic) = m.style_font(bold, italic);
                let (w, baseline) = measure(font, 14.0, 18.0);
                assert!((w - regular.0).abs() < 0.05, "{bold} {italic}: {w} vs {}", regular.0);
                assert!((baseline - regular.1).abs() < 0.5, "{bold} {italic}: {baseline} vs {}", regular.1);
                assert!(!synthetic || bold);
                if base == BUNDLED_FONT {
                    assert!(!synthetic, "{bold} {italic}: synthetic bold");
                    assert_eq!((font.weight == Weight::Bold, font.style == FontStyle::Italic), (bold, italic));
                }
            }
            assert!((m.cell_w - regular.0).abs() < 0.001);
            assert_eq!(m.cell_h, 18.0);
        }
    }

    #[test]
    fn bundled_faces_are_the_ones_drawn() {
        // Each style of the bundled font shapes with its own face, not with
        // an installed Cascadia Mono or a fallback.
        use iced::advanced::graphics::text::cosmic_text::fontdb::Source;
        use iced::advanced::graphics::text::{font_system, Paragraph};
        use iced::advanced::text::Paragraph as _;
        load_fonts();
        let faces = [
            ("CascadiaMono-Regular", false, false),
            ("CascadiaMono-Bold", true, false),
            ("CascadiaMono-Italic", false, true),
            ("CascadiaMono-BoldItalic", true, true),
        ];
        for (name, bold, italic) in faces {
            let font = Font {
                weight: if bold { Weight::Bold } else { Weight::Normal },
                style: if italic { FontStyle::Italic } else { FontStyle::Normal },
                ..BUNDLED_FONT
            };
            let p = Paragraph::with_text(iced::advanced::Text {
                content: "0",
                bounds: Size::INFINITE,
                size: Pixels(14.0),
                line_height: LineHeight::Absolute(Pixels(18.0)),
                font,
                align_x: iced::advanced::text::Alignment::Left,
                align_y: alignment::Vertical::Top,
                shaping: Shaping::Basic,
                wrapping: Wrapping::None,
            });
            let id = p.buffer().layout_runs().next().and_then(|run| run.glyphs.first()).map(|g| g.font_id).unwrap();
            let mut fs = font_system().write().unwrap();
            let face = fs.raw().db().face(id).unwrap();
            assert_eq!(face.post_script_name, name);
            assert!(matches!(face.source, Source::Binary(_)), "{name}");
        }
    }

    #[test]
    fn links_from_osc8_and_text() {
        let pal = Palette::new(Color::BLACK, Color::WHITE);
        let term = small_term(20, 3, "\x1b]8;;https://x.y\x1b\\text\x1b]8;;\x1b\\ C:\\a.rs:3\r\nftp://no \x1b]8;;javascript:x\x1b\\js\x1b]8;;\x1b\\");
        let frame = Frame::build(&term, &pal);
        let url = LinkTarget::Url("https://x.y".to_owned());
        let path = LinkTarget::Path { path: PathBuf::from(r"C:\a.rs"), line: Some(3) };
        assert_eq!(frame.links, [Link { target: url, spans: vec![(0, 0, 4)] }, Link { target: path, spans: vec![(0, 5, 9)] }]);
        assert!(frame.link_at(0, 3).is_some() && frame.link_at(0, 4).is_none() && frame.link_at(1, 9).is_none());
        // A path that runs to the edge goes on in the next line.
        let term = small_term(10, 3, "> C:\\Users\\me\\x.txt is it");
        let frame = Frame::build(&term, &pal);
        let path = LinkTarget::Path { path: PathBuf::from(r"C:\Users\me\x.txt"), line: None };
        assert_eq!(frame.links, [Link { target: path, spans: vec![(0, 2, 8), (1, 0, 9)] }]);
    }

    #[test]
    fn bold_is_bright_only_when_asked() {
        // Bold red, bold indexed green, bold bright red, bold RGB, plain red.
        let term = small_term(8, 1, "\x1b[1;31ma\x1b[38;5;2mb\x1b[38;5;9mc\x1b[38;2;1;2;3md\x1b[0;31me");
        let colors = |pal: &Palette| -> Vec<Color> {
            let frame = Frame::build(&term, pal);
            frame.runs.iter().flat_map(|r| r.text.chars().map(move |_| r.color)).collect()
        };
        let pal = Palette::new(Color::BLACK, Color::WHITE);
        let rgb = Color::from_rgb8(1, 2, 3);
        assert_eq!(colors(&pal), [pal.ansi[1], pal.ansi[2], pal.ansi[9], rgb, pal.ansi[1]]);
        let bright = Palette { bold_bright: true, ..pal };
        assert_eq!(colors(&bright), [pal.ansi[9], pal.ansi[10], pal.ansi[9], rgb, pal.ansi[1]]);
        assert_eq!(bold_color(AnsiColor::Named(NamedColor::Foreground)), AnsiColor::Named(NamedColor::Foreground));
        assert_eq!(bold_color(AnsiColor::Named(NamedColor::White)), AnsiColor::Named(NamedColor::BrightWhite));
        assert_eq!(bold_color(AnsiColor::Indexed(7)), AnsiColor::Indexed(15));
        assert_eq!(bold_color(AnsiColor::Indexed(8)), AnsiColor::Indexed(8));
    }

    #[test]
    fn metrics_follow_the_font_size() {
        assert_eq!(line_height(14.0), 18.0);
        assert_eq!(line_height(8.0), 10.0);
        assert_eq!(line_height(20.0), 26.0);
        assert_eq!(line_height(32.0), 41.0);
        let area = Size::new(1000.0, 600.0);
        let mut last = (usize::MAX, usize::MAX);
        for size in [8.0, 12.0, 14.0, 20.0, 32.0] {
            let m = Metrics::new(Font::MONOSPACE, size);
            assert_eq!(m.cell_h, line_height(size));
            // About 0.55 em wide, whatever the monospace font is.
            assert!(m.cell_w > size * 0.4 && m.cell_w < size * 0.7, "{size}: {}", m.cell_w);
            let (cols, lines) = m.grid_size(area);
            assert_eq!(lines, ((600.0 - 2.0 * PAD) / m.cell_h).floor() as usize, "{size}");
            assert!(cols < last.0 && lines < last.1, "{size}: {cols}x{lines} after {last:?}");
            last = (cols, lines);
            let ws = m.window_size(cols, lines);
            assert_eq!((ws.num_cols as usize, ws.num_lines as usize, ws.cell_height), (cols, lines, m.cell_h as u16));
        }
    }

    #[test]
    fn zoom_steps_stay_in_range() {
        assert_eq!(zoom_after(14, 0, Some(1)), 1);
        assert_eq!(zoom_after(14, 3, Some(-1)), 2);
        assert_eq!(zoom_after(14, 5, None), 0);
        assert_eq!(zoomed_size(14, 4), 18);
        // At the ends of 8..=32 a step does nothing.
        assert_eq!(zoom_after(14, 18, Some(1)), 18);
        assert_eq!(zoom_after(14, -6, Some(-1)), -6);
        // A zoom beyond the range (the setting changed since) comes back in one step.
        assert_eq!(zoomed_size(30, 10), 32);
        assert_eq!(zoom_after(30, 10, Some(-1)), 1);
        assert_eq!(zoomed_size(14, i32::MAX), 32);
        assert_eq!(zoomed_size(14, i32::MIN), 8);
    }

    #[test]
    fn font_names_are_kept_once() {
        assert_eq!(font_named(""), BUNDLED_FONT);
        assert_eq!(font_named("  "), BUNDLED_FONT);
        let a = font_named(" Cascadia Mono ");
        assert_eq!(a, Font::with_name("Cascadia Mono"));
        let (iced::font::Family::Name(x), iced::font::Family::Name(y)) = (a.family, font_named("Cascadia Mono").family)
        else {
            panic!("not named")
        };
        assert!(std::ptr::eq(x, y));
    }

    #[test]
    fn underline_style_and_colour_split_runs() {
        let pal = Palette::new(Color::BLACK, Color::WHITE);
        let term = small_term(10, 2, "\x1b[4:3mx\x1b[58:2::255:0:0my\x1b[24mz\x1b[4:2mw\x1b[4:4m\x1b[59mv");
        let frame = Frame::build(&term, &pal);
        let red = Color::from_rgb8(255, 0, 0);
        let got: Vec<_> = frame.runs.iter().map(|r| (r.text.as_str(), r.underline)).collect();
        assert_eq!(
            got,
            vec![
                ("x", Some((Underline::Curly, Color::WHITE))),
                ("y", Some((Underline::Curly, red))),
                ("z", None),
                // Colour stays until SGR 59.
                ("w", Some((Underline::Double, red))),
                ("v", Some((Underline::Dotted, Color::WHITE))),
            ]
        );
    }

    #[test]
    fn underline_patterns_sit_on_whole_pixels() {
        let rects = |k, x0, x1| underline_rects(k, x0, x1, 4.0, 10.0, 18.0, 1.0);
        let single = rects(Underline::Single, 4.0, 13.0);
        assert_eq!(single, vec![Rectangle { x: 4.0, y: 26.0, width: 9.0, height: 1.0 }]);
        let double = rects(Underline::Double, 4.0, 13.0);
        assert_eq!((double[0].y, double[1].y), (24.0, 26.0));
        // Dots every 2 px, dashes 2 on and 2 off, from the grid's origin.
        let dots: Vec<f32> = rects(Underline::Dotted, 4.0, 13.0).iter().map(|r| r.x).collect();
        assert_eq!(dots, vec![4.0, 6.0, 8.0, 10.0, 12.0]);
        let dashes: Vec<(f32, f32)> = rects(Underline::Dashed, 4.0, 13.0).iter().map(|r| (r.x, r.width)).collect();
        assert_eq!(dashes, vec![(4.0, 1.0), (5.0, 1.0), (8.0, 1.0), (9.0, 1.0), (12.0, 1.0)]);
        // A run starting later continues the pattern.
        let later: Vec<f32> = rects(Underline::Dotted, 7.0, 13.0).iter().map(|r| r.x).collect();
        assert_eq!(later, vec![8.0, 10.0, 12.0]);
        // The wave stays inside the cell.
        let wave = rects(Underline::Curly, 4.0, 13.0);
        assert_eq!(wave.len(), 9);
        assert!(wave.iter().all(|r| r.y >= 10.0 && r.y + r.height <= 28.0 && r.height == 1.0));
        assert_eq!(wave.iter().map(|r| r.y).fold(f32::MAX, f32::min), 24.0);
    }

    #[test]
    fn blocks_and_lines_are_shapes_not_text() {
        let term = small_term(10, 2, "ab\u{2588}\u{2588}c\u{2502}\u{2504}");
        let frame = Frame::build(&term, &Palette::new(Color::BLACK, Color::WHITE));
        let shapes: Vec<_> = frame.shapes.iter().map(|&(l, c, ch, _)| (l, c, ch)).collect();
        assert_eq!(shapes, vec![(0, 2, '\u{2588}'), (0, 3, '\u{2588}'), (0, 5, '\u{2502}')]);
        // Dashed lines stay text.
        let runs: Vec<_> = frame.runs.iter().map(|r| (r.col, r.text.as_str())).collect();
        assert_eq!(runs, vec![(0, "ab"), (4, "c"), (6, "\u{2504}")]);
    }

    #[test]
    fn multi_line_selection_cells() {
        let range = SelectionRange::new(GridPoint::new(Line(0), GridColumn(5)), GridPoint::new(Line(2), GridColumn(3)), false);
        assert_eq!(selection_cells(&range, 0, 10, 4), vec![(0, 5, 5), (1, 0, 10), (2, 0, 4)]);
        // Scrolled back by one line, everything moves down.
        assert_eq!(selection_cells(&range, 1, 10, 4), vec![(1, 5, 5), (2, 0, 10), (3, 0, 4)]);
    }

    #[test]
    fn bracketed_paste_mode_is_tracked() {
        let mut term = small_term(10, 2, "");
        assert!(!term.mode().contains(TermMode::BRACKETED_PASTE));
        let mut parser: alacritty_terminal::vte::ansi::Processor = Default::default();
        parser.advance(&mut term, b"\x1b[?2004h");
        assert!(term.mode().contains(TermMode::BRACKETED_PASTE));
    }

    #[test]
    fn closing_asks_only_while_a_program_runs() {
        assert!(!close_needs_confirm(None));
        assert!(close_needs_confirm(Some("ping")));
        assert_eq!(quit_question(0), None);
        assert_eq!(quit_question(1).as_deref(), Some("1 terminal is still running. Quit anyway?"));
        assert_eq!(quit_question(3).as_deref(), Some("3 terminals are still running. Quit anyway?"));
    }

    #[test]
    fn cells_under_the_mouse() {
        let m = Metrics::new(Font::MONOSPACE, 14.0);
        let at = |x: f32, y: f32| m.cell_at(Point::new(PAD + x * m.cell_w, PAD + y * m.cell_h), 10, 5);
        assert_eq!(at(0.2, 0.5), (0, 0, false));
        assert_eq!(at(3.7, 2.5), (2, 3, true));
        // Outside: the nearest cell.
        assert_eq!(at(-4.0, -2.0), (0, 0, false));
        assert_eq!(at(40.0, 40.0), (4, 9, true));
    }

    #[test]
    fn tabs_cycle_around() {
        assert_eq!(cycle(0, 3, 1), 1);
        assert_eq!(cycle(2, 3, 1), 0);
        assert_eq!(cycle(0, 3, -1), 2);
        assert_eq!(cycle(1, 3, -1), 0);
        assert_eq!(cycle(0, 1, 1), 0);
        assert_eq!(cycle(0, 0, -1), 0);
    }

    #[test]
    fn closing_falls_back_to_the_tab_before() {
        assert_eq!(fallback_after_close(&[4, 7, 9], 9), Some(7));
        assert_eq!(fallback_after_close(&[4, 7, 9], 7), Some(4));
        assert_eq!(fallback_after_close(&[4, 7, 9], 4), Some(7));
        assert_eq!(fallback_after_close(&[4], 4), None);
        assert_eq!(fallback_after_close(&[4], 5), None);
    }

    #[test]
    fn named_keys() {
        let none = M::empty();
        assert_eq!(named(Named::Enter, none).unwrap(), b"\r");
        assert_eq!(named(Named::Escape, none).unwrap(), b"\x1b");
        assert_eq!(named(Named::Tab, none).unwrap(), b"\t");
        assert_eq!(named(Named::Tab, M::SHIFT).unwrap(), b"\x1b[Z");
        assert_eq!(named(Named::Backspace, none).unwrap(), b"\x7f");
        assert_eq!(named(Named::Backspace, M::CTRL).unwrap(), b"\x08");
        assert_eq!(named(Named::Backspace, M::ALT).unwrap(), b"\x1b\x7f");
        assert_eq!(named(Named::ArrowUp, none).unwrap(), b"\x1b[A");
        assert_eq!(named(Named::ArrowLeft, M::CTRL).unwrap(), b"\x1b[1;5D");
        assert_eq!(named(Named::End, M::SHIFT).unwrap(), b"\x1b[1;2F");
        assert_eq!(key_bytes(&Key::Named(Named::ArrowUp), none, None, true).unwrap(), b"\x1bOA");
        assert_eq!(key_bytes(&Key::Named(Named::Home), none, None, true).unwrap(), b"\x1bOH");
        // Modifiers win over application cursor mode.
        assert_eq!(key_bytes(&Key::Named(Named::ArrowUp), M::ALT, None, true).unwrap(), b"\x1b[1;3A");
        assert_eq!(named(Named::Delete, none).unwrap(), b"\x1b[3~");
        assert_eq!(named(Named::Insert, none).unwrap(), b"\x1b[2~");
        assert_eq!(named(Named::PageDown, M::CTRL).unwrap(), b"\x1b[6;5~");
        assert_eq!(named(Named::F1, none).unwrap(), b"\x1bOP");
        assert_eq!(named(Named::F4, M::SHIFT).unwrap(), b"\x1b[1;2S");
        assert_eq!(named(Named::F5, none).unwrap(), b"\x1b[15~");
        assert_eq!(named(Named::F9, none).unwrap(), b"\x1b[20~");
        assert_eq!(named(Named::F12, M::CTRL | M::SHIFT).unwrap(), b"\x1b[24;6~");
        assert_eq!(named(Named::Space, M::CTRL).unwrap(), b"\0");
        assert_eq!(named(Named::Shift, none), None);
    }

    #[test]
    fn character_keys() {
        let none = M::empty();
        assert_eq!(ch("a", none, Some("a")).unwrap(), b"a");
        assert_eq!(ch("A", M::SHIFT, Some("A")).unwrap(), b"A");
        assert_eq!(ch("č", none, Some("č")).unwrap(), "č".as_bytes());
        assert_eq!(ch("c", M::CTRL, None).unwrap(), b"\x03");
        assert_eq!(ch("c", M::CTRL, Some("\u{3}")).unwrap(), b"\x03");
        assert_eq!(ch("C", M::CTRL | M::SHIFT, None).unwrap(), b"\x03");
        assert_eq!(ch("z", M::CTRL, None).unwrap(), b"\x1a");
        assert_eq!(ch("[", M::CTRL, None).unwrap(), b"\x1b");
        assert_eq!(ch("x", M::ALT, Some("x")).unwrap(), b"\x1bx");
        assert_eq!(ch("x", M::CTRL | M::ALT, None).unwrap(), b"\x1b\x18");
        // AltGr (Ctrl+Alt) types `@` on many layouts.
        assert_eq!(ch("v", M::CTRL | M::ALT, Some("@")).unwrap(), b"@");
    }

    #[test]
    fn terminal_colors_config() {
        let map = |pairs: &[(&str, &str)]| -> std::collections::BTreeMap<String, String> {
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
        };
        let rgb8 = |c: Color| c.into_rgba8();
        let o = theme::term_colors(&map(&[("Red", "#102030"), ("background", "#ffffff"), ("cursor", "00ff00")])).unwrap();
        let pal = Palette::new(Color::BLACK, Color::WHITE).with(&o);
        assert_eq!(rgb8(pal.color(1)), [0x10, 0x20, 0x30, 0xff]);
        // A light background picks the light set for the others.
        assert_eq!(rgb8(pal.color(2)), [0x50, 0xa1, 0x4f, 0xff]);
        assert_eq!(rgb8(pal.bg), [0xff, 0xff, 0xff, 0xff]);
        assert_eq!(rgb8(pal.cursor), [0, 0xff, 0, 0xff]);
        assert_eq!(pal.fg, Color::WHITE);
        // A theme's own set is kept under overrides that don't flip dark / light.
        let gruvbox = theme::preset("gruvbox").unwrap();
        let themed = Palette { ansi: gruvbox.ansi.map(hex), ..Palette::new(gruvbox.colors.panel, gruvbox.colors.text) };
        let o = theme::term_colors(&map(&[("background", "#101010"), ("blue", "#0000ff")])).unwrap();
        let pal = themed.with(&o);
        assert_eq!(rgb8(pal.color(1)), [0xcc, 0x24, 0x1d, 0xff]);
        assert_eq!(rgb8(pal.color(4)), [0, 0, 0xff, 0xff]);
        assert!(theme::PRESETS.iter().all(|p| p.ansi[0] != p.ansi[15]));
        // Nothing set: the defaults.
        let plain = Palette::new(Color::BLACK, Color::WHITE).with(&[None; 19]);
        assert_eq!(rgb8(plain.color(1)), [0xc5, 0x0f, 0x1f, 0xff]);
        assert!(theme::term_colors(&map(&[("pink", "#000000")])).unwrap_err().contains("pink"));
        assert!(theme::term_colors(&map(&[("red", "red")])).unwrap_err().contains("red"));
    }

    #[test]
    fn colours() {
        let pal = Palette::new(Color::BLACK, Color::WHITE);
        let rgb8 = |c: Color| c.into_rgba8();
        assert_eq!(rgb8(pal.color(1)), [0xc5, 0x0f, 0x1f, 0xff]);
        assert_eq!(rgb8(pal.color(16)), [0, 0, 0, 0xff]);
        assert_eq!(rgb8(pal.color(196)), [0xff, 0, 0, 0xff]);
        assert_eq!(rgb8(pal.color(208)), [0xff, 0x87, 0, 0xff]);
        assert_eq!(rgb8(pal.color(231)), [0xff, 0xff, 0xff, 0xff]);
        assert_eq!(rgb8(pal.color(232)), [8, 8, 8, 0xff]);
        assert_eq!(rgb8(pal.color(255)), [238, 238, 238, 0xff]);
        assert_eq!(pal.color(NamedColor::Foreground as usize), Color::WHITE);
        assert_eq!(pal.color(NamedColor::Background as usize), Color::BLACK);
        let overrides = TermColors::default();
        assert_eq!(pal.resolve(AnsiColor::Named(NamedColor::Red), &overrides), pal.color(1));
        assert_eq!(pal.resolve(AnsiColor::Indexed(9), &overrides), pal.color(9));
        let spec = AnsiColor::Spec(Rgb { r: 1, g: 2, b: 3 });
        assert_eq!(rgb8(pal.resolve(spec, &overrides)), [1, 2, 3, 0xff]);
        let mut overrides = TermColors::default();
        overrides[1] = Some(Rgb { r: 9, g: 9, b: 9 });
        assert_eq!(rgb8(pal.resolve(AnsiColor::Named(NamedColor::Red), &overrides)), [9, 9, 9, 0xff]);
        // A light background gets the light set.
        let light = Palette::new(Color::WHITE, Color::BLACK);
        assert_eq!(rgb8(light.color(0)), [0x38, 0x3a, 0x42, 0xff]);
    }

    #[test]
    fn tab_labels() {
        let docs = Path::new(r"C:\Users\me\Documents");
        assert_eq!(term_label(docs, None, 18), "Documents");
        assert_eq!(term_label(docs, Some("ping"), 18), "Documents \u{b7} ping");
        assert_eq!(term_label(Path::new(r"C:\"), None, 18), r"C:\");
        // The folder is cut first, the program keeps its name.
        let long = Path::new(r"C:\Projects\A very long folder name");
        assert_eq!(term_label(long, None, 18), "A very long folde\u{2026}");
        assert_eq!(term_label(long, Some("vim"), 18), "A very long\u{2026} \u{b7} vim");
        let label = term_label(long, Some("a-very-long-program-name"), 18);
        assert_eq!(label, "A ver\u{2026} \u{b7} a-very-l\u{2026}");
        assert!(label.chars().count() <= 18);
        assert_eq!(cut("abc", 3), "abc");
        assert_eq!(cut("abcd", 3), "ab\u{2026}");
    }

    #[test]
    fn titles_that_are_exe_paths_are_ignored() {
        assert!(!meaningful_title(r"C:\WINDOWS\System32\WindowsPowerShell\v1.0\powershell.exe"));
        assert!(!meaningful_title(r"C:\WINDOWS\system32\cmd.exe - ping  -n 5 127.0.0.1"));
        assert!(!meaningful_title(r"Administrator: C:\Program Files\PowerShell\7\pwsh.EXE"));
        assert!(!meaningful_title("  "));
        assert!(meaningful_title(r"notes.txt (C:\Users\me) - VIM"));
    }

    #[test]
    fn switching_tip() {
        let s = |k: &str| Some(k.to_owned());
        assert_eq!(
            switch_tip(s("Ctrl+Shift+Up"), s("Ctrl+Shift+Down"), s("Ctrl+Shift+T")),
            "Ctrl+Shift+Up/Down: switch \u{b7} Ctrl+Shift+T: new"
        );
        assert_eq!(switch_tip(s("Alt+Up"), s("Ctrl+Down"), None), "Alt+Up / Ctrl+Down: switch");
        assert_eq!(switch_tip(None, s("F2"), None), "F2: next");
        assert_eq!(switch_tip(None, None, s("Ctrl+T")), "Tabs: switch \u{b7} Ctrl+T: new");
        assert_eq!(switch_tip(None, None, None), "The tabs at the top switch terminals");
    }

    #[test]
    fn prompts() {
        let p = |s: &str| parse_prompt(s).map(|p| p.display().to_string());
        assert_eq!(p(r"PS C:\Users\me> ").as_deref(), Some(r"C:\Users\me"));
        assert_eq!(p(r"PS C:\Users\me>> ").as_deref(), Some(r"C:\Users\me"));
        assert_eq!(p(r"C:\Users\me>").as_deref(), Some(r"C:\Users\me"));
        assert_eq!(p(r"C:\>").as_deref(), Some(r"C:\"));
        assert_eq!(p(r"PS Microsoft.PowerShell.Core\FileSystem::\\srv\share> ").as_deref(), Some(r"\\srv\share"));
        // Typing after the prompt, other providers, plain output.
        assert_eq!(p(r"PS C:\Users\me> dir"), None);
        assert_eq!(p(r"PS HKLM:\Software> "), None);
        assert_eq!(p("<html>"), None);
        assert_eq!(p(""), None);
    }

    #[test]
    fn shell_command_lines() {
        assert_eq!(shell_command("powershell.exe -NoLogo"), Some(("powershell.exe".into(), vec!["-NoLogo".into()])));
        assert_eq!(shell_command("  cmd.exe  "), Some(("cmd.exe".into(), vec![])));
        assert_eq!(shell_command(""), None);
        let (program, args) = shell_command(r#""C:\Program Files\PowerShell\7\pwsh.exe" -NoLogo -c "a b""#).unwrap();
        let path = r"C:\Program Files\PowerShell\7\pwsh.exe";
        let quoted = if cfg!(windows) { format!("\"{path}\"") } else { path.to_owned() };
        assert_eq!(program, quoted);
        assert_eq!(args, ["-NoLogo", "-c", "a b"]);
    }

    /// A real cmd's folder, from its prompt and from its process, after a
    /// `cd`; and the program it runs.
    #[cfg(windows)]
    #[test]
    fn shell_folder_and_program_are_found() {
        let dir = std::env::temp_dir().join(format!("rc-term-cwd-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let s = TermSession::spawn(2, "cmd.exe /q /k", &dir, &Metrics::new(Font::MONOSPACE, 14.0), 120, 24).unwrap();
        let rx = s.events.lock().unwrap().take().unwrap();
        let same = |a: &Option<PathBuf>, b: &Path| a.as_ref().is_some_and(|a| a.as_os_str().eq_ignore_ascii_case(b));
        let wait = |what: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(15);
            while Instant::now() < end {
                while rx.recv_timeout(Duration::from_millis(50)).is_ok() {
                    s.wakeup.store(false, Ordering::Release);
                }
                if what() {
                    return true;
                }
            }
            false
        };
        let pid = s.pid.expect("shell pid");
        assert!(wait(&|| same(&prompt_dir(&s.term.lock()), &dir)), "{:?}", prompt_dir(&s.term.lock()));
        assert!(same(&rc_platform::process_cwd(pid), &dir), "{:?}", rc_platform::process_cwd(pid));
        s.write(b"cd sub\r".to_vec());
        let sub = dir.join("sub");
        assert!(wait(&|| same(&prompt_dir(&s.term.lock()), &sub)), "{:?}", prompt_dir(&s.term.lock()));
        assert!(same(&rc_platform::process_cwd(pid), &sub));
        assert_eq!(rc_platform::foreground_child(pid), None);
        s.write(b"ping -n 6 127.0.0.1\r".to_vec());
        assert!(wait(&|| rc_platform::foreground_child(pid).is_some_and(|p| p.eq_ignore_ascii_case("ping"))));
        drop(rx);
        drop(s);
        // The shell may still hold the folder for a moment.
        let end = Instant::now() + Duration::from_secs(5);
        while std::fs::remove_dir_all(&dir).is_err() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Runs a real shell in a temporary folder: output reaches the grid, the
    /// frame has the text, and dropping the session ends the shell process.
    #[cfg(windows)]
    #[test]
    fn shell_runs_and_ends_with_the_session() {
        let dir = std::env::temp_dir().join(format!("rc-term-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = Metrics::new(Font::MONOSPACE, 14.0);
        let mut s = TermSession::spawn(1, "cmd.exe /q /k prompt $G", &dir, &m, 80, 24).unwrap();
        let rx = s.events.lock().unwrap().take().unwrap();
        let screen = |s: &TermSession| -> String {
            let term = s.term.lock();
            let grid = term.grid();
            (0..grid.screen_lines())
                .map(|l| {
                    let row = &grid[alacritty_terminal::index::Line(l as i32)];
                    (0..grid.columns()).map(|c| row[alacritty_terminal::index::Column(c)].c).collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let wait = |s: &TermSession, what: &str| {
            let end = Instant::now() + Duration::from_secs(15);
            while Instant::now() < end {
                while let Ok(e) = rx.recv_timeout(Duration::from_millis(50)) {
                    if let TermEvent::Wakeup = e {
                        s.wakeup.store(false, Ordering::Release);
                    }
                }
                if screen(s).contains(what) {
                    return true;
                }
            }
            false
        };
        s.write(b"echo hello-from-term\r".to_vec());
        assert!(wait(&s, "\nhello-from-term"), "{}", screen(&s));
        s.refresh();
        assert!(s.frame.runs.iter().any(|r| r.text == "hello-from-term"), "{:?}", s.frame.runs);
        assert!(s.frame.cursor.is_some());
        s.resize(&m, 100, 30);
        let size = {
            let term = s.term.lock();
            (term.columns(), term.screen_lines())
        };
        assert_eq!(size, (100, 30));

        let pid = s.pid.expect("shell pid");
        assert!(process_alive(pid));
        drop(rx);
        drop(s);
        let end = Instant::now() + Duration::from_secs(10);
        while process_alive(pid) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!process_alive(pid), "the shell outlived its terminal");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    fn process_alive(pid: u32) -> bool {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    }

    /// A screen's worth of dense output for the timing tests: lines of
    /// `cols` cells with a colour change every few characters, bold, italic,
    /// underlined and backgrounds now and then, box drawing, blocks and wide
    /// characters. Deterministic (`seed`).
    fn dense_lines(cols: usize, lines: usize, seed: u32) -> Vec<String> {
        let mut state = seed.wrapping_mul(2654435761).wrapping_add(1);
        let mut next = move |n: u32| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 8) % n
        };
        (0..lines)
            .map(|_| {
                let mut line = String::new();
                let mut used = 0;
                while used < cols {
                    let attr = match next(8) {
                        0 => ";1",
                        1 => ";3",
                        2 => ";4",
                        3 => ";48;5;236",
                        _ => "",
                    };
                    line.push_str(&format!("\x1b[0;38;5;{}{attr}m", 16 + next(216)));
                    let n = (3 + next(4) as usize).min(cols - used);
                    for _ in 0..n {
                        let c = match next(20) {
                            0 => '─',
                            1 => '│',
                            2 => '█',
                            3 => '▒',
                            4 if used + 2 <= cols => '漢',
                            5 => ' ',
                            k => (b'a' + (k as u8 + next(20) as u8) % 26) as char,
                        };
                        line.push(c);
                        used += if c == '漢' { 2 } else { 1 };
                        if used >= cols {
                            break;
                        }
                    }
                }
                line.push_str("\x1b[0m");
                line
            })
            .collect()
    }

    /// Shapes a frame's text the way `draw_run` hands it to the renderer,
    /// through the text cache iced's renderers keep (`fill_text` text is
    /// looked up by content, font, size and bounds; entries not used in a
    /// frame are dropped at its end, `trim`).
    fn shape_frame(frame: &Frame, m: &Metrics, cache: &mut iced::advanced::graphics::text::Cache) {
        use iced::advanced::graphics::text::{cache::Key, font_system};
        let mut fonts = font_system().write().unwrap();
        let fonts = fonts.raw();
        for run in frame.runs.iter().chain(frame.cursor.as_ref().and_then(|c| c.text.as_ref())) {
            let (font, _) = m.style_font(run.bold, run.italic);
            let key = Key {
                content: &run.text,
                size: m.size,
                line_height: m.cell_h,
                font,
                bounds: Size::new((run.cells + 1) as f32 * m.cell_w, m.cell_h),
                shaping: if run.complex { Shaping::Advanced } else { Shaping::Basic },
                align_x: iced::advanced::text::Alignment::Left,
            };
            std::hint::black_box(cache.allocate(fonts, key));
        }
        cache.trim();
    }

    /// Times building and shaping a full dense 240x70 screen, and a scrolling
    /// one (a line of output per frame): run with
    /// `cargo test --release -p rustcommander term_render_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn term_render_speed() {
        use iced::advanced::graphics::text::Cache;
        use std::time::Instant;
        load_fonts();
        let (cols, lines) = (240, 70);
        let pal = Palette::new(Color::BLACK, Color::WHITE);
        let m = Metrics::new(BUNDLED_FONT, 14.0);
        let screen = dense_lines(cols, lines, 1).join("\r\n");
        let term = small_term(cols, lines, &screen);
        let frame = Frame::build(&term, &pal);
        let chars: usize = frame.runs.iter().map(|r| r.text.chars().count()).sum();
        println!(
            "dense {cols}x{lines}: {} runs ({chars} chars), {} fills, {} shapes",
            frame.runs.len(),
            frame.fills.len(),
            frame.shapes.len()
        );

        const N: u32 = 200;
        let start = Instant::now();
        for _ in 0..N {
            std::hint::black_box(Frame::build(&term, &pal));
        }
        println!("Frame::build, full screen: {:.0} us", start.elapsed().as_secs_f64() * 1e6 / N as f64);

        // Every run shaped anew (a new font size, or a screen of new text).
        let start = Instant::now();
        for _ in 0..20 {
            let mut cache = Cache::new();
            shape_frame(&frame, &m, &mut cache);
        }
        println!("shaping, all runs new: {:.0} us", start.elapsed().as_secs_f64() * 1e6 / 20.0);
        // The same screen drawn again (cursor blink, mouse moves).
        let mut cache = Cache::new();
        shape_frame(&frame, &m, &mut cache);
        let start = Instant::now();
        for _ in 0..N {
            shape_frame(&frame, &m, &mut cache);
        }
        println!("shaping, unchanged screen (cache hits): {:.0} us", start.elapsed().as_secs_f64() * 1e6 / N as f64);

        // Scrolling: a new dense line per frame, then build and shape.
        let mut term = small_term(cols, lines, &screen);
        let mut parser: alacritty_terminal::vte::ansi::Processor = Default::default();
        let feed: Vec<String> = dense_lines(cols, 500, 2).into_iter().map(|l| format!("\r\n{l}")).collect();
        let mut cache = Cache::new();
        shape_frame(&Frame::build(&term, &pal), &m, &mut cache);
        // The cache key of a run, to count the ones the last frame didn't have.
        let key = |r: &Run| (r.text.clone(), r.bold, r.italic, r.cells, r.complex);
        let mut last: std::collections::HashSet<_> = Frame::build(&term, &pal).runs.iter().map(key).collect();
        let (mut t_parse, mut t_build, mut t_shape, mut missed) = (0.0, 0.0, 0.0, 0);
        for line in &feed {
            let start = Instant::now();
            parser.advance(&mut term, line.as_bytes());
            let parsed = Instant::now();
            let frame = Frame::build(&term, &pal);
            let built = Instant::now();
            shape_frame(&frame, &m, &mut cache);
            t_parse += (parsed - start).as_secs_f64();
            t_build += (built - parsed).as_secs_f64();
            t_shape += built.elapsed().as_secs_f64();
            let now: std::collections::HashSet<_> = frame.runs.iter().map(key).collect();
            missed += now.difference(&last).count();
            last = now;
        }
        let n = feed.len() as f64;
        println!(
            "scrolling, per line: parse {:.0} us, Frame::build {:.0} us, shaping {:.0} us ({:.1} runs new)",
            t_parse * 1e6 / n,
            t_build * 1e6 / n,
            t_shape * 1e6 / n,
            missed as f64 / n
        );
    }
}

#[cfg(all(test, windows))]
mod ctrl_c_tests {
    use super::*;

    fn alive(pid: u32) -> bool {
        let out = std::process::Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
    }

    /// Even when we were started ignoring Ctrl+C, Ctrl+C stops a running command.
    #[test]
    fn ctrl_c_stops_a_command_even_if_we_ignore_it() {
        // SAFETY: sets this test process's ignore flag (what some launchers hand down).
        unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 1) };
        let m = Metrics::new(Font::MONOSPACE, 14.0);
        let s = TermSession::spawn(1, "cmd.exe /d /c ping -t 127.0.0.1", &std::env::temp_dir(), &m, 80, 24).unwrap();
        let pid = s.pid.unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        assert!(alive(pid), "ping should be running");
        s.write(vec![3]);
        let stopped = (0..30).any(|_| {
            std::thread::sleep(Duration::from_millis(100));
            !alive(pid)
        });
        assert!(stopped, "ping still runs after Ctrl+C");
    }}
