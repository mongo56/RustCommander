//! Local copy, move and delete, and symlink/junction handling.

use super::*;

/// (bytes, items) under `path`. Links count as one item and aren't followed.
pub(super) fn measure(path: &Path) -> (u64, u64) {
    if crate::vfs::is_virtual(path) {
        let items = crate::vfs::open(path).and_then(|vfs| vfs.walk(path)).unwrap_or_default();
        return (items.iter().map(|e| e.size).sum(), items.len().max(1) as u64);
    }
    let Ok(meta) = fs::symlink_metadata(path) else { return (0, 1) };
    if meta.file_type().is_symlink() {
        return (link_bytes(path), 1);
    }
    if !meta.is_dir() {
        return (meta.len(), 1);
    }
    let mut total = (0, 1);
    if let Ok(children) = fs::read_dir(path) {
        for child in children.flatten() {
            let (b, n) = measure(&child.path());
            total.0 += b;
            total.1 += n;
        }
    }
    total
}

/// Sets a folder's modification time (opening a folder needs
/// `FILE_FLAG_BACKUP_SEMANTICS` on Windows).
pub(super) fn set_dir_modified(dir: &Path, modified: SystemTime) -> io::Result<()> {
    #[cfg(windows)]
    let handle = {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        fs::OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(dir)?
    };
    #[cfg(not(windows))]
    let handle = File::open(dir)?;
    handle.set_modified(modified)
}

/// Clears `path`'s read-only flag, for a retry after "access denied". False when there was none to clear
/// (or `path` doesn't exist, or the flag can't be changed): the denial has another cause, so the caller
/// reports the original error rather than a confusing one from here ("file not found" for a new target).
pub(super) fn clear_readonly(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else { return false };
    let mut perms = meta.permissions();
    if !perms.readonly() {
        return false;
    }
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    fs::set_permissions(path, perms).is_ok()
}

/// The check after a resumed transfer: the file must now be `want` bytes
/// long. A server that ignored the offset (sent or took the whole file
/// again) leaves a different size; the bytes themselves aren't compared.
pub(super) fn check_resumed(got: u64, want: u64) -> io::Result<()> {
    match got == want {
        true => Ok(()),
        false => Err(io::Error::other(format!(
            "After resuming, the file has {got} bytes instead of {want}: it is damaged (the server may not \
             support resuming). Copy it again and choose Overwrite"
        ))),
    }
}

/// `e` of a transfer whose partial target (now `bytes` long) was kept.
pub(super) fn kept_partial(e: io::Error, bytes: u64) -> io::Error {
    io::Error::new(
        e.kind(),
        format!("{e} (the partial file, {bytes} bytes, was kept: copy again and choose Resume to finish it)"),
    )
}

pub(super) fn remove_file_force(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            if !clear_readonly(path) {
                return Err(e);
            }
            fs::remove_file(path)
        }
        other => other,
    }
}

#[cfg(windows)]
pub(super) fn is_dir_link(_path: &Path, meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::FileTypeExt;
    meta.file_type().is_symlink_dir()
}

#[cfg(not(windows))]
pub(super) fn is_dir_link(path: &Path, _meta: &fs::Metadata) -> bool {
    fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false)
}

/// The size a link counts as in progress: its target's, for a file.
pub(super) fn link_bytes(path: &Path) -> u64 {
    fs::metadata(path).map(|m| if m.is_file() { m.len() } else { 0 }).unwrap_or(0)
}

/// What `Runner::copy_link` did.
pub(super) enum LinkCopy {
    Done,
    /// Copy the link's contents instead (no privilege for file symlinks).
    Contents,
    /// Failed, skipped or cancelled (already recorded).
    Stop,
}

/// A symlink or junction, as read from disk, so it can be recreated.
pub(super) enum Link {
    #[cfg(windows)]
    Junction(PathBuf),
    /// The target as stored (may be relative to the link's folder).
    Symlink { target: PathBuf, dir: bool },
}

impl Link {
    pub(super) fn read(path: &Path, meta: &fs::Metadata) -> io::Result<Link> {
        let dir = is_dir_link(path, meta);
        #[cfg(windows)]
        if dir && junction::exists(path)? {
            return junction::get_target(path).map(Link::Junction);
        }
        Ok(Link::Symlink { target: fs::read_link(path)?, dir })
    }

