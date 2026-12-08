//! The drop-down terminal (`DropTerminal`, by default the key left of 1):
//! the built-in terminal slides down from the top over the panels and up
//! again, like the console of old games. The panels under it stay usable: a
//! press there gives them the keys, a press in the terminal gives them back
//! (`PressProbe`). With the `terminal_dropdown_push` setting it pushes the
//! panels down instead of covering them. Its bottom edge drags to set its
//! height (kept in the session).
//!
//! It shows the same terminals and tabs as the whole-window terminal (F9);
//! `App::term_drop` names the one shown, like `Screen::Term` does for the
//! whole window (only one of them is set). While no terminal is shown, the
//! status line has a badge per tab, coloured when one wants attention.
//!
//! A child module of `term.rs` (its private parts are used here).

use super::*;
use crate::press_probe::PressProbe;
use crate::theme::{sized_space, vspace};
use iced::widget::{column, opaque, stack, Column};
use iced::Padding;

/// Height of the drop-down as a share of the window's, at first and after
/// a session without a stored one; and the range it can be dragged within.
pub(in crate::app) const DEFAULT_H: f32 = 0.5;
const MIN_H: f32 = 0.15;
const MAX_H: f32 = 0.9;
/// How long a slide down or up takes (setting `terminal_dropdown_slide`).
const SLIDE: Duration = Duration::from_millis(140);
/// Height of the draggable bottom edge.
const EDGE_H: f32 = 6.0;
/// Characters of a program's title in a tab's label (`tab_label`).
const TITLE_CHARS: usize = 30;

/// A tab's label: the title the running program set (Claude Code's task,
/// with its working / waiting sign), else the folder and the program. Only
/// while a program runs: the shell leaves an ended program's title behind.
pub(super) fn tab_label(t: &TermSession) -> String {
    match t.osc_title.as_deref().filter(|_| t.program.is_some()) {
        Some(title) => cut(title.trim(), TITLE_CHARS),
        None => term_label(&t.dir, t.program.as_deref(), LABEL_CHARS),
    }
}

/// How long ago, roughly: `just now`, `3 min`, `2 h 5 min`.
fn ago(d: Duration) -> String {
    let min = d.as_secs() / 60;
    match min {
        0 => "just now".to_owned(),
        1..60 => format!("{min} min"),
        _ if min.is_multiple_of(60) => format!("{} h", min / 60),
        _ => format!("{} h {} min", min / 60, min % 60),
    }
}

/// Characters of a folder in a tab's tooltip (`short_dir`).
const TIP_PATH_CHARS: usize = 48;

/// `dir` for a tooltip: the user's home folder as `~`, and a long path cut
/// in the middle to `max` characters, keeping its start and as many of its
/// last folders as fit (`~\…\scratchpad\work`).
fn short_dir(dir: &Path, max: usize) -> String {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
    short_path(&dir.display().to_string(), home.as_deref().map(|h| h.display().to_string()).as_deref(), max)
}

/// `short_dir` with the home folder given (`None`: no `~`).
fn short_path(path: &str, home: Option<&str>, max: usize) -> String {
    let sep = if path.contains('\\') { '\\' } else { '/' };
    let mut path = path.trim_end_matches(sep).to_owned();
    if path.is_empty() || path.ends_with(':') {
        path.push(sep);
    }
    if let Some(home) = home.map(|h| h.trim_end_matches(sep)).filter(|h| !h.is_empty()) {
        let starts = path.get(..home.len()).is_some_and(|p| p.eq_ignore_ascii_case(home));
        let rest = path.get(home.len()..).unwrap_or("");
        if starts && (rest.is_empty() || rest.starts_with(sep)) {
            path = format!("~{rest}");
        }
    }
    if path.chars().count() <= max {
        return path;
    }
    let parts: Vec<&str> = path.split(sep).collect();
    let head = parts[0];
    // The last folders that fit after `head\…\` (at least the last one).
    let mut room = max.saturating_sub(head.chars().count() + 3);
    let mut tail: Vec<&str> = Vec::new();
    for part in parts[1..].iter().rev() {
        let len = part.chars().count() + usize::from(!tail.is_empty());
        if len > room && !tail.is_empty() {
            break;
        }
        room = room.saturating_sub(len);
        tail.push(part);
    }
    tail.reverse();
    format!("{head}{sep}\u{2026}{sep}{}", tail.join(&sep.to_string()))
}

