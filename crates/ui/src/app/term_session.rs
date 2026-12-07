//! The terminal's shell session: `TermSession` (the ConPTY, the I/O thread, the
//! event stream), its `Proxy`/`TapPty` plumbing and the shell command and
//! quoting helpers for scripts.
//!
//! A child module of `term.rs` (its private parts are used here).

use super::*;

/// Forwards the I/O thread's events into a channel the subscription reads.
/// A `Wakeup` is only queued when none is waiting (`wakeup`), so a burst of
/// output becomes one redraw.
#[derive(Clone)]
pub(in super::super) struct Proxy {
    pub(super) tx: std_mpsc::Sender<TermEvent>,
    pub(super) wakeup: Arc<AtomicBool>,
}

impl EventListener for Proxy {
    fn send_event(&self, event: TermEvent) {
        if matches!(event, TermEvent::Wakeup) && self.wakeup.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = self.tx.send(event);
    }
}

/// The PTY, its output scanned for the notification sequences alacritty
/// drops (`term_osc`); each one is reported as a bell (a query is answered
/// through `PtyWrite`, like alacritty's own answers). Its own reader: the
/// I/O thread reads through it before parsing.
pub(in super::super) struct TapPty {
    pty: Pty,
    osc: OscScan,
    proxy: Proxy,
    id: u64,
}

impl io::Read for TapPty {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.pty.reader().read(buf)?;
        let (id, proxy) = (self.id, &self.proxy);
        self.osc.feed(&buf[..n], |cue| {
            if term_debug() {
                eprintln!("{:8.3} [term {id}] {cue:?}", debug_secs());
            }
            proxy.send_event(match cue {
                Cue::Reply(text) => TermEvent::PtyWrite(text),
                Cue::Notify | Cue::ProgressDone => TermEvent::Bell,
            });
        });
        Ok(n)
    }
}

impl EventedReadWrite for TapPty {
    type Reader = TapPty;
    type Writer = <Pty as EventedReadWrite>::Writer;

    unsafe fn register(&mut self, poll: &Arc<Poller>, event: PollEvent, mode: PollMode) -> io::Result<()> {
        // SAFETY: the caller's contract, passed on.
        unsafe { self.pty.register(poll, event, mode) }
    }

    fn reregister(&mut self, poll: &Arc<Poller>, event: PollEvent, mode: PollMode) -> io::Result<()> {
        self.pty.reregister(poll, event, mode)
    }

    fn deregister(&mut self, poll: &Arc<Poller>) -> io::Result<()> {
        self.pty.deregister(poll)
    }

    fn reader(&mut self) -> &mut TapPty {
        self
    }

    fn writer(&mut self) -> &mut Self::Writer {
        self.pty.writer()
    }
}

impl EventedPty for TapPty {
    fn next_child_event(&mut self) -> Option<ChildEvent> {
        self.pty.next_child_event()
    }
}

impl OnResize for TapPty {
    fn on_resize(&mut self, size: WindowSize) {
        self.pty.on_resize(size);
    }
}

