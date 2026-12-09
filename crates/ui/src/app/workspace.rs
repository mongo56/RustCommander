//! The main windows (`NewWindow`, Ctrl+Shift+N): each has its own panels,
//! tabs, tool and edits in a `Workspace` (in `mod.rs`). `App::ws` holds one
//! per main window and reads as the current one, so the same code
//! (`self.ws.sides`) works on whichever window an event or a view is for.
//!
//! `update` makes the window of a `Message::Window` current (`in_window`)
//! and sends the messages its tasks produce back to that window (`routed`),
//! except the ones that belong to no window (`global`): those run in the
//! *home* window, the main window that last had the focus. Views and
//! titles make the drawn window current (a `Cell`, so `&self` will do).

use super::*;
use crate::session::MainWindowState;
use std::cell::Cell;
use std::ops::{Deref, DerefMut};

pub(super) struct Workspaces {
    list: Vec<Workspace>,
    /// Index of the current window's workspace in `list`.
    cur: Cell<usize>,
    /// The main window that last had the focus.
    home: window::Id,
}

impl Workspaces {
    pub(super) fn new(first: Workspace) -> Self {
        let home = first.id;
        Self { list: vec![first], cur: Cell::new(0), home }
    }

    fn index(&self, id: window::Id) -> Option<usize> {
        self.list.iter().position(|w| w.id == id)
    }

    /// Window `id` is a main window.
    pub(super) fn has(&self, id: window::Id) -> bool {
        self.index(id).is_some()
    }

    /// The main windows, first opened first.
    pub(super) fn ids(&self) -> Vec<window::Id> {
        self.list.iter().map(|w| w.id).collect()
    }

    pub(super) fn count(&self) -> usize {
        self.list.len()
    }

    pub(super) fn all(&self) -> impl Iterator<Item = &Workspace> {
        self.list.iter()
    }

    pub(super) fn get_mut(&mut self, id: window::Id) -> Option<&mut Workspace> {
        self.list.iter_mut().find(|w| w.id == id)
    }

    /// Makes window `id`'s workspace the current one (`false`: it has none).
    pub(super) fn select(&self, id: window::Id) -> bool {
        let Some(i) = self.index(id) else { return false };
        self.cur.set(i);
        true
    }

    pub(super) fn home(&self) -> window::Id {
        self.home
    }

    pub(super) fn set_home(&mut self, id: window::Id) {
        if self.has(id) {
            self.home = id;
        }
    }

    pub(super) fn select_home(&self) {
        self.select(self.home);
    }

    pub(super) fn add(&mut self, ws: Workspace) {
        self.list.push(ws);
    }

    /// Takes window `id`'s workspace out (never the last one); the home
    /// window becomes the current one, and another if it was `id`.
    pub(super) fn remove(&mut self, id: window::Id) -> Option<Workspace> {
        let i = self.index(id).filter(|_| self.list.len() > 1)?;
        let ws = self.list.remove(i);
        if self.home == id {
            self.home = self.list[0].id;
        }
        self.select_home();
        Some(ws)
    }
}

impl Deref for Workspaces {
    type Target = Workspace;

    fn deref(&self) -> &Workspace {
        &self.list[self.cur.get()]
    }
}

impl DerefMut for Workspaces {
    fn deref_mut(&mut self) -> &mut Workspace {
        &mut self.list[self.cur.get()]
    }
}

