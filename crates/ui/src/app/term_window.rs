//! The terminal in a window of its own (`DetachTerminal`): the terminal tabs
//! and panes move out of the main window into a second one and back. The
//! terminals stay in `App` (`terms`, `term_tabs`); the second window is only
//! another view of them.
//!
//! While detached the main window shows no terminal (no `Screen::Term`, no
//! drop-down), so `shown_term` / `keys_term` name the detached window's
//! terminal, and everything that shows a terminal (F9, the drop-down key,
//! a new terminal, a script run in one) shows it there and raises that
//! window. Its events come in as `Message::Window` (see `subscription`).

use super::*;
use iced::widget::{center, opaque, stack};

/// The detached terminal window.
pub(in crate::app) struct TermWindow {
    pub(in crate::app) id: window::Id,
    /// The terminal shown there (focused in its tab; like `Screen::Term`).
    pub(in crate::app) term: u64,
    pub(in crate::app) size: Size,
    pub(in crate::app) focused: bool,
}

/// Its size when it opens: most of the main window's.
fn first_size(main: Size) -> Size {
    Size::new((main.width * 0.8).clamp(MIN_SIZE.width, 1400.0), (main.height * 0.7).clamp(MIN_SIZE.height, 900.0))
}

const MIN_SIZE: Size = Size { width: 400.0, height: 200.0 };

/// The detached window's AppUserModelID: a taskbar button of its own.
const APP_ID: &str = "RustCommander.Terminal";

impl App {
    /// The window terminals are drawn in has the focus (the detached one
    /// while detached, else the main window).
    pub(in crate::app) fn term_area_focused(&self) -> bool {
        self.term_win.as_ref().map_or(self.ws.focused, |w| w.focused)
    }

    /// The size of the area terminals are drawn in.
    pub(in crate::app) fn term_area(&self) -> Size {
        self.term_win.as_ref().map_or(Size::new(self.ws.window_width, self.ws.window_height), |w| w.size)
    }

    /// The window terminals are drawn in.
    pub(in crate::app) fn term_area_window(&self) -> window::Id {
        self.term_win.as_ref().map_or(self.ws.id, |w| w.id)
    }

    /// `DetachTerminal`: the terminals into a window of their own, or back
    /// into the main window.
    pub(in crate::app) fn toggle_detach(&mut self) -> Task<Message> {
        if self.term_win.is_some() {
            return self.dock_term();
        }
        self.leave_edits();
        self.term_detach_next = false;
        let mut task = Task::none();
        if self.terms.is_empty() {
            task = self.new_term();
        }
        let Some(term) = self
            .shown_term()
            .or(self.term_last)
            .filter(|&id| self.term(id).is_some())
            .or(self.terms.first().map(|t| t.id))
        else {
            return task;
        };
        // Out of the main window.
        if self.ws.screen.term().is_some() {
            self.ws.screen = None;
        }
        self.ws.term_drop = None;
        self.ws.term_slide = None;
        self.ws.term_drop_keys = false;
        let size = first_size(Size::new(self.ws.window_width, self.ws.window_height));
        // Hidden until it has its taskbar button and its place.
        let (id, open) = window::open(window::Settings {
            size,
            min_size: Some(MIN_SIZE),
            visible: false,
            icon: crate::icon::terminal_icon(),
            #[cfg(windows)]
            platform_specific: window::settings::platform::PlatformSpecific {
                corner_preference: window::settings::platform::CornerPreference::Round,
                ..Default::default()
            },
            // Closing it docks the terminals (`window_event`).
            exit_on_close_request: false,
            ..Default::default()
        });
        self.term_win = Some(TermWindow { id, term, size, focused: false });
        self.focus_term(term);
        self.sync_term_visible();
        let place = self.term_win_place;
        let shown = open.then(move |id| {
            let own_button =
                window::run(id, |h| rc_platform::set_window_app_id(crate::app::native_handle(h), APP_ID)).discard();
            let show = match place {
                Some(p) => crate::app::restore_window(id, p),
                None => window::set_mode(id, window::Mode::Windowed),
            };
            own_button.chain(show).chain(window::gain_focus(id))
        });
        Task::batch([task, shown])
    }

    /// Reads where window `id` (the detached one) is, for the session.
    pub(in crate::app) fn read_term_win_place(&self, id: window::Id) -> Task<Message> {
        window::run(id, |h| rc_platform::window_placement(crate::app::native_handle(h)))
            .map(|place| Message::Term(TermMsg::WindowPlaced(place)))
    }

    /// Closes the detached window `id` (its place is kept first); the main
    /// window gets the focus.
    fn close_term_window(&self, id: window::Id) -> Task<Message> {
        self.read_term_win_place(id).chain(window::close(id)).chain(window::gain_focus(self.ws.id))
    }

