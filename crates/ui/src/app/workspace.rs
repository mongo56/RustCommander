//! The main windows' own state (`Workspace`, in `mod.rs`): `App::ws` holds
//! one per main window and reads as the current one, so the same code
//! (`self.ws.sides`) works on whichever window an event or a view is for.

use super::Workspace;
use std::cell::Cell;
use std::ops::{Deref, DerefMut};

pub(super) struct Workspaces {
    list: Vec<Workspace>,
    /// Index of the current window's workspace in `list`.
    cur: Cell<usize>,
}

impl Workspaces {
    pub(super) fn new(first: Workspace) -> Self {
        Self { list: vec![first], cur: Cell::new(0) }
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