/// A stored height, kept within the range.
pub(in crate::app) fn clamp_h(h: f32) -> f32 {
    if h.is_finite() { h.clamp(MIN_H, MAX_H) } else { DEFAULT_H }
}

/// How far down a slide that started `elapsed` ago is (0 = up, 1 = down),
/// eased out (fast start, soft stop).
fn slide_at(elapsed: Duration, opening: bool) -> f32 {
    let t = (elapsed.as_secs_f32() / SLIDE.as_secs_f32()).clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - t).powi(3);
    if opening { eased } else { 1.0 - eased }
}

/// The start time of a slide the other way that begins where one started at
/// `start` (in the direction `opening`) is now, so reversing doesn't jump.
fn reversed_start(start: Instant, now: Instant) -> Instant {
    let done = now.saturating_duration_since(start).min(SLIDE);
    now.checked_sub(SLIDE - done).unwrap_or(now)
}

impl App {
    /// The terminal shown: in the whole window, else in the drop-down (also
    /// while another tool covers it or it slides up).
    pub(in crate::app) fn shown_term(&self) -> Option<u64> {
        if let Some(w) = &self.term_win {
            return Some(w.term);
        }
        match &self.ws.screen {
            Some(Screen::Term(id)) => Some(*id),
            _ => self.ws.term_drop,
        }
    }

    /// The drop-down's terminal when it has the keys.
    pub(in crate::app) fn drop_keys_term(&self) -> Option<u64> {
        self.ws.term_drop.filter(|_| self.ws.term_drop_keys && self.ws.screen.is_none() && !self.drop_closing())
    }

    /// The terminal that gets the keys: the whole-window one, or the
    /// drop-down's while it has them.
    pub(in crate::app) fn keys_term(&self) -> Option<u64> {
        if let Some(w) = &self.term_win {
            return Some(w.term);
        }
        match &self.ws.screen {
            Some(Screen::Term(id)) => Some(*id),
            _ => self.drop_keys_term(),
        }
    }

    /// The drop-down is sliding up.
    pub(in crate::app) fn drop_closing(&self) -> bool {
        matches!(self.ws.term_slide, Some((_, false)))
    }

    /// `DropTerminal`: slides the terminal down over the panels (the one
    /// used last; a new one in the active panel's folder if none runs), or
    /// up again. From the whole-window terminal: the same terminal in the
    /// drop-down.
    pub(in crate::app) fn toggle_drop(&mut self) -> Task<Message> {
        self.leave_edits();
        // Detached: the key switches between the two windows.
        if let Some(w) = &self.term_win {
            if w.focused {
                return self.focus_main();
            }
            self.show_term(w.term);
            return Task::none();
        }
        match self.ws.screen {
            Some(Screen::Term(id)) => {
                self.ws.screen = None;
                self.show_drop(id, false);
                return Task::none();
            }
            None => {}
            _ => return Task::none(),
        }
        if self.ws.term_drop.is_some() && !self.drop_closing() {
            self.hide_drop();
            return Task::none();
        }
        let last = self
            .ws.term_drop
            .or(self.term_last)
            .filter(|&id| self.term(id).is_some())
            .or(self.terms.first().map(|t| t.id));
        match last {
            Some(id) => {
                self.show_drop(id, true);
                Task::none()
            }
            // `spawn_term` shows it here (`show_in_place`).
            None => self.new_term(),
        }
    }

    /// Shows the tab holding terminal `id` in the drop-down, focused and
    /// with the keys; it slides down if it was up and `slide`.
    pub(in crate::app) fn show_drop(&mut self, id: u64, slide: bool) {
        if self.term_win.is_some() {
            self.show_term(id);
            return;
        }
        if !self.focus_term(id) {
            return;
        }
        if self.ws.screen.term().is_some() {
            self.ws.screen = None;
        }
        let now = Instant::now();
        self.ws.term_slide = match self.ws.term_slide {
            // Sliding up: back down from where it is.
            Some((start, false)) => Some((reversed_start(start, now), true)),
            Some(opening) => Some(opening),
            None if self.ws.term_drop.is_none() && slide && self.slides() => Some((now, true)),
            None => None,
        };
        self.ws.term_drop = Some(id);
        self.ws.term_drop_keys = true;
        self.sync_term_visible();
    }

    /// The drop-down slides (setting `terminal_dropdown_slide`), but not with
    /// the software renderer, where each frame of the slide redraws the window.
    fn slides(&self) -> bool {
        self.config.terminal_dropdown_slide && !theme::software()
    }