/// One running shell.
pub(in super::super) struct TermSession {
    pub(in super::super) id: u64,
    pub(super) term: Arc<FairMutex<Term<Proxy>>>,
    pub(super) chan: EventLoopSender,
    thread: Option<JoinHandle<(EventLoop<TapPty, Proxy>, State)>>,
    /// The events, until the subscription takes them (it gives them back if
    /// it is dropped while the terminal lives).
    pub(super) events: Arc<Mutex<Option<std_mpsc::Receiver<TermEvent>>>>,
    pub(super) wakeup: Arc<AtomicBool>,
    /// Shown: while hidden, output doesn't wake the UI (the frame is rebuilt
    /// when it is shown again).
    pub(super) visible: Arc<AtomicBool>,
    /// Window title a program set (OSC 0/2), when it says more than an exe
    /// path (`meaningful_title`); shown in the tab's tooltip.
    pub(super) osc_title: Option<String>,
    /// Folder the shell is in: where it started, then what `poll_info` finds.
    pub(in super::super) dir: PathBuf,
    /// Exe name (no `.exe`) of the program the shell runs, if any (polled).
    pub(super) program: Option<String>,
    /// What the shell is (PowerShell, cmd, ...): how `cd_line` quotes a folder.
    pub(super) family: ShellFamily,
    /// Process id of the shell (Windows).
    pub(in super::super) pid: Option<u32>,
    /// Exit code once the shell has exited.
    pub(super) exit_code: Option<i32>,
    /// What the widget draws; rebuilt on output while shown.
    pub(super) frame: Frame,
    /// The scrollback find bar (Ctrl+Shift+F), while open.
    pub(super) find: Option<Find>,
    /// A line to type once the shell shows its prompt (running a script,
    /// `App::run_script`); sent once.
    pub(super) pending: Option<String>,
    /// Wheel lines not yet reported to a program that tracks the mouse
    /// (one report per `WHEEL_LINES`).
    wheel_rest: i32,
    /// The held button whose press went to the program (its drags and
    /// release go there too, whatever the mode or Shift does meanwhile).
    reported: Option<Btn>,
    /// A left press started a selection (its drags and release extend it).
    selecting: bool,
    /// Highlight of its tab while the user doesn't look at it (a
    /// command finished, the program waits); cleared when it is shown.
    pub(super) attention: Option<Attention>,
    /// When `attention` became what it is (the tooltip's "waiting 3 min").
    pub(super) attention_at: Option<Instant>,
    /// What `attention` is worked out from (`term_activity`).
    pub(super) activity: Activity,
    /// Focus reporting (mode 1004): the focus last reported to the program,
    /// `None` while it hasn't asked for reports.
    focus_report: Option<bool>,
    /// Font size steps from `terminal_font_size` (Ctrl+wheel, Ctrl++/-).
    pub(super) zoom: i32,
}

impl TermSession {
    /// Starts `command` (program and arguments) in `dir` with a grid of
    /// `cols` x `lines` cells of `m`.
    pub(in super::super) fn spawn(
        id: u64,
        command: &str,
        dir: &Path,
        m: &Metrics,
        cols: usize,
        lines: usize,
    ) -> io::Result<TermSession> {
        let (program, args) = shell_command(command)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the builtin_shell setting is empty"))?;
        safe_dll_search();
        allow_ctrl_c();
        let (tx, rx) = std_mpsc::channel();
        let wakeup = Arc::new(AtomicBool::new(false));
        let proxy = Proxy { tx, wakeup: wakeup.clone() };
        // Not `tty::setup_env()`: it would change our own environment.
        let env = HashMap::from([
            ("TERM".to_owned(), "xterm-256color".to_owned()),
            ("COLORTERM".to_owned(), "truecolor".to_owned()),
        ]);
        let options = tty::Options {
            shell: Some(Shell::new(program, args)),
            working_directory: Some(dir.to_owned()),
            drain_on_exit: true,
            env,
            #[cfg(windows)]
            escape_args: true,
        };
        let pty = tty::new(&options, m.window_size(cols, lines), id)?;
        // The new console host (started by `tty::new`) at our priority.
        std::thread::spawn(rc_platform::raise_console_hosts);
        #[cfg(windows)]
        let pid = pty.child_watcher().pid().map(|p| p.get());
        #[cfg(not(windows))]
        let pid = None;
        // A blinking block by default, like most terminals; programs can ask for another.
        let default_cursor_style = CursorStyle { shape: CursorShape::Block, blinking: true };
        let config = TermConfig { scrolling_history: HISTORY, default_cursor_style, ..TermConfig::default() };
        let term = Arc::new(FairMutex::new(Term::new(config, &TermSize::new(cols, lines), proxy.clone())));
        let pty = TapPty { pty, osc: OscScan::default(), proxy: proxy.clone(), id };
        let event_loop = EventLoop::new(term.clone(), proxy, pty, true, false)?;
        let chan = event_loop.channel();
        let thread = event_loop.spawn();
        let mut session = TermSession {
            id,
            term,
            chan,
            thread: Some(thread),
            events: Arc::new(Mutex::new(Some(rx))),
            wakeup,
            visible: Arc::new(AtomicBool::new(true)),
            osc_title: None,
            dir: dir.to_owned(),
            program: None,
            family: shell_family(command),
            pid,
            exit_code: None,
            frame: Frame::default(),
            find: None,
            pending: None,
            wheel_rest: 0,
            reported: None,
            selecting: false,
            attention: None,
            attention_at: None,
            activity: Activity::default(),
            focus_report: None,
            zoom: 0,
        };
        session.refresh();
        Ok(session)
    }

