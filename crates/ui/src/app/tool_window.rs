//! Tools in windows of their own (`DetachViewer`; any `Screen` can live in
//! one). Each window holds its tool as a `Screen` (`App::tool_windows`, by
//! window id), so several can be open at once, next to the panels.
//!
//! The tools' code works on `Workspace::screen`. To handle an event of a tool
//! window, `in_tool_window` swaps that window's tool (and its pointer
//! position and note timer) into `screen`, runs the usual handler, and swaps
//! it back; the tool's own messages its tasks send later (`routed`) come back
//! as `Message::Window` to the same window. The tool's sizes come from its
//! window (`tool_window_size`), and its widgets get ids of their own (iced
//! runs widget operations in every window).

use super::*;
use crate::theme::sized_space;
use iced::widget::container;
use iced::{Element, Length};

/// A tool's window of its own.
pub(in crate::app) struct ToolWindow {
    /// The tool (`None` only while it is swapped into `Workspace::screen`, or
    /// once it closed).
    pub(in crate::app) screen: Option<Screen>,
    /// Its kind, for the window's saved place (`App::tool_places`).
    kind: &'static str,
    pub(in crate::app) size: Size,
    /// The pointer over it (`Workspace::mouse` while swapped in).
    mouse: Point,
    focused: bool,
    /// The tool's note timer (`Workspace::note_gen` while swapped in).
    note_gen: u32,
}

const MIN_SIZE: Size = Size { width: 400.0, height: 250.0 };

/// Its size when it opens without a saved place: most of the main window's.
fn first_size(main: Size) -> Size {
    Size::new((main.width * 0.8).clamp(MIN_SIZE.width, 1400.0), (main.height * 0.85).clamp(MIN_SIZE.height, 1000.0))
}

/// The kind of tool `screen` is, the key of its window's saved place.
fn kind(screen: &Screen) -> &'static str {
    match screen {
        Screen::Viewer(_) => "viewer",
        Screen::FileDiff(_) => "diff",
        _ => "tool",
    }
}

/// Messages a tool's tasks send to the tool itself (results of its
/// workers, timers): in a tool window they must go back to that window.
fn tool_bound(msg: &Message) -> bool {
    matches!(msg, Message::Viewer(_) | Message::FileDiff(_) | Message::NoteExpired(_))
}

/// `task` with the tool-bound messages it sends addressed to window `id`.
fn routed(id: window::Id, task: Task<Message>) -> Task<Message> {
    task.map(move |m| if tool_bound(&m) { Message::Window(id, Box::new(m)) } else { m })
}

impl App {
    /// The size of tool window `id` (`None`, or not a tool window: `None`).
    pub(in crate::app) fn tool_window_size(&self, id: Option<window::Id>) -> Option<Size> {
        id.and_then(|id| self.tool_windows.get(&id)).map(|w| w.size)
    }

    /// Some viewer, over the panels or in a window of its own, matches `f`
    /// (for the subscriptions that feed viewers mouse events).
    pub(in crate::app) fn any_viewer(&self, f: impl Fn(&viewer::Viewer) -> bool) -> bool {
        self.ws.screen.viewer().is_some_and(&f) || self.tool_windows.values().any(|w| w.screen.viewer().is_some_and(&f))
    }

    /// `DetachViewer`: the open viewer into a window of its own (the panels
    /// show again); from the panels, the cursor file in a new viewer window.
    pub(in crate::app) fn detach_viewer(&mut self) -> Task<Message> {
        if self.tool_window.is_some() {
            return Task::none();
        }
        let load = match self.ws.screen {
            Some(Screen::Viewer(_)) => Task::none(),
            None => self.open_viewer(),
            Some(_) => return Task::none(),
        };
        let Some(v) = self.ws.screen.take_viewer() else { return load };
        self.open_tool_window(Screen::Viewer(Box::new(v)), load)
    }

    /// F3: the viewer over the panels, or in a window (setting `viewer_in_window`).
    pub(in crate::app) fn view_file(&mut self) -> Task<Message> {
        if self.config.viewer_in_window { self.detach_viewer() } else { self.open_viewer() }
    }

