//! Upload, download, move and delete on servers.

use super::*;

pub(super) fn same_server(transfers: &[Transfer]) -> bool {
    let key = |p: &Path| remote::split(p).map(|(k, _)| k.to_lowercase());
    transfers.iter().all(|t| key(&t.src).is_some() && key(&t.src) == key(&t.dst))
}

/// What exists at `path` on `server`, from the listing of its folder
/// (cached in `listed`; a missing folder lists as empty).
pub(super) fn existing_on_server(server: &dyn Vfs, listed: &mut HashMap<String, Vec<Entry>>, path: &Path)
    -> io::Result<Option<Entry>> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else { return Ok(None) };
    let dir = remote::display(parent);
    if !listed.contains_key(&dir) {
        let entries = match server.list(parent) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        listed.insert(dir.clone(), entries);
    }
    let name = name.to_string_lossy();
    Ok(listed[&dir].iter().find(|e| !e.is_parent() && e.name == name).cloned())
}

/// Whether a source goes through a temp file to a server: it is on a
/// server or a phone (read through a [`Vfs`], not as a local file).
pub(super) fn relayed_to_server(src: &Path) -> bool {
    remote::is_remote(src) || crate::mtp::is_mtp(src)
}

/// Creates the folder `path` on a server (or a phone, inside a storage),
/// with any missing parents.
pub(super) fn make_dirs_on_server(server: &dyn Vfs, path: &Path) -> io::Result<()> {
    if let Some(e) = server.stat(path)? {
        let what = if e.is_dir() { "folder" } else { "file" };
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("A {what} with this name already exists")));
    }
    // Below a server's root, or inside a phone's storage.
    let creatable = |d: &Path| match crate::mtp::split(d) {
        Some(_) => crate::mtp::in_storage(d),
        None => remote::split(d).is_some_and(|(_, r)| r != "/"),
    };
    let mut missing = vec![path.to_path_buf()];
    let mut cur = path.parent();
    while let Some(dir) = cur.filter(|d| creatable(d)) {
        if server.stat(dir)?.is_some() {
            break;
        }
        missing.push(dir.to_path_buf());
        cur = dir.parent();
    }
    for dir in missing.iter().rev() {
        server.make_dir(dir)?;
    }
    Ok(())
}