    /// The events of this terminal as messages; keyed by its id, so it keeps
    /// running across `subscription` calls (shown or not).
    pub(in super::super) fn events(&self) -> Subscription<Message> {
        let shared = (self.events.clone(), self.wakeup.clone(), self.visible.clone());
        Subscription::run_with(Keyed { key: ("terminal", self.id), value: shared }, |keyed| {
            let id = keyed.key.1;
            let (slot, wakeup, visible) = keyed.value.clone();
            iced::stream::channel(64, move |output| async move {
                let rx = slot.lock().ok().and_then(|mut s| s.take());
                if let Some(rx) = rx {
                    std::thread::spawn(move || forward(id, rx, wakeup, visible, output, slot));
                }
                std::future::pending::<()>().await
            })
        })
    }

    /// Sends `bytes` to the shell, scrolled back to the bottom.
    pub(in super::super) fn write(&self, bytes: Vec<u8>) {
        {
            let mut term = self.term.lock();
            if term.grid().display_offset() != 0 {
                term.scroll_display(Scroll::Bottom);
            }
            // Typing ends a selection, like in Windows Terminal.
            term.selection = None;
        }
        let _ = self.chan.send(Msg::Input(bytes.into()));
    }

    /// The selected text, if any is selected; `one_line`: with the line
    /// breaks and the indentation after them removed (`join_lines`).
    pub(super) fn selected_text(&self, one_line: bool) -> Option<String> {
        let term = self.term.lock();
        if term.selection.as_ref().is_none_or(Selection::is_empty) {
            return None;
        }
        let text = selection_text(&term)?;
        let text = if one_line { join_lines(&text) } else { text };
        Some(text).filter(|s| !s.is_empty())
    }

    /// Looks for the find bar's text: `None` from the current match (the
    /// selection; the bottom of the grid without one) including it, else the
    /// next match older (`Some(true)`) or newer than it. The match becomes
    /// the selection and is scrolled into view; the search wraps around.
    pub(super) fn find(&mut self, older: Option<bool>) {
        let Some(find) = &mut self.find else { return };
        find.missing = false;
        if find.text.is_empty() {
            return;
        }
        find.missing = !search(&mut self.term.lock(), &find.text, older);
        self.refresh();
    }

    /// Scrolls the view and redraws it.
    pub(super) fn scroll(&mut self, scroll: Scroll) {
        self.term.lock().scroll_display(scroll);
        self.refresh();
    }

    /// Pastes `text` as the program wants it (see `paste_bytes`).
    pub(super) fn paste(&self, text: &str) {
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        self.write(paste_bytes(text, bracketed));
    }