    /// Slides the drop-down up (the terminal keeps running); the panels get the keys.
    pub(in crate::app) fn hide_drop(&mut self) {
        if self.ws.term_drop.is_none() {
            return;
        }
        self.ws.term_drop_keys = false;
        let now = Instant::now();
        match self.ws.term_slide {
            Some((_, false)) => {}
            Some((start, true)) => self.ws.term_slide = Some((reversed_start(start, now), false)),
            None if self.slides() && self.ws.screen.is_none() => self.ws.term_slide = Some((now, false)),
            None => self.finish_hide_drop(),
        }
        self.sync_term_visible();
    }

    /// The drop-down is up: its terminals are hidden.
    fn finish_hide_drop(&mut self) {
        self.ws.term_drop = None;
        self.ws.term_slide = None;
        self.ws.term_drop_drag = false;
        self.sync_term_visible();
    }

    /// A frame of a slide: ends it once its time is up.
    pub(in crate::app) fn slide_tick(&mut self) {
        let Some((start, opening)) = self.ws.term_slide else { return };
        if start.elapsed() >= SLIDE {
            self.ws.term_slide = None;
            if !opening {
                self.finish_hide_drop();
            }
        }
    }

    /// A message per frame while the drop-down slides.
    pub(in crate::app) fn slide_ticks(&self) -> Option<Subscription<Message>> {
        self.ws.term_slide.map(|_| window::frames().map(|_| Message::Term(TermMsg::SlideTick)))
    }

    /// A press in the drop-down (`on`) or the panels under it.
    pub(in crate::app) fn drop_focus(&mut self, on: bool) {
        if self.ws.term_drop.is_none() || self.ws.screen.is_some() || self.drop_closing() || self.ws.term_drop_keys == on {
            return;
        }
        if on {
            self.leave_edits();
        }
        self.ws.term_drop_keys = on;
        self.sync_term_focus();
    }

    /// The mouse moved to window y while maybe dragging the bottom edge.
    pub(in crate::app) fn term_drop_dragged(&mut self, y: f32) {
        if self.ws.term_drop_drag {
            self.term_drop_h = clamp_h(y / self.ws.window_height.max(1.0));
        }
    }

    /// Window y of the drop-down's bottom edge while it is shown over the
    /// panels (files dropped above it go to the terminal).
    pub(in crate::app) fn drop_bottom(&self) -> Option<f32> {
        (self.ws.term_drop.is_some() && self.ws.screen.is_none() && !self.drop_closing())
            .then(|| (self.ws.window_height * self.term_drop_h).round())
    }

    /// The mouse is over the drop-down terminal (where it covers the panels).
    pub(in crate::app) fn mouse_over_drop(&self) -> bool {
        self.drop_bottom().is_some_and(|bottom| self.ws.mouse.y < bottom)
    }

    /// Files dragged from a panel onto the drop-down: their paths go to
    /// its terminal as a paste (quoted where needed), which gets the keys.
    /// Only local files: paths inside archives or on servers mean nothing to a shell.
    pub(in crate::app) fn drag_to_term(&mut self, sources: &[PathBuf]) -> Task<Message> {
        if sources.iter().any(|p| vfs::is_virtual(p)) {
            self.error("Only paths of local files can go to the terminal: copy them to a local folder first (F5)");
            return Task::none();
        }
        self.term_drop(sources);
        if let Some(id) = self.ws.term_drop {
            self.show_drop(id, false);
        }
        Task::none()
    }

    /// The panels' screen with the drop-down over it (or above it), when it is down.
    pub(in crate::app) fn with_drop<'a>(&'a self, files: Element<'a, Message>) -> Element<'a, Message> {
        let Some(id) = self.ws.term_drop else { return files };
        let c = theme::c();
        let full_h = (self.ws.window_height * self.term_drop_h).round();
        let shown = self.ws.term_slide.map_or(1.0, |(start, opening)| slide_at(start.elapsed(), opening));
        let h = (full_h * shown).round().max(0.0);
        // The bottom edge: a grab strip with a line in the accent colour (border while the panels have the keys).
        let line = if self.drop_keys_term().is_some() { c.accent } else { c.border };
        let edge = mouse_area(
            column![
                sized_space(Length::Fill, Length::Fixed(EDGE_H - 2.0)),
                container(sized_space(Length::Fill, Length::Fixed(2.0))).width(Length::Fill).style(filled(line)),
            ]
            .width(Length::Fill)
            .height(Length::Fixed(EDGE_H)),
        )
        .on_press(Message::Term(TermMsg::DropEdge))
        .interaction(mouse::Interaction::ResizingVertically);
        let body = container(column![self.term_tabs_view(false), self.term_body(id), container(edge).style(filled(c.bg))])
            .width(Length::Fill)
            .height(Length::Fixed(h))
            .clip(true)
            .style(filled(c.bg));
        let drop = PressProbe::new(opaque(body), Message::Term(TermMsg::DropFocus(true)));
        let files = PressProbe::new(files, Message::Term(TermMsg::DropFocus(false)));
        if self.config.terminal_dropdown_push {
            column![drop, files].into()
        } else {
            stack![files, column![drop, sized_space(Length::Fill, Length::Fill)]].into()
        }
    }

