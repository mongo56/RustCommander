//! System icons for files and drives.

use super::*;

impl App {
    /// System icon for a path, cached.
    pub(in crate::app) fn icon(&self, path: &Path, is_dir: bool) -> Option<image::Handle> {
        if let Some(icon) = self.net_icon(path) {
            return icon;
        }
        self.icon_by_key(rc_platform::icon_key(path, is_dir), path, is_dir)
    }

    /// System icon for a listed entry, cached; a program's own icon is
    /// read again once the file changes (see [`entry_icon_key`]).
    pub(super) fn entry_icon(&self, entry: &Entry) -> Option<image::Handle> {
        if let Some(icon) = Some(entry).filter(|e| !e.is_parent()).and_then(|e| self.net_icon(&e.path)) {
            return icon;
        }
        self.icon_by_key(entry_icon_key(entry), &entry.path, entry.is_dir())
    }

    /// The icon of the Network list (the globe), a computer (`\\server`) or a
    /// share root (`\\server\share`), cached; `None` for other paths. Shell
    /// stock icons: asking the shell about the share itself would reach out
    /// to the server on the UI thread.
    fn net_icon(&self, path: &Path) -> Option<Option<image::Handle>> {
        if vfs::is_network(path) {
            return Some(Some(network::globe_icon()));
        }
        if mtp::is_list(path) || mtp::is_device(path) {
            return Some(Some(devices::phone_icon()));
        }
        let kind = net_icon_kind(path)?;
        let key = format!("stock:{kind:?}");
        if let Some(handle) = self.icons.borrow().get(&key) {
            return Some(handle.clone());
        }
        let handle =
            rc_platform::stock_icon(kind).map(|icon| image::Handle::from_rgba(icon.width, icon.height, icon.rgba));
        self.icons.borrow_mut().insert(key, handle.clone());
        Some(handle)
    }

    fn icon_by_key(&self, key: String, path: &Path, is_dir: bool) -> Option<image::Handle> {
        if let Some(handle) = self.icons.borrow().get(&key) {
            return handle.clone();
        }
        // A drive's icon may ask the drive (a server, a disk spinning up):
        // only the worker reads it (`read_drive_icons`), never the drawing.
        if key.starts_with("drive:") {
            return None;
        }
        // A failed read isn't final (the shell can fail while busy, e.g. at
        // startup): retry it on a later render, but not on every one.
        let tries = match self.icon_failed.borrow().get(&key) {
            Some(&(at, tries)) if tries >= ICON_TRIES || at.elapsed() < ICON_RETRY => return None,
            Some(&(_, tries)) => tries,
            None => 0,
        };
        let handle = rc_platform::file_icon(path, is_dir)
            .map(|icon| image::Handle::from_rgba(icon.width, icon.height, icon.rgba));
        if handle.is_some() {
            self.icon_failed.borrow_mut().remove(&key);
            self.icons.borrow_mut().insert(key, handle.clone());
        } else {
            self.icon_failed.borrow_mut().insert(key, (Instant::now(), tries + 1));
        }
        handle
    }

    /// Schedules a re-render while failed icon reads have tries left (and
    /// were tried lately: an icon scrolled out of view isn't read again).
    pub(in crate::app) fn icon_retry_check(&mut self) -> Task<Message> {
        let pending = |&(at, tries): &(Instant, u8)| tries < ICON_TRIES && at.elapsed() < ICON_RETRY * 4;
        if self.icon_retry || !self.icon_failed.borrow().values().any(pending) {
            return Task::none();
        }
        self.icon_retry = true;
        delayed(ICON_RETRY, Message::IconRetry)
    }
}