    /// Applies a mouse action on the grid: reported to a program that tracks
    /// the mouse (`reports_mouse`), else our selection, history scroll, copy
    /// and paste.
    pub(super) fn mouse(&mut self, mouse: Mouse) -> MouseOutcome {
        let mut term = self.term.lock();
        let mode = *term.mode();
        let offset = term.grid().display_offset();
        let cols = term.columns().max(1);
        let point = |line: u16, col: u16| {
            GridPoint::new(Line(line as i32 - offset as i32), GridColumn((col as usize).min(cols - 1)))
        };
        let side = |right: bool| if right { Side::Right } else { Side::Left };
        match mouse {
            Mouse::Down { button, line, col, right, clicks, mods } => {
                // Right-click (copy / paste) stays the terminal's even in programs
                // that track the mouse: Claude Code's own right-click paste starts
                // PowerShell (about a second) and can't paste a picture.
                if button != Btn::Right && reports_mouse(mode, mods) {
                    drop(term);
                    self.reported = Some(button);
                    self.selecting = false;
                    self.write_raw(mouse_report(mode, button.code(), true, line, col, mods));
                    return MouseOutcome::None;
                }
                match button {
                    Btn::Left => {
                        let ty = match clicks {
                            1 => SelectionType::Simple,
                            2 => SelectionType::Semantic,
                            _ => SelectionType::Lines,
                        };
                        term.selection = Some(Selection::new(ty, point(line, col), side(right)));
                        self.selecting = true;
                    }
                    Btn::Middle => return MouseOutcome::None,
                    Btn::Right => {
                        drop(term);
                        let outcome = match self.selected_text(mods.shift()) {
                            Some(text) => {
                                self.term.lock().selection = None;
                                MouseOutcome::Copy(text)
                            }
                            None => MouseOutcome::Paste,
                        };
                        self.refresh();
                        return outcome;
                    }
                }
            }
            Mouse::Drag { line, col, right, mods } => {
                if let Some(button) = self.reported {
                    // 1002 and 1003 report moves with a button held (+32).
                    if mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
                        drop(term);
                        self.write_raw(mouse_report(mode, button.code() + 32, true, line, col, mods));
                    }
                    return MouseOutcome::None;
                }
                if !self.selecting {
                    return MouseOutcome::None;
                }
                let to = point(line, col);
                if let Some(selection) = &mut term.selection {
                    selection.update(to, side(right));
                }
            }
            Mouse::Up { button, line, col, mods } => {
                if self.reported == Some(button) {
                    self.reported = None;
                    if mode.intersects(TermMode::MOUSE_MODE) {
                        drop(term);
                        self.write_raw(mouse_report(mode, button.code(), false, line, col, mods));
                    }
                    return MouseOutcome::None;
                }
                if button != Btn::Left || !self.selecting {
                    return MouseOutcome::None;
                }
                self.selecting = false;
                if term.selection.as_ref().is_some_and(Selection::is_empty) {
                    term.selection = None;
                }
            }
            Mouse::Hover { line, col, mods } => {
                // 1003: moves with no button are reported too (button 3, +32).
                if self.reported.is_none() && mode.contains(TermMode::MOUSE_MOTION) {
                    drop(term);
                    self.write_raw(mouse_report(mode, 3 + 32, true, line, col, mods));
                }
                return MouseOutcome::None;
            }
            Mouse::Wheel { lines, line, col, mods } => {
                if reports_mouse(mode, mods) {
                    // The program handles the wheel itself (Claude Code, vim
                    // with mouse=a, htop, ...): report wheel buttons.
                    drop(term);
                    let total = self.wheel_rest + lines;
                    self.wheel_rest = total % WHEEL_LINES;
                    self.write_raw(wheel_reports(mode, total / WHEEL_LINES, line, col, mods));
                    return MouseOutcome::None;
                } else if !mode.contains(TermMode::ALT_SCREEN) {
                    // Also Shift+wheel while a program tracks the mouse.
                    term.scroll_display(Scroll::Delta(lines));
                } else if mode.contains(TermMode::ALTERNATE_SCROLL) && !mode.intersects(TermMode::MOUSE_MODE) {
                    drop(term);
                    self.write_raw(wheel_arrows(mode.contains(TermMode::APP_CURSOR), lines));
                    self.refresh();
                    return MouseOutcome::None;
                }
            }
        }
        drop(term);
        self.refresh();
        MouseOutcome::None
    }

    /// Types the pending line (if any) and Enter.
    pub(super) fn send_pending(&mut self) {
        if let Some(line) = self.pending.take() {
            self.write(format!("{line}\r").into_bytes());
        }
    }

    /// Sends `bytes` without touching the view or the selection.
    fn write_raw(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            let _ = self.chan.send(Msg::Input(bytes.into()));
        }
    }

    /// Focus reporting (mode 1004): tells the program it has the focus
    /// (`ESC [ I`) or lost it (`ESC [ O`) when that changed, or when it just
    /// asked for reports (then its first report tells the current state; xterm
    /// waits for a change, but opencode and others treat focus as unknown
    /// until one comes).
    pub(super) fn report_focus(&mut self, focused: bool) {
        if !self.term.lock().mode().contains(TermMode::FOCUS_IN_OUT) {
            self.focus_report = None;
            return;
        }
        if self.focus_report != Some(focused) {
            self.focus_report = Some(focused);
            self.write_raw(if focused { b"\x1b[I".to_vec() } else { b"\x1b[O".to_vec() });
        }
    }

    /// Resizes the grid and the ConPTY when the size changed.
    pub(super) fn resize(&mut self, m: &Metrics, cols: usize, lines: usize) {
        let mut term = self.term.lock();
        if (term.columns(), term.screen_lines()) == (cols, lines) {
            return;
        }
        term.resize(TermSize::new(cols, lines));
        drop(term);
        let _ = self.chan.send(Msg::Resize(m.window_size(cols, lines)));
    }

    /// Rebuilds what the widget draws from the grid.
    pub(super) fn refresh(&mut self) {
        let pal = Palette::from_theme();
        self.frame = Frame::build(&self.term.lock(), &pal);
    }

    /// Shown or hidden; showing brings the frame up to date.
    /// Raises cue `a` (see `term_activity::raise`), noting when it changed;
    /// whether the taskbar button should flash.
    pub(super) fn cue(&mut self, a: Attention, window_focused: bool, enabled: bool) -> bool {
        if self.attention != Some(a) {
            self.attention_at = Some(Instant::now());
        }
        raise(&mut self.attention, a, window_focused, enabled)
    }

    pub(super) fn is_visible(&self) -> bool {
        self.visible.load(Ordering::Acquire)
    }

    pub(super) fn set_visible(&mut self, on: bool) {
        self.visible.store(on, Ordering::Release);
        if on {
            self.refresh();
        }
    }

    pub(super) fn app_cursor(&self) -> bool {
        self.term.lock().mode().contains(TermMode::APP_CURSOR)
    }

    /// A full-screen program (alternate screen) runs.
    pub(super) fn alt_screen(&self) -> bool {
        self.term.lock().mode().contains(TermMode::ALT_SCREEN)
    }
}