    /// The first key bound to `cmd`, for tooltips.
    fn first_key(&self, cmd: Command) -> Option<String> {
        let bindings = self.keymap.bindings();
        keymap::Keymap::keys_for(&bindings, cmd).first().map(|k| k.to_string())
    }

    /// The attention cue of a tab: any pane's; waiting wins over finished.
    fn tab_cue(&self, tab: &TermTab) -> Option<Attention> {
        let cues: Vec<Attention> = tab.ids().into_iter().filter_map(|id| self.term(id)?.attention).collect();
        cues.iter().copied().find(|a| matches!(a, Attention::Waiting)).or(cues.first().copied())
    }

    /// A tab's tooltip card: the program's title (or folder and program) in
    /// bold, the cue in its colour, what runs, the folder (shortened) and the
    /// other split panes.
    fn tab_tip(&self, tab: &TermTab) -> Option<Element<'static, Message>> {
        let c = theme::c();
        let t = self.term(tab.focused())?;
        let cue_line = |t: &TermSession, a: Attention| {
            let color = match a {
                Attention::Finished => c.success,
                Attention::Waiting => c.selected,
            };
            let since = t.attention_at.map(|at| format!(" \u{b7} {}", ago(at.elapsed()))).unwrap_or_default();
            text(format!("\u{25cf} {}{since}", a.tip())).size(12).color(color)
        };
        let heading = t.osc_title.clone().unwrap_or_else(|| term_label(&t.dir, t.program.as_deref(), 60));
        let mut card = Column::new().spacing(3).push(
            text(heading).size(13).font(Font { weight: Weight::Bold, ..Font::DEFAULT }),
        );
        if let Some(a) = t.attention {
            card = card.push(cue_line(t, a));
        }
        if let Some(program) = &t.program {
            card = card.push(text(format!("Running {program}")).size(12));
        }
        card = card.push(text(short_dir(&t.dir, TIP_PATH_CHARS)).size(12).color(c.muted).wrapping(Wrapping::None));
        let others: Vec<&TermSession> =
            tab.ids().into_iter().filter(|&id| id != t.id).filter_map(|id| self.term(id)).collect();
        if !others.is_empty() {
            card = card.push(vspace(2)).push(text(format!("Split with {}:", others.len())).size(12).color(c.muted));
            for o in others {
                let mut line = Row::new()
                    .spacing(6)
                    .push(text(term_label(&o.dir, o.program.as_deref(), 40)).size(12).wrapping(Wrapping::None));
                if let Some(a) = o.attention {
                    line = line.push(cue_line(o, a));
                }
                card = card.push(line);
            }
        }
        Some(card.into())
    }

    /// `content` with a tooltip `tip` (a card) at `position`.
    fn tipped<'a>(content: Element<'a, Message>, tip: Element<'a, Message>, position: tooltip::Position) -> Element<'a, Message> {
        tooltip(content, container(tip).padding([5, 10]).max_width(420).style(theme::drag_label), position)
            .gap(4)
            .delay(theme::TIP_DELAY)
            .into()
    }

    /// `tipped` with a one-line text.
    pub(in crate::app) fn tipped_text<'a>(content: Element<'a, Message>, tip: String, position: tooltip::Position) -> Element<'a, Message> {
        Self::tipped(content, text(tip).size(12).into(), position)
    }

    /// The tabs along the top of the terminal (whole window: `full`), with
    /// "+", the keys' "(?)" and buttons to switch to the other view or back
    /// to the panels. Middle-click or x closes a tab with all its panes.
    pub(in crate::app) fn term_tabs_view(&self, full: bool) -> Element<'_, Message> {
        let c = theme::c();
        let shown = self.shown_term();
        let mut tabs = Row::new().spacing(2).align_y(iced::Alignment::End);
        for (i, tab) in self.term_tabs.iter().enumerate() {
            let Some(t) = self.term(tab.focused()) else { continue };
            let current = tab.ids().into_iter().any(|id| Some(id) == shown);
            let panes = tab.ids().len();
            let mut label = Row::new()
                .spacing(6)
                .align_y(iced::Alignment::Center)
                .push(text(format!("{}", i + 1)).size(11).color(c.muted))
                .push(text(tab_label(t)).size(12).wrapping(Wrapping::None));
            // A cue: a dot, in green (finished) or amber (waiting).
            if let Some(a) = self.tab_cue(tab) {
                let color = match a {
                    Attention::Finished => c.success,
                    Attention::Waiting => c.selected,
                };
                label = label.push(text("\u{25cf}").size(10).color(color));
            }
            if panes > 1 {
                label = label.push(text(format!("({panes})")).size(11).color(c.muted));
            }
            if current {
                label = label.push(
                    button(text("\u{d7}").size(12))
                        .on_press(Message::Term(TermMsg::Close(t.id)))
                        .padding([0, 4])
                        .style(theme::flat),
                );
            }
            let tab_button: Element<'_, Message> = mouse_area(
                button(label)
                    .on_press(Message::Term(TermMsg::Show(Some(t.id))))
                    .padding([3, 10])
                    .style(theme::tab(current)),
            )
            .on_middle_press(Message::Term(TermMsg::Close(t.id)))
            .into();
            tabs = tabs.push(match self.tab_tip(tab) {
                Some(tip) => Self::tipped(tab_button, tip, tooltip::Position::Bottom),
                None => tab_button,
            });
        }
        let new_tip = match self.first_key(Command::NewTerminal) {
            Some(key) => format!("New terminal in the active panel's folder ({key})"),
            None => "New terminal in the active panel's folder".to_owned(),
        };
        let new_button = button(text("+").size(13)).on_press(Message::Term(TermMsg::New)).padding([2, 8]).style(theme::flat);
        tabs = tabs.push(Self::tipped_text(new_button.into(), new_tip, tooltip::Position::Bottom));

        let key = |cmd| self.first_key(cmd);
        let keys = theme::key_hints_tip_owned::<Message>("keys", &term_key_tip(&key));
        let action = |label: &'static str, msg: TermMsg, cmd: Command, what: &str| -> Element<'_, Message> {
            let b = button(text(label).size(12).wrapping(Wrapping::None)).on_press(Message::Term(msg)).padding([2, 8]).style(theme::flat);
            let tip = match self.first_key(cmd) {
                Some(key) => format!("{what} ({key})"),
                None => what.to_owned(),
            };
            Self::tipped_text(b.into(), tip, tooltip::Position::Bottom)
        };
        let detach = action("Window", TermMsg::Detach, Command::DetachTerminal, "Move the terminals to a window of their own");
        let (switch, hide) = if self.term_win.is_some() {
            (
                action("Dock", TermMsg::Detach, Command::DetachTerminal, "Put the terminals back into the main window"),
                action("Panels", TermMsg::Show(None), Command::ToggleTerminal, "To the main window; the terminals keep running"),
            )
        } else if full {
            (
                action("Drop down", TermMsg::Full(false), Command::DropTerminal, "Show the terminal over the panels"),
                action("Panels", TermMsg::Show(None), Command::ToggleTerminal, "Back to the panels; the terminal keeps running"),
            )
        } else {
            (
                action("Whole window", TermMsg::Full(true), Command::InternalTerminal, "Show the terminal in the whole window"),
                action("Hide", TermMsg::Show(None), Command::DropTerminal, "Slide the terminal up; it keeps running"),
            )
        };
        let mut bar = row![container(tabs).width(Length::Fill).clip(true), container(keys).padding([0, 4])];
        if self.term_win.is_none() {
            bar = bar.push(detach);
        }
        let bar = bar.push(switch).push(hide).spacing(4).align_y(iced::Alignment::Center);
        container(bar)
            .padding(Padding { top: 4.0, right: 8.0, bottom: 0.0, left: 8.0 })
            .width(Length::Fill)
            .style(filled(c.bg))
            .into()
    }

    /// The status line's badges while no terminal is shown: one per tab,
    /// numbered, coloured when it wants attention (a click shows it in the
    /// drop-down); `None` without terminals.
    pub(in crate::app) fn term_badges(&self) -> Option<Element<'_, Message>> {
        if self.term_tabs.is_empty() || (self.ws.term_drop.is_some() && !self.drop_closing()) {
            return None;
        }
        let c = theme::c();
        let mut row = Row::new().spacing(4).align_y(iced::Alignment::Center);
        let hint = match self.first_key(Command::DropTerminal) {
            Some(key) => format!("Built-in terminals: click one to show it ({key} slides the terminal down)"),
            None => "Built-in terminals: click one to show it".to_owned(),
        };
        row = row.push(Self::tipped_text(text(">_").size(11).color(c.muted).into(), hint, tooltip::Position::Top));
        for (i, tab) in self.term_tabs.iter().enumerate() {
            let cue = self.tab_cue(tab).map(|a| match a {
                Attention::Finished => c.success,
                Attention::Waiting => c.selected,
            });
            let badge = button(container(text(format!("{}", i + 1)).size(11)).padding([0, 5]).style(theme::badge(cue)))
                .on_press(Message::Term(TermMsg::Show(Some(tab.focused()))))
                .padding(0)
                .style(theme::flat);
            let badge: Element<'_, Message> =
                mouse_area(badge).on_middle_press(Message::Term(TermMsg::Close(tab.focused()))).into();
            row = row.push(match self.tab_tip(tab) {
                Some(tip) => Self::tipped(badge, tip, tooltip::Position::Top),
                None => badge,
            });
        }
        Some(row.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slides_ease_out_and_reverse_without_a_jump() {
        assert_eq!(slide_at(Duration::ZERO, true), 0.0);
        assert_eq!(slide_at(SLIDE, true), 1.0);
        assert_eq!(slide_at(SLIDE * 2, false), 0.0);
        // Eased out: more than half way at half the time.
        assert!(slide_at(SLIDE / 2, true) > 0.5);
        let now = Instant::now();
        let start = now - SLIDE / 4;
        let at = slide_at(now - start, true);
        let back = reversed_start(start, now);
        // Not equal (the easing isn't symmetric) but the same quarter done the other way.
        assert_eq!(now - back, SLIDE - SLIDE / 4);
        assert!(at > 0.0 && at < 1.0);
    }

    #[test]
    fn tooltip_paths_are_short() {
        let home = Some(r"C:\Users\me");
        assert_eq!(short_path(r"C:\Users\me", home, 48), "~");
        assert_eq!(short_path(r"C:\Users\me\Documents", home, 48), r"~\Documents");
        assert_eq!(short_path(r"c:\users\ME\x", home, 48), r"~\x");
        // Another user whose name starts the same isn't home.
        assert_eq!(short_path(r"C:\Users\mehmet\x", home, 48), r"C:\Users\mehmet\x");
        assert_eq!(short_path(r"C:\", home, 48), r"C:\");
        let long = r"C:\Users\me\AppData\Local\Temp\claude\05ab67c3903463b5\1c74aa48-2481\scratchpad\work";
        assert_eq!(short_path(long, home, 30), "~\\\u{2026}\\scratchpad\\work");
        assert_eq!(short_path(long, home, 34), "~\\\u{2026}\\1c74aa48-2481\\scratchpad\\work");
        assert!(short_path(long, home, 30).chars().count() <= 30);
        // A last folder longer than the room is kept whole.
        assert_eq!(short_path(r"D:\a\averyveryverylongname", None, 10), "D:\\\u{2026}\\averyveryverylongname");
        assert_eq!(short_path("/home/me/src/project", Some("/home/me"), 48), "~/src/project");
    }

    #[test]
    fn waiting_times() {
        assert_eq!(ago(Duration::from_secs(59)), "just now");
        assert_eq!(ago(Duration::from_secs(60)), "1 min");
        assert_eq!(ago(Duration::from_secs(59 * 60 + 59)), "59 min");
        assert_eq!(ago(Duration::from_secs(2 * 3600)), "2 h");
        assert_eq!(ago(Duration::from_secs(2 * 3600 + 5 * 60)), "2 h 5 min");
    }

    #[test]
    fn heights_stay_in_range() {
        assert_eq!(clamp_h(0.5), 0.5);
        assert_eq!(clamp_h(0.01), MIN_H);
        assert_eq!(clamp_h(2.0), MAX_H);
        assert_eq!(clamp_h(f32::NAN), DEFAULT_H);
    }
}
