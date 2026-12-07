//! Archive extract, pack, copy between archives and delete inside archives.

use super::*;

/// The archive the transfers go into (they share a target folder), if any.
/// A destination that is the archive file itself is a local copy over it.
pub(super) fn dst_archive(transfers: &[Transfer]) -> Option<PathBuf> {
    let t = transfers.first()?;
    vfs::split_archive(&t.dst).filter(|(_, inner)| !inner.as_os_str().is_empty()).map(|(file, _)| file)
}

/// `path` inside `archive` as a `/`-separated inner path (`""` for the
/// archive itself). Works for archives that don't exist yet.
/// Whether the archive `archive` exists: on disk, or mounted inside
/// another archive (see [`vfs::split_archive`]).
pub(super) fn archive_exists(archive: &Path) -> bool {
    archive.exists() || vfs::on_disk(archive).is_ok()
}

pub(super) fn inner_of(archive: &Path, path: &Path) -> Option<String> {
    let rest = path.strip_prefix(archive).ok()?;
    let parts: Vec<String> = rest.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    Some(parts.join("/"))
}

/// A temp folder (`copy-*` in [`vfs::temp_root`]) holding a copy of a
/// nested archive while it's changed, or files copied between servers;
/// removed when dropped.
pub(super) struct Stage {
    dir: PathBuf,
    pub(super) file: PathBuf,
}

impl Stage {
    /// Copies the temp copy of the nested archive `archive`.
    pub(super) fn copy_of(archive: &Path) -> io::Result<Stage> {
        let name = archive.file_name().ok_or_else(|| io::Error::other("Invalid archive path"))?;
        let dir = vfs::temp_root().join(format!("copy-nested-{}-{}", std::process::id(), unique_id()));
        let stage = Stage { file: dir.join(name), dir };
        fs::create_dir_all(&stage.dir)?;
        fs::copy(vfs::on_disk(archive)?, &stage.file)?;
        Ok(stage)
    }