impl Workspace {
    /// A window's workspace with these panels, nothing in progress.
    pub(super) fn new(
        id: window::Id,
        sides: [Side; 2],
        active: usize,
        size: Size,
        tree: hotlist_tree::HotTree,
        split: f32,
        placement: Option<rc_platform::Placement>,
    ) -> Self {
        Self {
            sides,
            active: active.min(1),
            status: None,
            id,
            hwnd: None,
            window_width: size.width,
            window_height: size.height,
            last_click: None,
            last_tab_bar_click: None,
            dialog: None,
            dialog_focus: None,
            share_retry: None,
            tree,
            counts: Vec::new(),
            comparing: None,
            branching: None,
            path_edit: None,
            rename: None,
            quick_search: None,
            filter_edit: None,
            drag: None,
            sweep: None,
            list_h: Default::default(),
            dropped: Vec::new(),
            drop_right: false,
            mouse: Point::ORIGIN,
            split: split.clamp(0.0, 1.0),
            du_drag: None,
            split_drag: false,
            split_click: None,
            split_ghost: None,
            column_drag: None,
            column_click: None,
            hover: None,
            wheel_rest: 0.0,
            modifiers: keyboard::Modifiers::default(),
            focused: true,
            leaked_enter: false,
            thumbs: thumbs::Thumbs::default(),
            listings: HashMap::new(),
            git: Default::default(),
            git_gen: 0,
            restoring: HashSet::new(),
            nav: [None, None],
            screen: None,
            note_gen: 0,
            status_gen: 0,
            focus_new: None,
            term_drop: None,
            term_drop_keys: false,
            term_slide: None,
            term_drop_drag: false,
            focus_after_listing: Vec::new(),
            placement,
            quick_view: None,
        }
    }

    /// Its panels and place for the session.
    fn state(&self) -> MainWindowState {
        MainWindowState {
            width: self.window_width,
            height: self.window_height,
            active: self.active,
            split: self.split,
            left: side_state(&self.sides[0]),
            right: side_state(&self.sides[1]),
            window: self.placement.map(Into::into),
        }
    }
}

/// A side's tabs for the session.
pub(super) fn side_state(s: &Side) -> SideState {
    SideState { current: s.current, tabs: s.tabs.iter().map(TabState::from_panel).collect() }
}