    pub(super) fn is_file(&self) -> bool {
        matches!(self, Link::Symlink { dir: false, .. })
    }

    /// Creates the same link at `dst` (`src` is the original, for resolving
    /// relative targets). On Windows a folder symlink falls back to a
    /// junction to the same folder when symlinks need a privilege we lack.
    pub(super) fn create(&self, src: &Path, dst: &Path) -> io::Result<()> {
        match self {
            #[cfg(windows)]
            Link::Junction(target) => make_junction(target, dst),
            #[cfg(windows)]
            Link::Symlink { target, dir: true } => match std::os::windows::fs::symlink_dir(target, dst) {
                Err(e) if is_privilege_error(&e) => {
                    let absolute = src.parent().map_or_else(|| target.clone(), |p| p.join(target));
                    make_junction(&absolute, dst)
                }
                other => other,
            },
            #[cfg(windows)]
            Link::Symlink { target, dir: false } => std::os::windows::fs::symlink_file(target, dst),
            #[cfg(not(windows))]
            Link::Symlink { target, .. } => {
                let _ = src;
                std::os::unix::fs::symlink(target, dst)
            }
        }
    }
}

/// `junction::create` makes the folder first; it's removed again on failure.
#[cfg(windows)]
pub(super) fn make_junction(target: &Path, dst: &Path) -> io::Result<()> {
    let existed = fs::symlink_metadata(dst).is_ok();
    let made = junction::create(target, dst);
    if made.is_err() && !existed {
        let _ = fs::remove_dir(dst);
    }
    made
}

/// ERROR_PRIVILEGE_NOT_HELD: symlinks need admin rights or developer mode.
pub(super) fn is_privilege_error(e: &io::Error) -> bool {
    cfg!(windows) && e.raw_os_error() == Some(1314)
}

pub(super) fn remove_link(path: &Path, meta: &fs::Metadata) -> io::Result<()> {
    #[cfg(windows)]
    if is_dir_link(path, meta) {
        return fs::remove_dir(path);
    }
    let _ = meta;
    fs::remove_file(path)
}

