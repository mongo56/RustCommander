//! Copying onto phones (`mtp:`, [`crate::mtp`]), and moving and renaming on
//! them. (Deleting there goes through the phone's [`Vfs`] like on servers,
//! deepest first: `delete_on_server`; copying off a phone is an extract.)
//!
//! MTP needs a file's size before its data and keeps no partial files: each
//! file is created from a reader that counts the progress and fails once the
//! job is cancelled, and then the phone keeps nothing of it. An existing
//! file is replaced by deleting it first (conflicts are asked as for local
//! copies). Files from anywhere but a local folder (another folder or phone,
//! a server, an archive) are downloaded to a temp file first, like between
//! servers. A phone takes no dates from here: a copy is dated when it was
//! made.

use super::*;
use crate::mtp::{self, PhoneFs};

/// Whether `t`, moved, is a rename on a phone: within one folder of it.
pub(super) fn phone_rename(t: &Transfer) -> bool {
    mtp::same_device(&t.src, &t.dst)
        && match (mtp::parent(&t.src), mtp::parent(&t.dst)) {
            (Some((a, _)), Some((b, _))) => a.as_os_str().eq_ignore_ascii_case(b.as_os_str()),
            _ => false,
        }
}

/// What an upload reads from: the file's data, counted as progress. Fails
/// once the job is cancelled (the phone then drops the file).
struct Feed<'a, 'r> {
    runner: &'a mut Runner<'r>,
    input: &'a mut dyn Read,
}

impl Read for Feed<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.runner.alive() {
            return Err(io::Error::other("Cancelled"));
        }
        let n = self.input.read(buf)?;
        self.runner.progress.done_bytes += n as u64;
        self.runner.report(false);
        Ok(n)
    }
}