/// A side with the tabs of `state` (or one on `fallback`), none listed yet:
/// their folders are listed on worker threads (`restore_tabs`), so the
/// window shows at once.
pub(super) fn restore_side(state: Option<&SideState>, fallback: Option<PathBuf>) -> Side {
    let tabs: Vec<Panel> = state.map(|s| s.tabs.iter().map(TabState::panel).collect()).unwrap_or_default();
    if tabs.is_empty() {
        let path = fallback.unwrap_or_else(|| PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" }));
        Side { tabs: vec![Panel::unlisted(path)], current: 0 }
    } else {
        let current = state.map_or(0, |s| s.current).min(tabs.len() - 1);
        Side { tabs, current }
    }
}

/// Messages that belong to no window: they run once, in the home window,
/// whichever window's work sent them (a job outlives the window it was
/// started in).
fn global(msg: &Message) -> bool {
    matches!(
        msg,
        Message::Window(..)
            | Message::Job(..)
            | Message::JobPause(_)
            | Message::JobCancel(_)
            | Message::Answer(..)
            | Message::UndoDone(_)
            | Message::DrivesChanged(_)
            | Message::DriveLabels(_)
            | Message::DriveIcons(_)
            | Message::IconRetry
            | Message::FsChanged(_)
            | Message::Term(_)
            | Message::ArchiveEdit(_)
            | Message::ToolPlaced(..)
            | Message::WindowReady(..)
            | Message::WindowPlaced(..)
            | Message::VirtualDropped(_)
            | Message::Quit(_)
            | Message::RenderStalled
    )
}

/// `task` with the messages it sends addressed to main window `id`, but
/// the global ones.
pub(super) fn routed(id: window::Id, task: Task<Message>) -> Task<Message> {
    task.map(move |m| if global(&m) { m } else { Message::Window(id, Box::new(m)) })
}

/// The settings of a main window of `size`; `visible: false` while it
/// still has to be put in its saved place.
pub fn main_window_settings(size: Size, visible: bool) -> window::Settings {
    window::Settings {
        size: Size::new(size.width.max(400.0), size.height.max(300.0)),
        min_size: Some(Size::new(640.0, 400.0)),
        icon: crate::icon::window_icon(),
        visible,
        // Windows 11: round the corners explicitly (the system default does for normal windows).
        #[cfg(windows)]
        platform_specific: window::settings::platform::PlatformSpecific {
            corner_preference: window::settings::platform::CornerPreference::Round,
            ..Default::default()
        },
        // Closing goes through the app so it can save the session.
        exit_on_close_request: false,
        ..Default::default()
    }
}

impl App {
    /// Runs `f` with main window `id` as the current one and routes the
    /// messages of its task back to it; the window current before is
    /// current again afterwards (the home window if that one closed).
    pub(super) fn switch_to(&mut self, id: window::Id, f: impl FnOnce(&mut App) -> Task<Message>) -> Task<Message> {
        let before = self.ws.id;
        if !self.ws.select(id) {
            return Task::none();
        }
        let task = f(self);
        if !self.ws.select(before) {
            self.ws.select_home();
        }
        routed(id, task)
    }

    /// `switch_to` from within another window's message: a new status or
    /// note in window `id` gets its timer too (`update_inner` sees only the
    /// current window's).
    pub(super) fn in_window(&mut self, id: window::Id, f: impl FnOnce(&mut App) -> Task<Message>) -> Task<Message> {
        self.switch_to(id, |app| {
            let mark = app.note_mark();
            let task = f(app);
            app.note_after(mark, task)
        })
    }

    /// Runs `f` in every main window (`switch_to`).
    pub(super) fn each_window(&mut self, mut f: impl FnMut(&mut App) -> Task<Message>) -> Task<Message> {
        let tasks: Vec<_> = self.ws.ids().into_iter().map(|id| self.switch_to(id, &mut f)).collect();
        Task::batch(tasks)
    }

    /// `f` holds for some main window (for the subscriptions).
    pub(super) fn any_window(&self, f: impl Fn(&App) -> bool) -> bool {
        let before = self.ws.id;
        let any = self.ws.ids().into_iter().any(|id| self.ws.select(id) && f(self));
        self.ws.select(before);
        any
    }

    /// `iced::widget::responsive` for the views. Its content is built during
    /// layout, maybe after another window's view made that one current, so
    /// it makes the window of this view current again first.
    pub(super) fn responsive<'a>(
        &'a self,
        f: impl Fn(Size) -> iced::Element<'a, Message> + 'a,
    ) -> iced::widget::Responsive<'a, Message> {
        let id = self.ws.id;
        iced::widget::responsive(move |size| {
            self.ws.select(id);
            f(size)
        })
    }

    /// The view of main window `id`; its messages come back addressed to it.
    pub(super) fn main_window_view(&self, id: window::Id) -> Option<iced::Element<'_, Message>> {
        if !self.ws.select(id) {
            return None;
        }
        Some(self.view().map(move |m| Message::Window(id, Box::new(m))))
    }

    /// `NewWindow`: another main window on the current one's folders (one
    /// tab a side), placed by the system.
    pub(super) fn new_window(&mut self) -> Task<Message> {
        let side = |s: &Side| Side { tabs: vec![TabState::from_panel(&s.tabs[s.current]).panel()], current: 0 };
        let sides = [side(&self.ws.sides[0]), side(&self.ws.sides[1])];
        let size = Size::new(self.ws.window_width, self.ws.window_height);
        let (active, split) = (self.ws.active, self.ws.split);
        let (id, open) = self.open_main_window(sides, active, size, split, None);
        open.chain(window::gain_focus(id))
    }

    /// The other main windows of the last session.
    pub(super) fn restore_windows(&mut self, windows: &[MainWindowState]) -> Task<Message> {
        let tasks: Vec<_> = windows
            .iter()
            .map(|w| {
                let sides = [restore_side(Some(&w.left), None), restore_side(Some(&w.right), None)];
                let size = Size::new(w.width, w.height);
                self.open_main_window(sides, w.active, size, w.split, w.window.map(Into::into)).1
            })
            .collect();
        Task::batch(tasks)
    }

    /// Opens a main window showing `sides` (their folders are listed in the
    /// background); hidden until it is put in `placement`, if given.
    fn open_main_window(
        &mut self,
        sides: [Side; 2],
        active: usize,
        size: Size,
        split: f32,
        placement: Option<rc_platform::Placement>,
    ) -> (window::Id, Task<Message>) {
        let hidden = cfg!(windows) && placement.is_some();
        let (id, open) = window::open(main_window_settings(size, !hidden));
        // The hotlist tree as in the current window.
        let t = &self.ws.tree;
        let tree = hotlist_tree::HotTree::new(t.shown, t.width, t.hide_left);
        let mut ws = Workspace::new(id, sides, active, size, tree, split, placement);
        ws.focused = false;
        self.ws.add(ws);
        let tabs = self.in_window(id, App::restore_tabs);
        let show = match placement {
            Some(p) if hidden => restore_window(id, p),
            _ => Task::none(),
        };
        (id, Task::batch([open.discard().chain(accept_drops(id)).chain(show), tabs]))
    }

    /// Closes the current main window (`CloseRequested`); the last one
    /// quits. Jobs started in it keep running.
    pub(super) fn close_window(&mut self) -> Task<Message> {
        if self.ws.count() == 1 {
            return self.request_quit();
        }
        let id = self.ws.id;
        self.stop_window_work();
        let focus = self.ws.remove(id).is_some().then(|| window::gain_focus(self.ws.home()));
        window::close(id).chain(focus.unwrap_or_else(Task::none))
    }

    /// Stops what the current window still has running on workers.
    fn stop_window_work(&mut self) {
        match &mut self.ws.screen {
            Some(Screen::Viewer(v)) => v.cancel_search(),
            Some(Screen::FileDiff(d)) => d.stop(),
            Some(Screen::Find(f)) => f.stop(),
            Some(Screen::DiskUsage(d)) => d.stop(),
            Some(Screen::Sync(s)) => s.stop(),
            _ => {}
        }
        if let Some((cancel, ..)) = &self.ws.comparing {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(b) = &self.ws.branching {
            b.stop();
        }
        for (_, cancel) in &self.ws.counts {
            cancel.store(true, Ordering::Relaxed);
        }
        self.ws.quick_view = None;
    }

    /// The other main windows for the session.
    pub(super) fn window_states(&self) -> Vec<MainWindowState> {
        self.ws.all().skip(1).map(Workspace::state).collect()
    }

    /// Reads where every main window is (before quitting).
    pub(super) fn read_window_places(&self) -> Task<Message> {
        Task::batch(self.ws.ids().into_iter().map(|id| {
            window::run(id, |h| rc_platform::window_placement(native_handle(h))).map(move |p| Message::WindowPlaced(id, p))
        }))
    }

    /// A main window's place was read (`read_window_places`).
    pub(super) fn window_placed(&mut self, id: window::Id, place: Option<rc_platform::Placement>) {
        if let Some(ws) = self.ws.get_mut(id).filter(|_| place.is_some()) {
            ws.placement = place;
        }
    }

    /// Files from another app dropped on a main window: handled in that one.
    pub(super) fn virtual_dropped(&mut self, drop: rc_platform::VirtualDrop) -> Task<Message> {
        let id = self.ws.all().find(|w| w.hwnd == Some(drop.window)).map_or(self.ws.home(), |w| w.id);
        self.in_window(id, |app| app.virtual_drop(drop))
    }
}