impl Runner<'_> {
    /// Uploads files and folders to a server (the transfers' destinations
    /// are on it). Conflicts are asked file by file; a moved source is
    /// removed once everything in it was uploaded.
    ///
    /// A source on a server (another one, or another folder of the same
    /// one) or on a phone is copied file by file through a temp file in a `copy-relay-*`
    /// folder: downloaded, uploaded, deleted. The folder goes when the job
    /// ends, however it ends.
    pub(super) fn upload(&mut self, transfers: &[Transfer], is_move: bool) {
        let Some(first) = transfers.first() else { return };
        let server = match vfs::open(&first.dst) {
            Ok(v) => v,
            Err(e) => {
                self.fail(&first.dst, e);
                return;
            }
        };
        let relay = match transfers.iter().find(|t| relayed_to_server(&t.src)) {
            Some(t) => match Stage::relay() {
                Ok(stage) => Some(stage),
                Err(e) => {
                    self.fail_msg(&t.src, format!("Can't create a temp folder: {e}"));
                    return;
                }
            },
            None => None,
        };
        // Listings of the target folders, to find conflicts without asking
        // the server about every file.
        let mut listed: HashMap<String, Vec<Entry>> = HashMap::new();
        for t in transfers {
            if !self.alive() {
                return;
            }
            self.progress.current = Some(t.src.clone());
            // (From a server or a phone: relayed through a temp file.)
            let from_server = relayed_to_server(&t.src);
            let source: io::Result<Arc<dyn Vfs>> = match from_server {
                true => vfs::open(&t.src),
                false => Ok(Arc::new(LocalFs)),
            };
            let (items, source) = match source.and_then(|v| Ok((v.walk(&t.src)?, v))) {
                Ok(found) => found,
                Err(e) => {
                    self.fail(&t.src, e);
                    continue;
                }
            };
            // Each byte of a relayed file is counted twice (down and up).
            let weight = if from_server { 2 } else { 1 };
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
                let existing = match existing_on_server(server.as_ref(), &mut listed, &dst) {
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
                        None => match server.make_dir(&dst) {
                            Ok(()) => {
                                listed.insert(remote::display(&dst), Vec::new());
                                self.item_done(0);
                            }
                            Err(e) => complete = self.fail(&dst, e),
                        },
                    }
                    continue;
                }
                // An upload from here can be resumed (and a partial one kept);
                // a copy between servers starts over.
                let mut resume = (!from_server).then_some(0);
                if let Some(e) = existing {
                    if e.is_dir() {
                        complete = self.fail_msg(&dst, "A folder with this name already exists");
                        continue;
                    }
                    let src_stat = (item.size, item.modified.map(Into::into));
                    let dst_stat = (e.size, e.modified.map(Into::into));
                    match self.resolve_resumable(&item.path, src_stat, &dst, dst_stat, !from_server) {
                        Resolution::Overwrite => {}
                        Resolution::Resume => resume = Some(e.size),
                        Resolution::Cancel => {
                            self.control.cancel();
                            return;
                        }
                        _ => {
                            self.outcome.skipped += 1;
                            self.item_done(item.size * weight);
                            if from_server {
                                self.relayed += item.size;
                            }
                            complete = false;
                            continue;
                        }
                    }
                }
                let offset = resume.unwrap_or(0);
                let opened = match (&relay, from_server) {
                    (Some(relay), true) => self.download(source.as_ref(), &item.path, &relay.file),
                    _ => File::open(&item.path).and_then(|mut f| {
                        io::Seek::seek(&mut f, io::SeekFrom::Start(offset))?;
                        Ok(Some(f))
                    }),
                };
                let mut input = match opened {
                    Ok(Some(f)) => f,
                    Ok(None) => return, // cancelled
                    Err(e) => {
                        complete = self.fail(&item.path, e);
                        continue;
                    }
                };
                let modified = item.modified.map(Into::into);
                self.progress.done_bytes += offset;
                let before = self.progress.done_bytes;
                let result = server.write_file(&dst, resume, modified, &mut |out| self.pump(&mut input, out));
                drop(input);
                if let (Some(relay), true) = (&relay, from_server) {
                    let _ = fs::remove_file(&relay.file);
                }
                let written = self.progress.done_bytes - before;
                let result = match result {
                    // What arrived must be as long as the source.
                    Ok(true) if offset > 0 => server
                        .stat(&dst)
                        .and_then(|e| check_resumed(e.map_or(0, |e| e.size), item.size))
                        .map(|()| true),
                    Err(e) if resume.is_some_and(|o| remote::keeps_partial(o, written, false)) => {
                        Err(kept_partial(e, offset + written))
                    }
                    other => other,
                };
                match result {
                    Ok(true) => self.item_done(0),
                    Ok(false) => return,
                    Err(e) => complete = self.fail(&dst, e),
                }
            }
            if is_move && complete && self.alive() {
                match from_server {
                    true => {
                        let saved = self.snapshot();
                        self.delete_on_server(&t.src);
                        self.restore(saved);
                    }
                    false => self.remove_source(&t.src),
                }
            }
        }
    }

    /// Downloads the server file `src` to the local `temp` (replaced) and
    /// opens it for reading. `None`: cancelled (nothing left at `temp`).
    pub(super) fn download(&mut self, source: &dyn Vfs, src: &Path, temp: &Path) -> io::Result<Option<File>> {
        self.progress.current = Some(src.to_path_buf());
        let before = self.progress.done_bytes;
        let mut written = None;
        let result = source.read_files(&[src.to_path_buf()], &mut |_, input| {
            let r = self.write_out(input, temp, None, None);
            let go_on = matches!(r, Ok(true));
            written = Some(r);
            Ok(go_on)
        });
        self.relayed += self.progress.done_bytes - before;
        let outcome = match (result, written) {
            (Err(e), _) | (Ok(()), Some(Err(e))) => Err(e),
            (Ok(()), Some(Ok(true))) => match File::open(temp) {
                Ok(f) => return Ok(Some(f)),
                Err(e) => Err(e),
            },
            (Ok(()), Some(Ok(false))) => Ok(None),
            (Ok(()), None) => Err(io::Error::other("The server sent no data")),
        };
        let _ = fs::remove_file(temp);
        outcome
    }

    /// Moves or renames on one server (the transfers' sources and
    /// destinations are on the same one).
    pub(super) fn move_on_server(&mut self, transfers: &[Transfer]) {
        let mut moved = 0;
        for t in transfers {
            if !self.alive() {
                return;
            }
            self.progress.current = Some(t.src.clone());
            let server = match vfs::open(&t.src) {
                Ok(v) => v,
                Err(e) => {
                    self.fail(&t.src, e);
                    continue;
                }
            };
            let result = match server.stat(&t.dst) {
                Ok(Some(e)) => {
                    let what = if e.is_dir() { "folder" } else { "file" };
                    Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("A {what} with this name already exists")))
                }
                Ok(None) => server.rename(&t.src, &t.dst),
                Err(e) => Err(e),
            };
            match result {
                Ok(()) => moved += 1,
                Err(e) => {
                    self.fail(&t.dst, e);
                }
            }
        }
        if moved == transfers.len() {
            self.progress.done_items = self.progress.total_items;
            self.progress.done_bytes = self.progress.total_bytes;
        }
    }

    /// Deletes a file or folder (with everything in it) on a server or a
    /// phone, deepest first: a folder whose contents couldn't all be
    /// deleted stays.
    pub(super) fn delete_on_server(&mut self, path: &Path) -> bool {
        self.progress.current = Some(path.to_path_buf());
        let found = vfs::open(path).and_then(|v| Ok((v.walk(path)?, v)));
        let (items, server) = match found {
            Ok(found) => found,
            Err(e) => return self.fail(path, e),
        };
        // A folder comes before its contents: delete from the end.
        let mut ok = true;
        let mut failed: Vec<PathBuf> = Vec::new();
        for item in items.iter().rev() {
            if !self.alive() {
                return false;
            }
            // A folder whose contents couldn't all be deleted stays.
            if item.is_dir() && failed.iter().any(|f| f.starts_with(&item.path)) {
                continue;
            }
            self.progress.current = Some(item.path.clone());
            match server.remove(&item.path, item.is_dir()) {
                Ok(()) => self.item_done(item.size),
                Err(e) => {
                    failed.push(item.path.clone());
                    ok = self.fail(&item.path, e);
                }
            }
        }
        ok
    }
}