impl Runner<'_> {
    /// Copies or moves files and folders onto a phone (the transfers'
    /// destinations are inside a storage of one). Conflicts are asked file
    /// by file; a moved source is deleted once all of it arrived. A move
    /// within one folder of the phone is a rename.
    pub(super) fn copy_onto_phone(&mut self, transfers: &[Transfer], is_move: bool) {
        let Some(first) = transfers.first() else { return };
        let phone = match mtp::open_phone(&first.dst) {
            Ok(phone) => phone,
            Err(e) => {
                self.fail(&first.dst, e);
                return;
            }
        };
        if !phone.writable() {
            self.fail_msg(&first.dst, "The phone allows reading only (allow file transfer on it, then refresh)");
            return;
        }
        // For files that aren't local, one at a time; removed at the end.
        let mut relay: Option<Stage> = None;
        for t in transfers {
            if !self.alive() {
                return;
            }
            self.progress.current = Some(t.src.clone());
            if is_move && phone_rename(t) {
                self.rename_on_phone(&t.src, &t.dst);
                continue;
            }
            // A folder typed as the target may not exist yet.
            if let Some((parent, _)) = mtp::parent(&t.dst).filter(|(p, _)| mtp::in_storage(p)) {
                let made = phone.stat(&parent).and_then(|found| match found {
                    Some(_) => Ok(()),
                    None => make_dirs_on_server(phone.as_ref(), &parent),
                });
                if let Err(e) = made {
                    self.fail(&parent, e);
                    continue;
                }
            }
            let local = !vfs::is_virtual(&t.src);
            let source: io::Result<Arc<dyn Vfs>> = match local {
                true => Ok(Arc::new(LocalFs)),
                false => vfs::open(&t.src),
            };
            let (items, source) = match source.and_then(|v| Ok((v.walk(&t.src)?, v))) {
                Ok(found) => found,
                Err(e) => {
                    self.fail(&t.src, e);
                    continue;
                }
            };
            if !local && relay.is_none() {
                match Stage::relay() {
                    Ok(stage) => relay = Some(stage),
                    Err(e) => {
                        self.fail_msg(&t.src, format!("Can't create a temp folder: {e}"));
                        return;
                    }
                }
            }
            // Each byte of a relayed file is counted twice (down and up).
            let weight = if local { 1 } else { 2 };
            let mut complete = true;
            for item in items {
                if !self.alive() {
                    return;
                }
                let dst = match item.path.strip_prefix(&t.src) {
                    Ok(rel) if !rel.as_os_str().is_empty() => t.dst.join(rel),
                    _ => t.dst.clone(),
                };
                self.progress.current = Some(item.path.clone());
                let existing = match phone.stat(&dst) {
                    Ok(e) => e,
                    Err(e) => {
                        complete = self.fail(&dst, e);
                        continue;
                    }
                };
                if item.is_dir() {
                    match existing {
                        Some(e) if !e.is_dir() => complete = self.fail_msg(&dst, "A file with this name already exists"),
                        Some(_) => self.item_done(0),
                        None => match phone.make_dir(&dst) {
                            Ok(()) => self.item_done(0),
                            Err(e) => complete = self.fail(&dst, e),
                        },
                    }
                    continue;
                }
                if let Some(e) = &existing {
                    if e.is_dir() {
                        complete = self.fail_msg(&dst, "A folder with this name already exists");
                        continue;
                    }
                    let src_stat = (item.size, item.modified.map(Into::into));
                    let dst_stat = (e.size, e.modified.map(Into::into));
                    match self.resolve(&item.path, src_stat, &dst, dst_stat) {
                        Resolution::Overwrite => {}
                        Resolution::Cancel => {
                            self.control.cancel();
                            return;
                        }
                        _ => {
                            self.outcome.skipped += 1;
                            self.item_done(item.size * weight);
                            if !local {
                                self.relayed += item.size;
                            }
                            complete = false;
                            continue;
                        }
                    }
                }
                let stage = if local { None } else { relay.as_ref() };
                match self.upload_to_phone(&phone, source.as_ref(), &item.path, &dst, existing.is_some(), stage) {
                    Ok(true) => self.item_done(0),
                    Ok(false) => return,
                    Err(e) => complete = self.fail(&dst, e),
                }
            }
            if is_move && complete && self.alive() {
                let saved = self.snapshot();
                match local {
                    true => self.remove_source(&t.src),
                    false => {
                        self.delete_in_archives(std::slice::from_ref(&t.src));
                    }
                }
                self.restore(saved);
            }
        }
    }

    /// Sends the file `src` (local, or read from `source` through the temp
    /// file of `relay`) to `dst` on `phone`, deleting the file there first if
    /// `replace`. Ok(false): cancelled, and nothing of it is on the phone.
    fn upload_to_phone(
        &mut self,
        phone: &PhoneFs,
        source: &dyn Vfs,
        src: &Path,
        dst: &Path,
        replace: bool,
        relay: Option<&Stage>,
    ) -> io::Result<bool> {
        let mut input = match relay {
            Some(relay) => match self.download(source, src, &relay.file)? {
                Some(file) => file,
                None => return Ok(false),
            },
            None => File::open(src)?,
        };
        self.progress.current = Some(src.to_path_buf());
        let sent = self.send_to_phone(phone, &mut input, dst, replace);
        drop(input);
        if let Some(relay) = relay {
            let _ = fs::remove_file(&relay.file);
        }
        sent
    }

    fn send_to_phone(&mut self, phone: &PhoneFs, input: &mut File, dst: &Path, replace: bool) -> io::Result<bool> {
        // The size it has now: a file that changes meanwhile fails (MTP
        // takes exactly the size announced).
        let size = input.metadata()?.len();
        if replace {
            phone.remove(dst, false)?;
        }
        match phone.create_file(dst, size, &mut Feed { runner: self, input }) {
            Ok(()) => Ok(true),
            Err(_) if self.control.is_cancelled() => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Renames `from` to `to` (in the same folder) on a phone.
    pub(super) fn rename_on_phone(&mut self, from: &Path, to: &Path) {
        self.progress.current = Some(from.to_path_buf());
        match vfs::open(from).and_then(|phone| phone.rename(from, to)) {
            Ok(()) => self.item_done(0),
            Err(e) => {
                self.fail(to, e);
            }
        }
    }
}