impl Drop for TermSession {
    /// Stops the I/O thread; dropping its `Pty` closes the ConPTY, which ends
    /// the shell (and the programs it runs in the console).
    fn drop(&mut self) {
        let _ = self.chan.send(Msg::Shutdown);
        if let Some(thread) = self.thread.take() {
            let end = Instant::now() + Duration::from_secs(2);
            while !thread.is_finished() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            if thread.is_finished() {
                // Drops the event loop and with it the Pty, here.
                let _ = thread.join();
            }
        }
    }
}

/// The forwarding thread: the I/O thread's events to the subscription,
/// with `Wakeup`s at most once per `FRAME`, and none while hidden.
fn forward(
    id: u64,
    rx: std_mpsc::Receiver<TermEvent>,
    wakeup: Arc<AtomicBool>,
    visible: Arc<AtomicBool>,
    mut output: iced::futures::channel::mpsc::Sender<Message>,
    slot: Arc<Mutex<Option<std_mpsc::Receiver<TermEvent>>>>,
) {
    use iced::futures::SinkExt;
    let mut last = Instant::now() - FRAME;
    // Ends when the terminal is gone (every sender dropped).
    while let Ok(event) = rx.recv() {
        if matches!(event, TermEvent::Wakeup) {
            if !visible.load(Ordering::Acquire) {
                wakeup.store(false, Ordering::Release);
                continue;
            }
            let wait = (last + FRAME).saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
            // Output parsed from here on queues the next Wakeup.
            wakeup.store(false, Ordering::Release);
            last = Instant::now();
        }
        if iced::futures::executor::block_on(output.send(Message::Term(TermMsg::Event(id, event)))).is_err() {
            if let Ok(mut s) = slot.lock() {
                *s = Some(rx);
            }
            return;
        }
    }
}