    /// Opens a window showing `screen`; `task` is the tool's pending work
    /// (its messages go to the new window).
    pub(in crate::app) fn open_tool_window(&mut self, mut screen: Screen, task: Task<Message>) -> Task<Message> {
        let kind = kind(&screen);
        // Where the last one of its kind was, unless one is open there now.
        let place = self.tool_places.get(kind).copied().filter(|_| !self.tool_windows.values().any(|w| w.kind == kind));
        let size = first_size(Size::new(self.ws.window_width, self.ws.window_height));
        let (id, open) = window::open(window::Settings {
            size,
            min_size: Some(MIN_SIZE),
            // Hidden until it is in its place.
            visible: false,
            icon: crate::icon::window_icon(),
            #[cfg(windows)]
            platform_specific: window::settings::platform::PlatformSpecific {
                corner_preference: window::settings::platform::CornerPreference::Round,
                ..Default::default()
            },
            exit_on_close_request: false,
            ..Default::default()
        });
        let mut restore = Task::none();
        match &mut screen {
            Screen::Viewer(v) => {
                v.window = Some(id);
                restore = v.restore_scroll();
            }
            Screen::FileDiff(d) => d.window = Some(id),
            _ => {}
        }
        let w = ToolWindow { screen: Some(screen), kind, size, mouse: Point::ORIGIN, focused: false, note_gen: 0 };
        self.tool_windows.insert(id, w);
        let shown = open.then(move |id| {
            let show = match place {
                Some(p) => crate::app::restore_window(id, p),
                None => window::set_mode(id, window::Mode::Windowed),
            };
            show.chain(window::gain_focus(id))
        });
        Task::batch([routed(id, task), shown.chain(routed(id, restore))])
    }

    /// Runs `f` with tool window `id`'s tool as `self.ws.screen` (see the
    /// module doc); closes the window when its tool closed.
    fn in_tool_window(&mut self, id: window::Id, f: impl FnOnce(&mut App) -> Task<Message>) -> Task<Message> {
        if self.tool_window == Some(id) {
            return f(self);
        }
        if self.tool_window.is_some() {
            return Task::none();
        }
        let Some(w) = self.tool_windows.get_mut(&id) else { return Task::none() };
        std::mem::swap(&mut self.ws.screen, &mut w.screen);
        std::mem::swap(&mut self.ws.mouse, &mut w.mouse);
        std::mem::swap(&mut self.ws.note_gen, &mut w.note_gen);
        self.tool_window = Some(id);
        let mark = self.note_mark();
        let task = f(self);
        let task = self.note_after(mark, task);
        self.tool_window = None;
        // (Tool windows are only removed outside of this swap.)
        let w = self.tool_windows.get_mut(&id).expect("tool window kept while swapped in");
        std::mem::swap(&mut self.ws.screen, &mut w.screen);
        std::mem::swap(&mut self.ws.mouse, &mut w.mouse);
        std::mem::swap(&mut self.ws.note_gen, &mut w.note_gen);
        let task = routed(id, task);
        if w.screen.is_none() {
            return Task::batch([task, self.close_tool_window(id)]);
        }
        task
    }

    /// Closes tool window `id` and its tool (its place is kept first); the
    /// main window gets the focus.
    fn close_tool_window(&mut self, id: window::Id) -> Task<Message> {
        let Some(mut w) = self.tool_windows.remove(&id) else { return Task::none() };
        match &mut w.screen {
            Some(Screen::Viewer(v)) => v.cancel_search(),
            Some(Screen::FileDiff(d)) => d.stop(),
            _ => {}
        }
        self.read_tool_place(id, w.kind).chain(window::close(id)).chain(window::gain_focus(self.ws.id))
    }

    /// Reads where tool window `id` is, for the session.
    fn read_tool_place(&self, id: window::Id, kind: &'static str) -> Task<Message> {
        window::run(id, |h| rc_platform::window_placement(crate::app::native_handle(h)))
            .map(move |place| Message::ToolPlaced(kind, place))
    }

