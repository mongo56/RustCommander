//! Paste of virtual items (from [`Job::PasteVirtual`]).

use super::*;

/// One item of [`Job::PasteVirtual`]'s source.
pub(super) struct VirtualItem {
    pub(super) name: String,
    pub(super) is_dir: bool,
    pub(super) size: Option<u64>,
    pub(super) modified: Option<SystemTime>,
}

/// A pasted item's name (`dir\sub\file.txt` or with `/`) as a relative
/// path, or `None` if it would leave the target folder or isn't a plain
/// name (a drive, `..`, `:` for alternate data streams).
pub(super) fn safe_relative(name: &str) -> Option<PathBuf> {
    let mut path = PathBuf::new();
    for part in name.split(['\\', '/']) {
        if part.is_empty() || part == "." || part == ".." || part.contains([':', '\0']) {
            return None;
        }
        path.push(part);
    }
    (!path.as_os_str().is_empty()).then_some(path)
}

impl Runner<'_> {
    /// [`Job::PasteVirtual`]: reads the clipboard or the drop `drop` here,
    /// on the worker thread (its data object stays on the thread that
    /// opened it).
    pub(super) fn paste_virtual(&mut self, target: &Path, drop: Option<u64>) {
        #[cfg(windows)]
        {
            let files = match drop {
                None => rc_platform::VirtualFiles::from_clipboard(),
                Some(id) => rc_platform::VirtualFiles::from_drop(id),
            };
            let mut files = match files {
                Ok(Some(files)) => files,
                Ok(None) if drop.is_some() => {
                    self.fail_msg(target, "The dropped files are no longer available");
                    return;
                }
                Ok(None) => {
                    self.fail_msg(target, "No files on the clipboard");
                    return;
                }
                Err(e) => {
                    self.fail(target, e);
                    return;
                }
            };
            let items: Vec<VirtualItem> = files
                .items()
                .iter()
                .map(|i| VirtualItem { name: i.name.clone(), is_dir: i.is_dir, size: i.size, modified: i.modified })
                .collect();
            self.paste_items(target, &items, &mut |i| files.open(i));
            // A drop's source learns whether it went through (only ever as a copy).
            let ok = self.outcome.errors.is_empty() && self.alive();
            files.finish(ok);
        }
        #[cfg(not(windows))]
        {
            let _ = drop;
            self.fail_msg(target, "Pasting these files is not available on this platform");
        }
    }

    /// Writes `items` (relative names, folders before their contents) into
    /// `target`, reading file `i` from `open(i)`. Asks before replacing a
    /// file; a file that comes out shorter than its stated size is an
    /// error and removed (a remote desktop connection can drop midway).
    pub(super) fn paste_items<'r>(
        &mut self,
        target: &Path,
        items: &[VirtualItem],
        open: &mut dyn FnMut(usize) -> io::Result<Box<dyn Read + 'r>>,
    ) {
        self.progress.total_items = items.len() as u64;
        self.progress.total_bytes = items.iter().filter(|i| !i.is_dir).filter_map(|i| i.size).sum();
        self.report(true);
        // Folders made here, to get their dates once their files are in.
        let mut made = Vec::new();
        for (index, item) in items.iter().enumerate() {
            if !self.alive() {
                break;
            }
            let Some(rel) = safe_relative(&item.name) else {
                self.fail_msg(&target.join(&item.name), "Not a valid file name here");
                continue;
            };
            let dst = target.join(&rel);
            self.progress.current = Some(rel.clone());
            let existing = fs::symlink_metadata(&dst);
            if item.is_dir {
                match existing {
                    Ok(m) if !m.is_dir() => {
                        self.fail_msg(&dst, "A file with this name already exists");
                    }
                    Ok(_) => self.item_done(0),
                    Err(_) => match fs::create_dir_all(&dst) {
                        Ok(()) => {
                            if let Some(m) = item.modified {
                                made.push((dst, m));
                            }
                            self.item_done(0)
                        }
                        Err(e) => {
                            self.fail(&dst, e);
                        }
                    },
                }
                continue;
            }
            let size = item.size.unwrap_or(0);
            if let Ok(dst_meta) = existing {
                if dst_meta.is_dir() {
                    self.fail_msg(&dst, "A folder with this name already exists");
                    continue;
                }
                match self.resolve(&rel, (size, item.modified), &dst, stat_of(&dst_meta)) {
                    Resolution::Overwrite => {}
                    Resolution::Cancel => {
                        self.control.cancel();
                        break;
                    }
                    _ => {
                        self.outcome.skipped += 1;
                        self.item_done(size);
                        continue;
                    }
                }
            } else if let Some(parent) = dst.parent() {
                if let Err(e) = fs::create_dir_all(parent) {
                    self.fail(parent, e);
                    continue;
                }
            }
            let before = self.progress.done_bytes;
            let result = open(index).and_then(|mut input| self.write_out(&mut *input, &dst, item.modified, None));
            let written = self.progress.done_bytes - before;
            let result = result.and_then(|done| match item.size {
                Some(want) if done && written < want => {
                    let _ = fs::remove_file(&dst);
                    Err(io::Error::other(format!("Only {written} of {want} bytes arrived")))
                }
                _ => Ok(done),
            });
            match result {
                Ok(true) => self.item_done(0),
                Ok(false) => break,
                Err(e) => {
                    // Count the file as gone through, so the bar stays right.
                    self.progress.done_bytes = before + size.max(written);
                    self.fail(&dst, e);
                }
            }
        }
        for (dir, modified) in made.iter().rev() {
            let _ = set_dir_modified(dir, *modified);
        }
    }
}