/// Program and arguments of a `builtin_shell` command line (double quotes
/// group words). A program path with spaces is quoted again, since the
/// ConPTY command line is the program followed by the escaped arguments.
pub(super) fn shell_command(command: &str) -> Option<(String, Vec<String>)> {
    let mut words = crate::editor::split(command).into_iter();
    let program = words.next()?;
    let program = if cfg!(windows) && program.contains(' ') { format!("\"{program}\"") } else { program };
    Some((program, words.collect()))
}

/// How long a script's terminal waits for the shell's prompt before typing
/// the script's line anyway (a custom prompt `parse_prompt` doesn't know).
pub(super) const SCRIPT_WAIT: Duration = Duration::from_secs(4);

/// A script that Enter / the context menu runs in a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Script {
    /// `.ps1`
    PowerShell,
    /// `.cmd`, `.bat`
    Batch,
}

/// The kind of script `path` is, by its extension (any case).
pub(in super::super) fn script_kind(path: &Path) -> Option<Script> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "ps1" => Some(Script::PowerShell),
        "cmd" | "bat" => Some(Script::Batch),
        _ => None,
    }
}

/// What a `builtin_shell` command line starts, by its program's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShellFamily {
    /// Windows PowerShell 5 (`powershell.exe`).
    WindowsPowerShell,
    /// PowerShell 7 (`pwsh.exe`).
    Pwsh,
    Cmd,
    /// Anything else (bash, nu, ...): not typed into, see `script_run`.
    Other,
}

pub(super) fn shell_family(command: &str) -> ShellFamily {
    let Some((program, _)) = shell_command(command) else { return ShellFamily::Other };
    let program = program.trim_matches('"');
    let name = program.rsplit(['\\', '/']).next().unwrap_or(program).to_ascii_lowercase();
    match name.strip_suffix(".exe").unwrap_or(&name) {
        "powershell" => ShellFamily::WindowsPowerShell,
        "pwsh" => ShellFamily::Pwsh,
        "cmd" => ShellFamily::Cmd,
        _ => ShellFamily::Other,
    }
}

/// `s` as a PowerShell single-quoted string: `'` (and the typographic
/// quotes PowerShell also takes for it) doubled.
pub(super) fn ps_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// How cmd.exe names the script `name` in `dir`: the bare name, or the full
/// path in a UNC folder (cmd can't be in one and starts in Windows instead).
fn cmd_target(dir: &Path, name: &str) -> String {
    if dir.as_os_str().to_string_lossy().starts_with(r"\\") { dir.join(name).display().to_string() } else { name.to_owned() }
}

/// `s` as a POSIX shell single-quoted string: each `'` becomes `'\''`.
fn sh_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// The line that changes a shell of `family` to `dir`, typed at its prompt.
pub(super) fn cd_line(family: ShellFamily, dir: &Path) -> String {
    let dir = dir.to_string_lossy();
    match family {
        ShellFamily::WindowsPowerShell | ShellFamily::Pwsh => {
            format!("Set-Location -LiteralPath {}", ps_quote(&dir))
        }
        // Without `/d` cmd stays on the current drive; it can't be in a UNC
        // folder at all, and `pushd` maps one to a free drive.
        ShellFamily::Cmd if dir.starts_with(r"\\") => format!("pushd \"{dir}\""),
        ShellFamily::Cmd => format!("cd /d \"{dir}\""),
        // bash, zsh, ... (fish and nu quote differently; best effort).
        ShellFamily::Other => format!("cd -- {}", sh_quote(&dir)),
    }
}