/// Lets main window `id` take drops of virtual files (it has to exist
/// first); its handle comes back as `Message::WindowReady`.
pub(super) fn accept_drops(id: window::Id) -> Task<Message> {
    window::run(id, |h| {
        let hwnd = native_handle(h);
        let _ = rc_platform::accept_virtual_drops(hwnd);
        hwnd
    })
    .map(move |hwnd| Message::WindowReady(id, hwnd))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_messages_go_back_to_their_window_but_global_ones() {
        assert!(global(&Message::Job(1, JobEvent::Progress(Progress::default()))));
        assert!(global(&Message::FsChanged(PathBuf::from("x"))));
        assert!(global(&Message::Quit(None)));
        assert!(!global(&Message::Listed(PathBuf::from("x"), 1, Ok(Vec::new()))));
        assert!(!global(&Message::NoteExpired(1)));
        assert!(!global(&Message::Run(Command::Copy)));
    }

    #[test]
    fn restored_sides_keep_their_tab_or_fall_back() {
        let state = SideState { current: 5, tabs: vec![TabState::from_panel(&Panel::unlisted("a")); 2] };
        let side = restore_side(Some(&state), None);
        assert_eq!((side.tabs.len(), side.current), (2, 1));
        let side = restore_side(None, Some(PathBuf::from("b")));
        assert_eq!((side.tabs.len(), side.tabs[0].path.clone()), (1, PathBuf::from("b")));
    }
}