    /// An empty temp folder for files copied between servers, which pass
    /// through `file` one at a time.
    pub(super) fn relay() -> io::Result<Stage> {
        let dir = vfs::temp_root().join(format!("copy-relay-{}-{}", std::process::id(), unique_id()));
        fs::create_dir_all(&dir)?;
        Ok(Stage { file: dir.join("file"), dir })
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// A number not returned before in this process (for temp folder names).
pub(super) fn unique_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The folder holding the inner path `inner` (`""` = the archive root).
pub(super) fn inner_parent(inner: &str) -> &str {
    inner.rfind('/').map_or("", |i| &inner[..i])
}

/// Something to add to an archive.
pub(super) enum Add {
    Dir(String, Option<SystemTime>),
    /// A local file; `transfer` indexes the job's transfers.
    File { src: PathBuf, inner: String, modified: Option<SystemTime>, size: u64, transfer: usize },
}

impl Runner<'_> {
    /// Copies a file or folder out of an archive (`t.src` is a path inside
    /// one) to the local `t.dst`. Folders are created and conflicts asked
    /// first, then the files are read in the archive's order.
    pub(super) fn extract(&mut self, t: &Transfer) {
        self.progress.current = Some(t.src.clone());
        let items = match crate::vfs::open(&t.src).and_then(|vfs| Ok((vfs.walk(&t.src)?, vfs))) {
            Ok(found) => found,
            Err(e) => {
                self.fail(&t.src, e);
                return;
            }
        };
        let (items, vfs) = items;
        // From a server a download can be resumed (and a partial one kept).
        let from_server = remote::is_remote(&t.src);
        let mut files = Vec::new();
        let mut offsets = Vec::new();
        let mut targets = Vec::new();
        // Folders made here, to get their dates once their files are in.
        let mut made = Vec::new();
        for item in items {
            if !self.alive() {
                return;
            }
            let dst = match item.path.strip_prefix(&t.src) {
                Ok(rel) if !rel.as_os_str().is_empty() => t.dst.join(rel),
                _ => t.dst.clone(),
            };
            self.progress.current = Some(item.path.clone());
            let existing = fs::symlink_metadata(&dst);
            if item.is_dir() {
                match existing {
                    Ok(m) if !m.is_dir() => {
                        self.fail_msg(&dst, "A file with this name already exists");
                    }
                    Ok(_) => self.item_done(0),
                    Err(_) => match fs::create_dir_all(&dst) {
                        Ok(()) => {
                            if let Some(m) = item.modified {
                                made.push((dst, SystemTime::from(m)));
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
            let mut offset = 0;
            if let Ok(dst_meta) = existing {
                if dst_meta.is_dir() {
                    self.fail_msg(&dst, "A folder with this name already exists");
                    continue;
                }
                let src_stat = (item.size, item.modified.map(Into::into));
                let resumable = from_server && dst_meta.is_file();
                match self.resolve_resumable(&item.path, src_stat, &dst, stat_of(&dst_meta), resumable) {
                    Resolution::Overwrite => {}
                    Resolution::Resume => offset = dst_meta.len(),
                    Resolution::Cancel => {
                        self.control.cancel();
                        return;
                    }
                    _ => {
                        self.outcome.skipped += 1;
                        self.item_done(item.size);
                        continue;
                    }
                }
            }
            files.push(item.path.clone());
            offsets.push(offset);
            targets.push((dst, item));
        }
        let mut failures = Vec::new();
        let result = vfs.read_files_from(&files, &offsets, &mut |i, input| {
            let (dst, item) = &targets[i];
            self.progress.current = Some(item.path.clone());
            let resume = from_server.then_some(offsets[i]);
            let written = self.write_out(input, dst, item.modified.map(Into::into), resume);
            match written.and_then(|done| match done && offsets[i] > 0 {
                true => check_resumed(fs::metadata(dst)?.len(), item.size).map(|()| true),
                false => Ok(done),
            }) {
                Ok(true) => {
                    self.item_done(0);
                    Ok(self.alive())
                }
                Ok(false) => Ok(false),
                Err(e) => {
                    failures.push((item.path.clone(), e));
                    Ok(true)
                }
            }
        });
        for (path, e) in failures {
            self.fail(&path, e);
        }
        if let Err(e) = result {
            self.fail(&t.src, e);
        }
        // Deepest first: setting a folder's date doesn't touch its parent's.
        for (dir, modified) in made.iter().rev() {
            let _ = set_dir_modified(dir, *modified);
        }
    }

    /// Writes `input` to the new file `dst` with progress. Ok(false) means
    /// cancelled; a partial file is removed. A download from a server is
    /// resumable (`resume` `Some(offset)`): from an offset above 0 `input`
    /// is the rest of the file, written after the first `offset` bytes of
    /// `dst`, and a partial file is kept as [`remote::keeps_partial`] says
    /// (the error then says so).
    pub(super) fn write_out(
        &mut self,
        input: &mut dyn Read,
        dst: &Path,
        modified: Option<SystemTime>,
        resume: Option<u64>,
    ) -> io::Result<bool> {
        let offset = resume.unwrap_or(0);
        let open = || match offset {
            0 => File::create(dst),
            _ => {
                let mut f = File::options().write(true).open(dst)?;
                // Anything past the offset (if the file grew meanwhile) goes.
                f.set_len(offset)?;
                io::Seek::seek(&mut f, io::SeekFrom::Start(offset))?;
                Ok(f)
            }
        };
        let mut output = match open() {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                if !clear_readonly(dst) {
                    return Err(e);
                }
                open()?
            }
            other => other?,
        };
        self.progress.done_bytes += offset;
        let before = self.progress.done_bytes;
        let result = self.pump(input, &mut output).and_then(|complete| {
            if let Some(m) = modified.filter(|_| complete) {
                output.set_modified(m)?;
            }
            Ok(complete)
        });
        drop(output);
        let written = self.progress.done_bytes - before;
        match &result {
            Ok(true) => {}
            Ok(false) if resume.is_some_and(|o| remote::keeps_partial(o, written, true)) => {}
            Err(_) if resume.is_some_and(|o| remote::keeps_partial(o, written, false)) => {
                return result.map_err(|e| kept_partial(e, offset + written));
            }
            _ => {
                let _ = fs::remove_file(dst);
            }
        }
        result
    }

    /// Opens `archive` for changing: an error is recorded (and `None`
    /// returned) if it can't be read or can't be changed.
    pub(super) fn open_writable(&mut self, archive: &Path) -> Option<std::sync::Arc<dyn Vfs>> {
        match vfs::open(archive) {
            Ok(v) if v.writable() => Some(v),
            Ok(_) => {
                self.fail_msg(archive, "Only zip, 7z, tar and gz archives can be changed (rar is read-only)");
                None
            }
            Err(e) => {
                self.fail(archive, e);
                None
            }
        }
    }

    /// Copies or moves local files and folders into the archive `archive` (the
    /// transfers' destinations are inside it; it's created if missing).
    /// Conflicts are asked first, then the archive is rewritten once.
    /// Returns the transfers that were packed completely.
    pub(super) fn pack(&mut self, archive: &Path, transfers: &[Transfer], is_move: bool) -> Vec<usize> {
        // Not 7z or rar, nor archives inside those.
        if vfs::archive_writable(archive) == Some(false) {
            self.fail_msg(archive, READONLY);
            return Vec::new();
        }
        let index = match archive_exists(archive) {
            true => match self.open_writable(archive) {
                Some(v) => Some(v),
                None => return Vec::new(),
            },
            false => None,
        };
        let saved = self.snapshot();
        let mut edits = Edits::default();
        let mut adds = Vec::new();
        let mut complete = vec![true; transfers.len()];
        // A plain .gz takes only a file named like its one file (replacing it).
        let gz = vfs::gz_member(archive);
        for (ti, t) in transfers.iter().enumerate() {
            let Some(base) = inner_of(archive, &t.dst).filter(|b| !b.is_empty()) else {
                self.fail_msg(&t.dst, "Not a path inside the archive");
                complete[ti] = false;
                continue;
            };
            if let Some(member) = &gz {
                let what = if t.src.is_dir() { "folders" } else { "other files" };
                if t.src.is_dir() || crate::zip_edit::key(&base) != crate::zip_edit::key(member) {
                    let msg = format!("A .gz holds just one file, named like the archive ({member}): it can't take {what}");
                    complete[ti] = self.fail_msg(&t.src, msg);
                    continue;
                }
            }
            let items = match LocalFs.walk(&t.src) {
                Ok(items) => items,
                Err(e) => {
                    complete[ti] = self.fail(&t.src, e);
                    continue;
                }
            };
            for item in items {
                if !self.alive() {
                    self.restore(saved);
                    return Vec::new();
                }
                // Never the archive itself (packing its own folder).
                if same_path(&item.path, archive) {
                    continue;
                }
                let rel = inner_of(&t.src, &item.path).unwrap_or_default();
                let (dst, inner) = match rel.is_empty() {
                    true => (t.dst.clone(), base.clone()),
                    false => (t.dst.join(&rel), format!("{base}/{rel}")),
                };
                self.progress.current = Some(item.path.clone());
                let existing = index.as_ref().and_then(|v| v.stat(&dst).ok().flatten());
                let modified = item.modified.map(SystemTime::from);
                if item.is_dir() {
                    match existing {
                        Some(e) if !e.is_dir() => {
                            complete[ti] = self.fail_msg(&dst, "A file with this name already exists");
                        }
                        Some(_) => self.item_done(0),
                        None => adds.push(Add::Dir(inner, modified)),
                    }
                    continue;
                }
                if let Some(e) = existing {
                    if e.is_dir() {
                        complete[ti] = self.fail_msg(&dst, "A folder with this name already exists");
                        continue;
                    }
                    match self.resolve(&item.path, (item.size, modified), &dst, (e.size, e.modified.map(Into::into))) {
                        Resolution::Overwrite => edits.remove.push(inner.clone()),
                        Resolution::Cancel => {
                            self.control.cancel();
                            self.restore(saved);
                            return Vec::new();
                        }
                        _ => {
                            self.outcome.skipped += 1;
                            self.item_done(item.size);
                            complete[ti] = false;
                            continue;
                        }
                    }
                }
                adds.push(Add::File { src: item.path, inner, modified, size: item.size, transfer: ti });
            }
        }
        let Some(failed) = self.rewrite(archive, &edits, &adds, &[], saved) else { return Vec::new() };
        let done: Vec<usize> = (0..transfers.len()).filter(|ti| complete[*ti] && !failed.contains(ti)).collect();
        if is_move {
            for &ti in &done {
                self.remove_source(&transfers[ti].src);
            }
        }
        done
    }

    /// [`Job::Update`]: replaces the file `dst` in its archive with `src`, if
    /// it's still as `expect` says.
    pub(super) fn update_entry(&mut self, src: &Path, dst: &Path, expect: &Stamp) {
        let Some((archive, _)) = vfs::split_archive(dst) else {
            self.fail_msg(dst, "Not a path inside an archive");
            return;
        };
        if vfs::archive_writable(&archive) == Some(false) {
            self.fail_msg(&archive, READONLY);
            return;
        }
        let Some(index) = self.open_writable(&archive) else { return };
        let now = match index.stat(dst) {
            Ok(entry) => stamp_of(entry),
            Err(e) => {
                self.fail(dst, e);
                return;
            }
        };
        if now != *expect {
            let msg = match now {
                _ if expect.is_none() => "A file with this name was added to the archive meanwhile: not overwritten",
                None => "It was removed from the archive since it was opened for editing: not put back",
                Some(_) => "It changed in the archive since it was opened for editing: not overwritten",
            };
            self.fail_msg(dst, msg);
            return;
        }
        self.sticky = Some(Resolution::OverwriteAll);
        self.pack(&archive, &[Transfer { src: src.to_path_buf(), dst: dst.to_path_buf() }], false);
    }

    /// Copies or moves files and folders from other archives (any kind that
    /// can be read, also ones inside archives) into the archive `archive`:
    /// they're extracted to a temp folder, packed like local files, and the
    /// temp folder is removed. A move then deletes the sources, so it needs
    /// them in an archive that can be changed too.
    pub(super) fn copy_between_archives(&mut self, archive: &Path, transfers: &[Transfer], is_move: bool) {
        if vfs::archive_writable(archive) == Some(false) {
            self.fail_msg(archive, READONLY);
            return;
        }
        if archive_exists(archive) && self.open_writable(archive).is_none() {
            return;
        }
        let stage = vfs::temp_root().join(format!("copy-{}-{}", std::process::id(), unique_id()));
        // Left by a crashed run whose process id was the same.
        let _ = fs::remove_dir_all(&stage);
        let mut staged = Vec::new();
        // Per staged transfer: its source, and whether all of it was extracted.
        let mut sources = Vec::new();
        let before = (self.progress.done_bytes, self.progress.done_items);
        for (i, t) in transfers.iter().enumerate() {
            if !self.alive() {
                break;
            }
            if is_move && vfs::archive_writable(&t.src) == Some(false) {
                self.fail_msg(&t.src, "Can't move out of a read-only archive (only zip, 7z, tar and gz archives can be changed): copy with F5 instead");
                continue;
            }
            let Some(name) = t.src.file_name() else {
                self.fail_msg(&t.src, "Not a path inside an archive");
                continue;
            };
            let folder = stage.join(i.to_string());
            if let Err(e) = fs::create_dir_all(&folder) {
                self.fail(&folder, e);
                continue;
            }
            let temp = folder.join(name);
            let problems = (self.outcome.errors.len(), self.outcome.skipped);
            self.extract(&Transfer { src: t.src.clone(), dst: temp.clone() });
            if fs::symlink_metadata(&temp).is_ok() {
                sources.push((t.src.clone(), problems == (self.outcome.errors.len(), self.outcome.skipped)));
                self.staged.push((temp.clone(), t.src.clone()));
                staged.push(Transfer { src: temp, dst: t.dst.clone() });
            }
        }
        // Packing counts it all once more (taken off again at the end, so
        // the outcome counts each item once).
        let extracted = (self.progress.done_bytes - before.0, self.progress.done_items - before.1);
        self.progress.total_bytes += extracted.0;
        self.progress.total_items += extracted.1;
        if !staged.is_empty() && self.alive() {
            let done = self.pack(archive, &staged, false);
            let moved: Vec<PathBuf> =
                done.into_iter().filter(|&i| is_move && sources[i].1).map(|i| sources[i].0.clone()).collect();
            if !moved.is_empty() && self.alive() {
                let saved = self.snapshot();
                self.delete_in_archives(&moved);
                self.restore(saved);
            }
        }
        self.staged.clear();
        let _ = fs::remove_dir_all(&stage);
        let p = &mut self.progress;
        (p.total_bytes, p.total_items) = (p.total_bytes - extracted.0, p.total_items - extracted.1);
        (p.done_bytes, p.done_items) = (p.done_bytes.saturating_sub(extracted.0), p.done_items.saturating_sub(extracted.1));
        self.report(true);
    }

    /// Moves (or with `keep`, copies) items within the archive `archive`: the
    /// transfers' sources and destinations are both inside it. An existing
    /// destination is an error (no merging).
    pub(super) fn relocate(&mut self, archive: &Path, transfers: &[Transfer], keep: bool) {
        let Some(index) = self.open_writable(archive) else { return };
        // A plain .gz lists its one file under the archive's name.
        if let Some(member) = vfs::gz_member(archive) {
            let msg = match keep {
                true => format!("A .gz holds just one file ({member}): it can't be copied inside it"),
                false => format!("The file in a .gz is named like the archive ({member}): rename the .gz itself instead"),
            };
            for t in transfers {
                self.fail_msg(&t.src, msg.clone());
            }
            return;
        }
        let saved = self.snapshot();
        let mut edits = Edits::default();
        let mut parents = Vec::new();
        let mut items = 0;
        for t in transfers {
            let (Some((src_file, from)), Some(to)) = (vfs::inner_path(&t.src), inner_of(archive, &t.dst)) else {
                self.fail_msg(&t.src, "Not a path inside the archive");
                continue;
            };
            if !same_path(&src_file, archive) {
                self.fail_msg(&t.src, "Can't copy or move between archives: copy out first");
                continue;
            }
            let renamed_case = crate::zip_edit::key(&from) == crate::zip_edit::key(&to);
            match index.stat(&t.dst) {
                Ok(Some(_)) if !renamed_case => {
                    self.fail_msg(&t.dst, "Already exists in the archive");
                    continue;
                }
                Err(e) => {
                    self.fail(&t.dst, e);
                    continue;
                }
                _ => {}
            }
            items += index.walk(&t.src).map_or(1, |w| w.len() as u64);
            parents.push(inner_parent(&from).to_owned());
            edits.relocate.push((from, to, keep));
        }
        if edits.relocate.is_empty() {
            return;
        }
        let keep_dirs = if keep { Vec::new() } else { parents };
        if self.rewrite(archive, &edits, &[], &keep_dirs, saved).is_some() {
            self.progress.done_items += items;
            self.report(false);
        }
    }

    /// Deletes paths inside archives (one rewrite per archive), on servers
    /// or on phones. True if all of them were deleted.
    pub(super) fn delete_in_archives(&mut self, paths: &[PathBuf]) -> bool {
        let mut groups: Vec<(PathBuf, Vec<String>)> = Vec::new();
        let mut ok = true;
        let direct = |p: &&PathBuf| remote::is_remote(p) || crate::mtp::is_mtp(p);
        for path in paths.iter().filter(direct) {
            ok &= self.delete_on_server(path);
        }
        for path in paths.iter().filter(|p| !direct(p)) {
            match vfs::inner_path(path).filter(|(_, inner)| !inner.is_empty()) {
                Some((file, inner)) => match groups.iter_mut().find(|(f, _)| *f == file) {
                    Some((_, inners)) => inners.push(inner),
                    None => groups.push((file, vec![inner])),
                },
                None => ok = self.fail_msg(path, "Not a path inside an archive"),
            }
        }
        for (archive, inners) in groups {
            if !self.alive() {
                return false;
            }
            if self.open_writable(&archive).is_none() {
                ok = false;
                continue;
            }
            if let Some(member) = vfs::gz_member(&archive) {
                ok &= self.delete_gz(&archive, &member, &inners);
                continue;
            }
            let mut keep_dirs: Vec<String> = inners.iter().map(|i| inner_parent(i).to_owned()).collect();
            keep_dirs.dedup();
            let edits = Edits { remove: inners, ..Edits::default() };
            let saved = self.snapshot();
            ok &= self.rewrite(&archive, &edits, &[], &keep_dirs, saved).is_some();
        }
        ok
    }

    /// Deletes the one file of the plain .gz `archive`: that deletes the .gz
    /// itself (it can't be empty), from the archive holding it if nested.
    pub(super) fn delete_gz(&mut self, archive: &Path, member: &str, inners: &[String]) -> bool {
        let key = crate::zip_edit::key;
        if let Some(other) = inners.iter().find(|i| key(i) != key(member)) {
            return self.fail_msg(&archive.join(other), "Not found in the archive");
        }
        self.progress.current = Some(archive.to_path_buf());
        let done = match archive.is_file() {
            true => match fs::remove_file(archive) {
                Ok(()) => true,
                Err(e) => self.fail(archive, e),
            },
            false => self.delete_nested(archive),
        };
        if done {
            vfs::forget(archive);
            vfs::unmount(archive);
        }
        done
    }

    /// Deletes the nested archive `archive` (a logical path) from the archive
    /// holding it.
    pub(super) fn delete_nested(&mut self, archive: &Path) -> bool {
        let found = archive.parent().and_then(vfs::split_archive).map(|(outer, _)| outer);
        let Some((outer, inner)) = found.and_then(|o| inner_of(&o, archive).filter(|i| !i.is_empty()).map(|i| (o, i))) else {
            return self.fail_msg(archive, "Not an archive inside another archive");
        };
        if self.open_writable(&outer).is_none() {
            return false;
        }
        if let Some(member) = vfs::gz_member(&outer) {
            return self.delete_gz(&outer, &member, &[inner]);
        }
        let saved = self.snapshot();
        let keep_dirs = [inner_parent(&inner).to_owned()];
        let edits = Edits { remove: vec![inner], ..Edits::default() };
        self.rewrite(&outer, &edits, &[], &keep_dirs, saved).is_some()
    }

    /// Progress and skip counts, to put back when an archive rewrite doesn't
    /// happen (nothing was done after all).
    pub(super) fn snapshot(&self) -> (u64, u64, u64) {
        (self.progress.done_items, self.progress.done_bytes, self.outcome.skipped)
    }

    pub(super) fn restore(&mut self, (items, bytes, skipped): (u64, u64, u64)) {
        self.progress.done_items = items;
        self.progress.done_bytes = bytes;
        self.outcome.skipped = skipped;
        self.report(true);
    }

    /// Rewrites `archive` with `edits`, then `adds`, then folder entries for
    /// `keep_dirs` (the folders of removed items, so a folder that only
    /// existed implicitly doesn't vanish when emptied). Returns the
    /// transfers with a file that couldn't be added, or `None` if the archive
    /// wasn't changed (cancelled or failed; recorded, progress reset to
    /// `saved`).
    pub(super) fn rewrite(&mut self, archive: &Path, edits: &Edits, adds: &[Add], keep_dirs: &[String], saved: (u64, u64, u64))
        -> Option<HashSet<usize>> {
        let mut failed = HashSet::new();
        if edits.remove.is_empty() && edits.relocate.is_empty() && adds.is_empty() {
            return Some(failed);
        }
        let result = self.write_archive(archive, edits, adds, keep_dirs, &mut failed);
        match result {
            Ok(true) => Some(failed),
            Ok(false) => {
                self.restore(saved);
                None
            }
            Err(e) => {
                self.fail(archive, e);
                self.restore(saved);
                None
            }
        }
    }

    pub(super) fn write_archive(
        &mut self,
        archive: &Path,
        edits: &Edits,
        adds: &[Add],
        keep_dirs: &[String],
        failed: &mut HashSet<usize>,
    ) -> io::Result<bool> {
        self.progress.current = Some(archive.to_path_buf());
        self.report(true);
        // An archive inside another one (mounted as a temp copy): a copy of
        // that is changed, then put back into the outer archive.
        let nested = !archive.exists() && archive_exists(archive);
        let stage = match nested {
            true => Some(Stage::copy_of(archive)?),
            false => None,
        };
        let target = stage.as_ref().map_or_else(|| archive.to_path_buf(), |s| s.file.clone());
        let password = self.password.take();
        let mut edit = Rewrite::begin(&target, password.as_ref().map(|p| p.0.as_str()))?;
        let control = self.control;
        if !edit.copy_existing(edits, &mut || control.checkpoint())? {
            return Ok(false);
        }
        for add in adds {
            if !self.alive() {
                return Ok(false);
            }
            match add {
                Add::Dir(inner, modified) => {
                    edit.add_dir(inner, *modified)?;
                    self.item_done(0);
                }
                Add::File { src, inner, modified, size, transfer } => {
                    self.progress.current = Some(src.clone());
                    let mut input = match File::open(src) {
                        Ok(f) => f,
                        Err(e) => {
                            self.fail(src, e);
                            failed.insert(*transfer);
                            continue;
                        }
                    };
                    edit.start_file(inner, *modified, *size)?;
                    match self.pump(&mut input, edit.output()) {
                        Ok(true) => self.item_done(0),
                        Ok(false) => return Ok(false),
                        Err(e) => {
                            edit.abort_file()?;
                            self.fail(src, e);
                            failed.insert(*transfer);
                        }
                    }
                }
            }
        }
        for dir in keep_dirs.iter().filter(|d| !d.is_empty()) {
            edit.add_dir(dir, None)?;
        }
        if !self.alive() {
            return Ok(false);
        }
        self.progress.current = Some(archive.to_path_buf());
        self.report(true);
        edit.commit()?;
        match stage {
            Some(stage) => Ok(self.put_back(archive, &stage.file)),
            None => Ok(true),
        }
    }

    /// Replaces the nested archive `archive` (a logical path) in the archive
    /// holding it with the changed copy `changed`. False if that failed
    /// (recorded; nothing changed).
    pub(super) fn put_back(&mut self, archive: &Path, changed: &Path) -> bool {
        let found = archive.parent().and_then(vfs::split_archive).map(|(outer, _)| outer);
        let Some((outer, inner)) = found.and_then(|o| inner_of(&o, archive).filter(|i| !i.is_empty()).map(|i| (o, i))) else {
            return self.fail_msg(archive, "Not an archive inside another archive");
        };
        if self.open_writable(&outer).is_none() {
            return false;
        }
        let meta = match fs::metadata(changed) {
            Ok(m) => m,
            Err(e) => return self.fail(changed, e),
        };
        // Not through `pack`: its checks would see the mounted archive, not
        // the entry holding it.
        let saved = self.snapshot();
        let edits = Edits { remove: vec![inner.clone()], ..Edits::default() };
        let add = Add::File { src: changed.to_path_buf(), inner, modified: Some(SystemTime::now()), size: meta.len(), transfer: 0 };
        let done = self.rewrite(&outer, &edits, &[add], &[], saved).is_some_and(|failed| failed.is_empty());
        // Counted as one change, not as one more file.
        (self.progress.done_items, self.progress.done_bytes, self.outcome.skipped) = saved;
        vfs::unmount(archive);
        done
    }
}
