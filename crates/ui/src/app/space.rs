//! Free disk space of the panels' volumes.

use super::*;

impl App {
    /// (free, total) for the volume holding `path`: only what `remote_space`
    /// last read (asking the disk here would stall drawing while a server,
    /// a network share or a sleeping disk answers). `space_check` keeps the
    /// visible panels' values fresh.
    pub(in crate::app) fn disk_space(&self, path: &Path) -> Option<(u64, u64)> {
        let key = match remote::split(path) {
            Some((key, _)) => PathBuf::from(key),
            None if mtp::is_mtp(path) => mtp::space_key(path)?,
            None => space_root(path)?,
        };
        self.disk.borrow().get(&key).and_then(|(_, space)| *space)
    }

    /// After each update: reads the free space of the visible panels'
    /// volumes again once it is a few seconds old.
    pub(in crate::app) fn space_check(&self) -> Task<Message> {
        Task::batch((0..2).map(|side| self.space_if_stale(&self.panel(side).path)))
    }

    /// `remote_space` for a local or network folder whose free space is
    /// older than a few seconds (or was never read).
    fn space_if_stale(&self, path: &Path) -> Task<Message> {
        let Some(root) = space_root(path) else { return Task::none() };
        if self.disk.borrow().get(&root).is_some_and(|(at, _)| at.elapsed() < Duration::from_secs(5)) {
            return Task::none();
        }
        // One read at a time: a drive that doesn't answer gets no pile of
        // waiting threads.
        if !self.space_reading.borrow_mut().insert(root) {
            return Task::none();
        }
        remote_space(path)
    }

    /// After something changed the disks: reads the free space of both
    /// panels' volumes (or servers) again, keeping the old values shown
    /// until the new ones arrive.
    pub(super) fn read_space_again(&mut self) {
        for side in 0..2 {
            let task = remote_space(&self.panel(side).path);
            self.deferred.push(task);
        }
    }
}