    /// The terminals back into the main window (shown in the whole window
    /// unless another tool shows there); the detached window closes.
    pub(in crate::app) fn dock_term(&mut self) -> Task<Message> {
        let Some(w) = self.term_win.take() else { return Task::none() };
        if self.ws.screen.is_none() && self.term(w.term).is_some() {
            self.show_term(w.term);
        } else {
            self.sync_term_visible();
        }
        self.close_term_window(w.id)
    }

    /// After every update: the detached window closes with its last
    /// terminal, and is raised when something was shown in it.
    pub(in crate::app) fn after_update(&mut self, task: Task<Message>) -> Task<Message> {
        let raise = std::mem::take(&mut self.raise_term_win);
        // Detached at the last quit: the first terminal goes into its own window.
        if self.term_detach_next && self.term_win.is_none() && !self.terms.is_empty() {
            return Task::batch([task, self.toggle_detach()]);
        }
        let Some(w) = &self.term_win else { return task };
        if self.terms.is_empty() {
            let id = w.id;
            self.term_win = None;
            return Task::batch([task, self.close_term_window(id)]);
        }
        if raise && !w.focused {
            return Task::batch([task, window::gain_focus(w.id)]);
        }
        task
    }

    /// Shows terminal `id` in the detached window and raises it.
    pub(in crate::app) fn show_detached(&mut self, id: u64) {
        if !self.focus_term(id) {
            return;
        }
        if let Some(w) = &mut self.term_win {
            w.term = id;
        }
        self.raise_term_win = true;
        self.sync_term_visible();
    }

    /// The panels: from the detached window, the main window gets the focus.
    pub(in crate::app) fn focus_main(&self) -> Task<Message> {
        window::gain_focus(self.ws.id)
    }

    /// An event from a window other than the main one.
    pub(in crate::app) fn window_event(&mut self, id: window::Id, msg: Message) -> Task<Message> {
        let Some(w) = self.term_win.as_mut().filter(|w| w.id == id) else { return Task::none() };
        match msg {
            Message::Key(key, physical, mods, text, captured) => {
                return self.on_key_in(true, key, physical, mods, text, captured);
            }
            // Shared with the main window.
            Message::KeyReleased(_) | Message::Modifiers(_) => return self.update(msg),
            Message::WindowFocused => {
                w.focused = true;
                self.term_looked_at();
                self.sync_term_focus();
            }
            Message::WindowUnfocused => {
                w.focused = false;
                self.sync_term_focus();
            }
            Message::Resized(size) if size.width > 0.0 && size.height > 0.0 => w.size = size,
            Message::CloseRequested if self.config.terminal_window_close_ends => {
                // Asks first while programs run; the window goes with the last one.
                let ids = self.terms.iter().map(|t| t.id).collect();
                self.request_close_terms(ids);
            }
            Message::CloseRequested => return self.dock_term(),
            // Paths dropped on it are typed into the terminal; one drop sends
            // an event per file: type them together once they're all in.
            Message::FileDropped(path) => {
                self.term_win_dropped.push(path);
                if self.term_win_dropped.len() == 1 {
                    return window::run(id, |_| ()).map(|()| Message::Term(TermMsg::WindowDrop));
                }
            }
            _ => {}
        }
        Task::none()
    }

    /// The paths dropped on the detached window (`window_event`); it comes
    /// to the front (the drop leaves the source app there).
    pub(in crate::app) fn window_drop(&mut self) -> Task<Message> {
        let sources = std::mem::take(&mut self.term_win_dropped);
        let Some(w) = self.term_win.as_ref().filter(|_| !sources.is_empty()) else { return Task::none() };
        let id = w.id;
        self.term_drop(&sources);
        window::gain_focus(id)
    }

    /// The detached window's view: the tabs and the shown terminal's tab,
    /// with a terminal's close question over it.
    pub(in crate::app) fn term_window_view(&self) -> Element<'_, Message> {
        let Some(w) = &self.term_win else { return sized_space(Length::Fill, Length::Fill).into() };
        let base: Element<'_, Message> = container(self.term_view(w.term))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(filled(theme::c().bg))
            .into();
        match &self.ws.dialog {
            Some(d @ Dialog::CloseTerm { .. }) => {
                stack![base, opaque(center(self.dialog_view(d)).style(theme::backdrop))].into()
            }
            _ => base,
        }
    }

    /// The title of window `id`.
    pub fn window_title(&self, id: window::Id) -> String {
        if let Some(title) = self.tool_window_title(id) {
            return title;
        }
        match &self.term_win {
            Some(w) if w.id == id => match self.term(w.term).map(super::drop::tab_label) {
                Some(label) => format!("{label} - RustCommander Terminal"),
                None => "RustCommander Terminal".to_owned(),
            },
            _ => "RustCommander".to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_size_is_most_of_the_main_window_within_bounds() {
        assert_eq!(first_size(Size::new(1000.0, 800.0)), Size::new(800.0, 560.0));
        assert_eq!(first_size(Size::new(300.0, 100.0)), MIN_SIZE);
        assert_eq!(first_size(Size::new(4000.0, 3000.0)), Size::new(1400.0, 900.0));
    }
}