    /// Reads the places of all tool windows (before quitting).
    pub(in crate::app) fn read_tool_places(&self) -> Task<Message> {
        Task::batch(self.tool_windows.iter().map(|(&id, w)| self.read_tool_place(id, w.kind)))
    }

    /// A tool window's place was read.
    pub(in crate::app) fn tool_placed(&mut self, kind: &'static str, place: Option<rc_platform::Placement>) {
        if let Some(p) = place {
            self.tool_places.insert(kind.to_owned(), p);
        }
    }

    /// An event of tool window `id` (`window_event`).
    pub(in crate::app) fn tool_window_event(&mut self, id: window::Id, msg: Message) -> Task<Message> {
        let Some(w) = self.tool_windows.get_mut(&id) else { return Task::none() };
        match msg {
            Message::Key(key, physical, mods, text, captured) => {
                let named = match &key {
                    keyboard::Key::Named(n) => Some(*n),
                    _ => None,
                };
                // A key held while the window was focused comes first (see `on_key_in`).
                if !w.focused || named.is_some_and(is_modifier_key) {
                    return Task::none();
                }
                self.in_tool_window(id, |app| app.screen_key(named, &key, &physical, mods, text, captured))
            }
            Message::KeyReleased(_) | Message::Modifiers(_) => self.update(msg),
            Message::WindowFocused => {
                w.focused = true;
                Task::none()
            }
            Message::WindowUnfocused => {
                w.focused = false;
                Task::none()
            }
            Message::Resized(size) => {
                if size.width > 0.0 && size.height > 0.0 {
                    w.size = size;
                }
                Task::none()
            }
            Message::CloseRequested => self.close_tool_window(id),
            Message::MouseMoved(p) => {
                w.mouse = p;
                self.in_tool_window(id, App::viewer_mouse_moved)
            }
            Message::MouseUp(false) => self.in_tool_window(id, |app| {
                app.viewer_release();
                Task::none()
            }),
            // Not for tools: dropped files, the mouse's back/forward buttons.
            Message::MouseUp(true)
            | Message::FileDropped(_)
            | Message::Hovered
            | Message::HoverLeft
            | Message::Run(Command::HistoryBack | Command::HistoryForward) => Task::none(),
            // The tool's own messages (from its view and tasks).
            msg => self.in_tool_window(id, |app| app.handle(msg)),
        }
    }

    /// The view of tool window `id`; its messages come back addressed to it.
    pub(in crate::app) fn tool_window_view(&self, id: window::Id) -> Element<'_, Message> {
        let view = match self.tool_windows.get(&id).and_then(|w| w.screen.as_ref()) {
            Some(Screen::Viewer(v)) => self.viewer_view(v),
            Some(Screen::FileDiff(d)) => self.file_diff_view(d),
            _ => sized_space(Length::Fill, Length::Fill).into(),
        };
        let view: Element<'_, Message> = container(view).width(Length::Fill).height(Length::Fill).into();
        view.map(move |m| Message::Window(id, Box::new(m)))
    }

    /// The title of tool window `id`.
    pub(in crate::app) fn tool_window_title(&self, id: window::Id) -> Option<String> {
        let w = self.tool_windows.get(&id)?;
        Some(match &w.screen {
            Some(Screen::Viewer(v)) => format!("{} - RustCommander Viewer", v.file_name()),
            Some(Screen::FileDiff(d)) => format!("{} - RustCommander Compare", d.title()),
            _ => "RustCommander".to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_size_is_most_of_the_main_window_within_bounds() {
        assert_eq!(first_size(Size::new(1000.0, 800.0)), Size::new(800.0, 680.0));
        assert_eq!(first_size(Size::new(300.0, 100.0)), MIN_SIZE);
        assert_eq!(first_size(Size::new(4000.0, 3000.0)), Size::new(1400.0, 1000.0));
    }

    #[test]
    fn only_tool_messages_are_routed_to_the_window() {
        assert!(tool_bound(&Message::NoteExpired(1)));
        assert!(tool_bound(&Message::Viewer(viewer::ViewerMsg::Find)));
        assert!(!tool_bound(&Message::WindowFocused));
        assert!(!tool_bound(&Message::Run(Command::View)));
    }
}