/// The shell command line to start in `dir` for running the script `name`
/// (in `dir`) of `kind`, and the line to type into it at its prompt. The
/// configured `shell` when it is PowerShell or cmd; otherwise one of those
/// (the script needs it anyway).
pub(super) fn script_run(shell: &str, kind: Script, dir: &Path, name: &str) -> (String, String) {
    let (shell, family) = match (shell_family(shell), kind) {
        (ShellFamily::Other, Script::PowerShell) => {
            (crate::config::DEFAULT_BUILTIN_SHELL.to_owned(), ShellFamily::WindowsPowerShell)
        }
        (ShellFamily::Other, Script::Batch) => ("cmd.exe".to_owned(), ShellFamily::Cmd),
        (family, _) => (shell.to_owned(), family),
    };
    // A .ps1 in PowerShell: the shell starts with the execution policy
    // bypassed for its own process only (what Explorer's "Run with
    // PowerShell" does too), so the typed line can stay short.
    let shell = match (family, kind) {
        (ShellFamily::Cmd, _) | (_, Script::Batch) => shell,
        _ if !takes_policy(&shell) => shell,
        _ => format!("{shell} -ExecutionPolicy Bypass"),
    };
    let line = match family {
        ShellFamily::Cmd => {
            let target = cmd_target(dir, name);
            match kind {
                Script::Batch => format!("\"{target}\""),
                Script::PowerShell => format!("powershell -NoProfile -ExecutionPolicy Bypass -File \"{target}\""),
            }
        }
        // `.\x.ps1`, or `& '.\x y.ps1'` when the name needs quoting.
        _ if name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) => format!(".\\{name}"),
        _ => format!("& {}", ps_quote(&format!(".\\{name}"))),
    };
    (shell, line)
}

/// Whether `-ExecutionPolicy Bypass` can be appended to the PowerShell
/// command line `shell`: not when it sets a policy itself or ends in a
/// command or file (later arguments would go to those).
fn takes_policy(shell: &str) -> bool {
    const STOP: [&str; 10] = ["executionpolicy", "ep", "ex", "command", "c", "file", "f", "encodedcommand", "e", "ec"];
    !shell.split_whitespace().skip(1).any(|arg| {
        let arg = arg.to_ascii_lowercase();
        arg.starts_with(['-', '/']) && STOP.contains(&arg.trim_start_matches(['-', '/']))
    })
}

/// Program and raw arguments that run the script `name` (in `dir`) in a new
/// console window that stays open afterwards.
pub(super) fn external_script_command(kind: Script, dir: &Path, name: &str) -> (&'static str, String) {
    match kind {
        Script::PowerShell => ("powershell.exe", format!("-NoExit -ExecutionPolicy Bypass -File \"{name}\"")),
        // `/k ""x""`: cmd drops the outer quotes and keeps the inner ones.
        Script::Batch => ("cmd.exe", format!("/k \"\"{}\"\"", cmd_target(dir, name))),
    }
}

/// Keeps `LoadLibraryW("conpty.dll")` in `tty::new` from loading a DLL from
/// the process's working folder: removes that folder from the DLL search
/// order (process-wide, once). System32 and the program's folder still come
/// first, as before.
fn safe_dll_search() {
    #[cfg(windows)]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let empty = [0u16];
            // SAFETY: a valid, NUL-terminated (empty) wide string.
            unsafe { windows_sys::Win32::System::LibraryLoader::SetDllDirectoryW(empty.as_ptr()) };
        });
    }
}

/// Clears the "ignore Ctrl+C" flag of our own process before a shell starts:
/// children inherit it, and with it set Ctrl+C (0x03 into the ConPTY) can't
/// stop a running command. It is set when we were started by a process that
/// ignores Ctrl+C itself (some launchers, `start /b`, ...). We have no
/// console of our own, so this changes nothing for us.
fn allow_ctrl_c() {
    #[cfg(windows)]
    // SAFETY: a NULL handler with FALSE only resets the process's ignore flag.
    unsafe {
        windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 0);
    }
}