impl Runner<'_> {
    /// Copies `src` to `dst` (recursively). With `is_move`, each source is
    /// removed once its copy succeeded. Returns true if everything under
    /// `src` was copied (so the source folder may be removed).
    pub(super) fn copy(&mut self, src: &Path, dst: &Path, is_move: bool) -> bool {
        if !self.alive() {
            return false;
        }
        self.progress.current = Some(src.to_path_buf());

        let meta = match fs::symlink_metadata(src) {
            Ok(m) => m,
            Err(e) => return self.fail(src, e),
        };

        if meta.file_type().is_symlink() {
            match self.copy_link(src, &meta, dst) {
                LinkCopy::Done => {
                    self.item_done(link_bytes(src));
                    if is_move {
                        if let Err(e) = remove_link(src, &meta) {
                            return self.fail(src, e);
                        }
                    }
                    return true;
                }
                LinkCopy::Contents => {} // a file link without privilege: copy the file
                LinkCopy::Stop => return false,
            }
        }

        if meta.is_dir() {
            match fs::symlink_metadata(dst) {
                Ok(m) if !m.is_dir() => {
                    return self.fail_msg(dst, "A file with this name already exists")
                }
                Ok(_) => {}
                Err(_) => {
                    if let Err(e) = fs::create_dir(dst) {
                        return self.fail(dst, e);
                    }
                }
            }
            self.item_done(0);

            let children = match fs::read_dir(src) {
                Ok(rd) => rd,
                Err(e) => return self.fail(src, e),
            };
            let mut complete = true;
            for child in children {
                match child {
                    Ok(child) => {
                        complete &= self.copy(&child.path(), &dst.join(child.file_name()), is_move)
                    }
                    Err(e) => complete = self.fail(src, e),
                }
            }
            if complete && is_move {
                if let Err(e) = fs::remove_dir(src) {
                    return self.fail(src, e);
                }
            }
            return complete;
        }

        // Regular file (or a link to one: its contents are copied).
        let size = fs::metadata(src).map(|m| m.len()).unwrap_or(meta.len());
        if let Ok(dst_meta) = fs::symlink_metadata(dst) {
            if dst_meta.is_dir() {
                return self.fail_msg(dst, "A folder with this name already exists");
            }
            match self.resolve(src, (meta.len(), meta.modified().ok()), dst, stat_of(&dst_meta)) {
                // An existing link is replaced, not written through.
                Resolution::Overwrite if dst_meta.file_type().is_symlink() => {
                    if let Err(e) = remove_link(dst, &dst_meta) {
                        return self.fail(dst, e);
                    }
                }
                Resolution::Overwrite => {}
                Resolution::Cancel => {
                    self.control.cancel();
                    return false;
                }
                _ => {
                    self.outcome.skipped += 1;
                    self.item_done(size);
                    return false;
                }
            }
        }

        match self.copy_file(src, dst) {
            Ok(true) => {
                self.item_done(0);
                if is_move {
                    if let Err(e) = remove_file_force(src) {
                        return self.fail(src, e);
                    }
                }
                true
            }
            Ok(false) => false, // cancelled
            Err(e) => self.fail(src, e),
        }
    }

    /// Recreates the link `src` at `dst`, pointing where `src` points. An
    /// existing file or link at `dst` is asked about and replaced (the old
    /// link only, never its target); a real folder there is an error.
    pub(super) fn copy_link(&mut self, src: &Path, meta: &fs::Metadata, dst: &Path) -> LinkCopy {
        let link = match Link::read(src, meta) {
            Ok(link) => link,
            Err(e) => {
                self.fail(src, e);
                return LinkCopy::Stop;
            }
        };
        if let Ok(dst_meta) = fs::symlink_metadata(dst) {
            if dst_meta.is_dir() {
                self.fail_msg(dst, "A folder with this name already exists");
                return LinkCopy::Stop;
            }
            match self.resolve(src, (0, meta.modified().ok()), dst, stat_of(&dst_meta)) {
                Resolution::Overwrite => {
                    let removed = match dst_meta.file_type().is_symlink() {
                        true => remove_link(dst, &dst_meta),
                        false => remove_file_force(dst),
                    };
                    if let Err(e) = removed {
                        self.fail(dst, e);
                        return LinkCopy::Stop;
                    }
                }
                Resolution::Cancel => {
                    self.control.cancel();
                    return LinkCopy::Stop;
                }
                _ => {
                    self.outcome.skipped += 1;
                    self.item_done(link_bytes(src));
                    return LinkCopy::Stop;
                }
            }
        }
        match link.create(src, dst) {
            Ok(()) => LinkCopy::Done,
            Err(e) if link.is_file() && is_privilege_error(&e) => LinkCopy::Contents,
            Err(e) => {
                self.fail_msg(dst, format!("Can't create the link: {e}"));
                LinkCopy::Stop
            }
        }
    }

    /// Copies file contents with progress. Ok(false) means cancelled. Any
    /// partially written target is removed.
    pub(super) fn copy_file(&mut self, src: &Path, dst: &Path) -> io::Result<bool> {
        let mut input = File::open(src)?;
        let src_meta = input.metadata()?;
        let mut output = match File::create(dst) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                if !clear_readonly(dst) {
                    return Err(e);
                }
                File::create(dst)?
            }
            other => other?,
        };

        let result = self.pump(&mut input, &mut output);
        let result = result.and_then(|complete| {
            if complete {
                if let Ok(modified) = src_meta.modified() {
                    output.set_modified(modified)?;
                }
            }
            Ok(complete)
        });
        drop(output);

        match result {
            Ok(true) => {
                // Carries over the read-only flag.
                let _ = fs::set_permissions(dst, src_meta.permissions());
                Ok(true)
            }
            other => {
                let _ = fs::remove_file(dst);
                other
            }
        }
    }

    /// Copies up to `limit` bytes from `input` to `output` (if any), feeding
    /// `hasher`, with progress. Returns the bytes copied (less than `limit`
    /// at the end of the input), or `None` when cancelled.
    pub(super) fn pump_hashed(
        &mut self,
        input: &mut dyn Read,
        mut output: Option<&mut dyn Write>,
        limit: u64,
        hasher: &mut crc32fast::Hasher,
    ) -> io::Result<Option<u64>> {
        let mut copied = 0u64;
        while copied < limit {
            if !self.alive() {
                return Ok(None);
            }
            let want = (limit - copied).min(self.buffer.len() as u64) as usize;
            let n = match input.read(&mut self.buffer[..want]) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            hasher.update(&self.buffer[..n]);
            if let Some(out) = output.as_mut() {
                out.write_all(&self.buffer[..n])?;
            }
            copied += n as u64;
            self.progress.done_bytes += n as u64;
            self.report(false);
        }
        Ok(Some(copied))
    }

    /// Asks about an existing `dst` (a file written by Split / Combine).
    /// Returns None to write it, Some(true) to skip it, Some(false) when the
    /// job can't go on (a folder is in the way, or cancelled).
    pub(super) fn split_conflict(&mut self, src: &Path, src_size: u64, dst: &Path) -> Option<bool> {
        let Ok(meta) = fs::symlink_metadata(dst) else { return None };
        if meta.is_dir() {
            self.fail_msg(dst, "A folder with this name already exists");
            return Some(false);
        }
        match self.resolve(src, (src_size, None), dst, stat_of(&meta)) {
            Resolution::Overwrite => None,
            Resolution::Cancel => {
                self.control.cancel();
                Some(false)
            }
            _ => Some(true),
        }
    }

    /// `Job::Split`: parts, then the crc file. What this run wrote is
    /// removed again if it fails or is cancelled.
    pub(super) fn split(&mut self, src: &Path, target: &Path, part_size: u64) {
        use crate::split as sp;
        let Some(name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            self.fail_msg(src, "Invalid file");
            return;
        };
        let size = match fs::metadata(src) {
            Ok(m) if m.is_file() => m.len(),
            Ok(_) => {
                self.fail_msg(src, "Only files can be split");
                return;
            }
            Err(e) => {
                self.fail(src, e);
                return;
            }
        };
        let count = sp::part_count(size, part_size);
        self.progress.total_bytes = size;
        self.progress.total_items = count + 1;
        self.report(true);
        let mut input = match File::open(src) {
            Ok(f) => f,
            Err(e) => {
                self.fail(src, e);
                return;
            }
        };
        if let Err(e) = fs::create_dir_all(target) {
            self.fail(target, e);
            return;
        }
        let mut created: Vec<PathBuf> = Vec::new();
        let mut hasher = crc32fast::Hasher::new();
        let mut ok = true;
        let mut remaining = size;
        for i in 1..=count {
            if !self.alive() {
                ok = false;
                break;
            }
            let dst = target.join(sp::part_name(&name, i, 0));
            let len = remaining.min(part_size);
            self.progress.current = Some(dst.clone());
            let skip = match self.split_conflict(src, len, &dst) {
                None => false,
                Some(true) => true,
                Some(false) => {
                    ok = false;
                    break;
                }
            };
            // A skipped part is still read, for the crc of the whole file.
            let mut out = None;
            if !skip {
                match File::create(&dst) {
                    Ok(f) => {
                        created.push(dst.clone());
                        out = Some(f);
                    }
                    Err(e) => {
                        self.fail(&dst, e);
                        ok = false;
                        break;
                    }
                }
            }
            let copied = self.pump_hashed(&mut input, out.as_mut().map(|f| f as &mut dyn Write), len, &mut hasher);
            match copied {
                Ok(Some(n)) if n == len => {}
                Ok(Some(_)) => {
                    self.fail_msg(src, "The file got shorter while it was split");
                    ok = false;
                    break;
                }
                Ok(None) => {
                    ok = false;
                    break;
                }
                Err(e) => {
                    self.fail(&dst, e);
                    ok = false;
                    break;
                }
            }
            remaining -= len;
            if skip {
                self.outcome.skipped += 1;
            }
            self.item_done(0);
        }
        if ok {
            let crc = sp::CrcFile { filename: name.clone(), size, crc32: hasher.finalize() };
            let text = crc.format();
            let dst = target.join(sp::crc_name(&name));
            self.progress.current = Some(dst.clone());
            match self.split_conflict(src, text.len() as u64, &dst) {
                None => match fs::write(&dst, text) {
                    Ok(()) => {
                        created.push(dst);
                        self.item_done(0);
                    }
                    Err(e) => {
                        self.fail(&dst, e);
                        ok = false;
                    }
                },
                Some(true) => {
                    self.outcome.skipped += 1;
                    self.item_done(0);
                }
                Some(false) => ok = false,
            }
        }
        if !ok {
            drop(input);
            for path in created {
                let _ = fs::remove_file(path);
            }
        }
    }

    /// `Job::Combine`: joins the parts into `target/<name>` and checks the
    /// crc file. A cancelled or failed join removes the output; one whose
    /// crc doesn't match is kept, with an error.
    pub(super) fn combine(&mut self, first: &Path, target: &Path) {
        use crate::split as sp;
        let parts = match sp::find_parts(first) {
            Ok(p) => p,
            Err(e) => {
                self.fail_msg(first, e);
                return;
            }
        };
        let first_name = first.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let Some((base, _, _)) = sp::parse_part(&first_name) else { return };
        let mut total = 0u64;
        for part in &parts {
            match fs::metadata(part) {
                Ok(m) => total += m.len(),
                Err(e) => {
                    self.fail(part, e);
                    return;
                }
            }
        }
        self.progress.total_bytes = total;
        self.progress.total_items = parts.len() as u64;
        self.report(true);
        let out_path = target.join(base);
        if parts.iter().any(|p| same_path(p, &out_path)) {
            self.fail_msg(&out_path, "The joined file would replace a part");
            return;
        }
        if let Err(e) = fs::create_dir_all(target) {
            self.fail(target, e);
            return;
        }
        self.progress.current = Some(out_path.clone());
        match self.split_conflict(first, total, &out_path) {
            None => {}
            Some(true) => {
                self.outcome.skipped += parts.len() as u64;
                self.progress.done_items += parts.len() as u64;
                return;
            }
            Some(false) => return,
        }
        let mut out = match File::create(&out_path) {
            Ok(f) => f,
            Err(e) => {
                self.fail(&out_path, e);
                return;
            }
        };
        let mut hasher = crc32fast::Hasher::new();
        let mut written = 0u64;
        let mut ok = true;
        for part in &parts {
            self.progress.current = Some(part.clone());
            let result = File::open(part)
                .and_then(|mut input| self.pump_hashed(&mut input, Some(&mut out as &mut dyn Write), u64::MAX, &mut hasher));
            match result {
                Ok(Some(n)) => written += n,
                Ok(None) => {
                    ok = false;
                    break;
                }
                Err(e) => {
                    self.fail(part, e);
                    ok = false;
                    break;
                }
            }
            self.item_done(0);
        }
        if let (true, Err(e)) = (ok, out.flush()) {
            self.fail(&out_path, e);
            ok = false;
        }
        drop(out);
        if !ok {
            let _ = fs::remove_file(&out_path);
            return;
        }
        let crc_path = first.with_file_name(sp::crc_name(base));
        if !crc_path.is_file() {
            return;
        }
        let crc = fs::read(&crc_path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| sp::CrcFile::parse(&String::from_utf8_lossy(&bytes)));
        match crc {
            Err(e) => {
                self.fail_msg(&crc_path, format!("Can't check the result: {e}"));
            }
            Ok(c) if c.size != written => {
                let msg = format!("Joined file is damaged: {written} bytes instead of {}", c.size);
                self.fail_msg(&out_path, msg);
            }
            Ok(c) if c.crc32 != hasher.finalize() => {
                self.fail_msg(&out_path, "Joined file is damaged: the crc32 doesn't match the .crc file");
            }
            Ok(_) => {}
        }
    }

    pub(super) fn pump(&mut self, input: &mut dyn Read, output: &mut dyn Write) -> io::Result<bool> {
        loop {
            if !self.alive() {
                return Ok(false);
            }
            let n = match input.read(&mut self.buffer) {
                Ok(0) => return Ok(true),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            output.write_all(&self.buffer[..n])?;
            self.progress.done_bytes += n as u64;
            self.report(false);
        }
    }

    /// Tries a cheap rename first; falls back to copy + delete (e.g. across
    /// drives, or when merging into an existing folder).
    /// Returns true if it was a rename (same volume, nothing at the target):
    /// the move that can be undone.
    pub(super) fn move_item(&mut self, t: &Transfer, (bytes, items): (u64, u64)) -> bool {
        self.progress.current = Some(t.src.clone());
        if fs::symlink_metadata(&t.dst).is_err() && fs::rename(&t.src, &t.dst).is_ok() {
            self.progress.done_items += items;
            self.progress.done_bytes += bytes;
            self.report(false);
            return true;
        }
        self.copy(&t.src, &t.dst, true);
        false
    }

    // ---- archives ---------------------------------------------------------

    /// Creates a folder: inside an archive by rewriting it, else on disk.
    pub(super) fn make_dir(&mut self, path: &Path) {
        if remote::is_remote(path) || crate::mtp::is_mtp(path) {
            match vfs::open(path).and_then(|v| make_dirs_on_server(v.as_ref(), path)) {
                Ok(()) => self.item_done(0),
                Err(e) => {
                    self.fail(path, e);
                }
            }
            return;
        }
        let Some((archive, inner)) = vfs::inner_path(path).filter(|(_, inner)| !inner.is_empty()) else {
            match fs::create_dir_all(path) {
                Ok(()) => self.item_done(0),
                Err(e) => {
                    self.fail(path, e);
                }
            }
            return;
        };
        let Some(index) = self.open_writable(&archive) else { return };
        if let Ok(Some(e)) = index.stat(path) {
            let what = if e.is_dir() { "folder" } else { "file" };
            self.fail_msg(path, format!("A {what} with this name already exists"));
            return;
        }
        let saved = self.snapshot();
        self.rewrite(&archive, &Edits::default(), &[Add::Dir(inner, Some(SystemTime::now()))], &[], saved);
    }

    // ---- servers ----------------------------------------------------------

    /// Removes a moved source after it was copied, without counting it as
    /// progress again.
    pub(super) fn remove_source(&mut self, path: &Path) {
        let saved = self.snapshot();
        self.remove(path);
        self.restore(saved);
    }

    /// Permanently deletes `path` (recursively). Links are removed, never
    /// followed.
    /// `Job::SetAttrib` on `path` and, with `recursive`, what is inside it
    /// (a failing item is recorded and the rest goes on).
    pub(super) fn set_attrib(&mut self, path: &Path, change: &crate::attrib::Change, recursive: bool) {
        if !self.alive() {
            return;
        }
        self.progress.current = Some(path.to_path_buf());
        match crate::attrib::apply(path, change) {
            Ok(()) => self.item_done(0),
            Err(e) => {
                self.fail(path, e);
            }
        }
        let is_dir = fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
        if !recursive || !is_dir || crate::attrib::is_link(path) {
            return;
        }
        match fs::read_dir(path) {
            Ok(children) => {
                for child in children.flatten() {
                    self.set_attrib(&child.path(), change, true);
                }
            }
            Err(e) => {
                self.fail(path, e);
            }
        }
    }

    pub(super) fn remove(&mut self, path: &Path) -> bool {
        if !self.alive() {
            return false;
        }
        self.progress.current = Some(path.to_path_buf());
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) => return self.fail(path, e),
        };

        let result = if meta.file_type().is_symlink() {
            remove_link(path, &meta)
        } else if meta.is_dir() {
            let children = match fs::read_dir(path) {
                Ok(rd) => rd,
                Err(e) => return self.fail(path, e),
            };
            let mut complete = true;
            for child in children {
                match child {
                    Ok(child) => complete &= self.remove(&child.path()),
                    Err(e) => complete = self.fail(path, e),
                }
            }
            if !complete {
                return false;
            }
            fs::remove_dir(path)
        } else {
            remove_file_force(path)
        };

        match result {
            Ok(()) => {
                let bytes = if meta.is_file() { meta.len() } else { 0 };
                self.item_done(bytes);
                true
            }
            Err(e) => self.fail(path, e),
        }
    }
}
