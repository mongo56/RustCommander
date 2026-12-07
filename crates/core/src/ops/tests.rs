use super::virtual_paste::{safe_relative, VirtualItem};
use super::*;

struct Auto {
    answer: Resolution,
    asked: usize,
}
impl Reporter for Auto {
    fn progress(&mut self, _: &Progress) {}
    fn conflict(&mut self, _: Conflict) -> Resolution {
        self.asked += 1;
        self.answer
    }
}

fn run_job(job: Job, answer: Resolution) -> (Outcome, usize) {
    let mut r = Auto { answer, asked: 0 };
    let outcome = run(&job, &Control::default(), &mut r);
    (outcome, r.asked)
}

fn virtual_item(name: &str, is_dir: bool, size: Option<u64>) -> VirtualItem {
    VirtualItem { name: name.into(), is_dir, size, modified: None }
}

/// Pastes `items` (file contents from `data` by index) into `target`.
fn paste(target: &Path, items: &[VirtualItem], data: &[&[u8]], answer: Resolution) -> (Outcome, usize) {
    let control = Control::default();
    let mut r = Auto { answer, asked: 0 };
    let mut runner = Runner::new(&control, &mut r, false);
    runner.paste_items(target, items, &mut |i| Ok(Box::new(io::Cursor::new(data[i].to_vec()))));
    let outcome = runner.outcome;
    (outcome, r.asked)
}

#[test]
fn safe_relative_names() {
    assert_eq!(safe_relative("a.txt"), Some(PathBuf::from("a.txt")));
    assert_eq!(safe_relative(r"dir\sub/a.txt"), Some(Path::new("dir").join("sub").join("a.txt")));
    for bad in ["", "..", r"a\..\..\b", r"C:\x", r"\\server\share", "a.txt:stream", r"\a", r"a\\b", "a\0b"] {
        assert_eq!(safe_relative(bad), None, "{bad:?}");
    }
}

#[test]
fn paste_virtual_files() {
    let tmp = TempDir::new("paste-virtual");
    let items = [
        virtual_item("dir", true, None),
        virtual_item(r"dir\a.txt", false, Some(5)),
        virtual_item("b.txt", false, None),
        virtual_item(r"..\evil.txt", false, Some(1)),
        virtual_item("short.txt", false, Some(10)),
    ];
    let data: [&[u8]; 5] = [b"", b"hello", b"no size", b"x", b"cut"];
    let (o, asked) = paste(&tmp.0, &items, &data, Resolution::Skip);
    assert_eq!(asked, 0);
    assert_eq!(fs::read(tmp.0.join("dir").join("a.txt")).unwrap(), b"hello");
    assert_eq!(fs::read(tmp.0.join("b.txt")).unwrap(), b"no size");
    assert!(!tmp.0.parent().unwrap().join("evil.txt").exists());
    // Shorter than announced: an error, and no partial file.
    assert!(!tmp.0.join("short.txt").exists());
    assert_eq!(o.errors.len(), 2, "{:?}", o.errors);

    // Existing file: asked; Skip keeps it, Overwrite replaces it.
    let (o, asked) = paste(&tmp.0, &items[2..3], &[b"new"], Resolution::Skip);
    assert_eq!((asked, o.skipped), (1, 1));
    assert_eq!(fs::read(tmp.0.join("b.txt")).unwrap(), b"no size");
    let (o, _) = paste(&tmp.0, &items[2..3], &[b"new"], Resolution::Overwrite);
    assert!(o.errors.is_empty());
    assert_eq!(fs::read(tmp.0.join("b.txt")).unwrap(), b"new");
    // A file without its folder item: the folder is made.
    let (o, _) = paste(&tmp.0, &[virtual_item(r"x\y\z.txt", false, Some(1))], &[b"z"], Resolution::Skip);
    assert!(o.errors.is_empty());
    assert_eq!(fs::read(tmp.0.join("x").join("y").join("z.txt")).unwrap(), b"z");
}

fn split_round_trip(len: usize, part: u64) {
    use crate::split::CrcFile;
    let tmp = TempDir::new(&format!("split-{len}-{part}"));
    let data: Vec<u8> = (0..len).map(|i| (i * 7 % 251) as u8).collect();
    let src = tmp.0.join("f.bin");
    fs::write(&src, &data).unwrap();
    let parts = tmp.0.join("parts");
    let job = Job::Split { src, target: parts.clone(), part_size: part };
    let (o, _) = run_job(job, Resolution::Cancel);
    assert!(o.errors.is_empty() && !o.cancelled, "{:?}", o.errors);
    let count = len.div_ceil(part as usize);
    for i in 1..=count {
        let size = fs::metadata(parts.join(format!("f.bin.{i:03}"))).unwrap().len() as usize;
        assert_eq!(size, (len - (i - 1) * part as usize).min(part as usize), "part {i}");
    }
    assert!(!parts.join(format!("f.bin.{:03}", count + 1)).exists());
    let crc = CrcFile::parse(&fs::read_to_string(parts.join("f.bin.crc")).unwrap()).unwrap();
    assert_eq!((crc.filename.as_str(), crc.size, crc.crc32), ("f.bin", len as u64, crc32fast::hash(&data)));

    let out = tmp.0.join("out");
    let job = Job::Combine { first: parts.join("f.bin.001"), target: out.clone() };
    let (o, _) = run_job(job, Resolution::Cancel);
    assert!(o.errors.is_empty() && !o.cancelled, "{:?}", o.errors);
    assert_eq!(fs::read(out.join("f.bin")).unwrap(), data);
}

#[test]
fn split_and_combine_round_trip() {
    split_round_trip(100, 25); // exact multiple
    split_round_trip(100, 30); // not a multiple
    split_round_trip(20, 1); // one byte per part
    split_round_trip(5, 100); // one part
}

#[test]
fn combine_reports_a_missing_part_and_a_damaged_result() {
    let tmp = TempDir::new("combine-bad");
    fs::write(tmp.0.join("f.bin"), vec![7u8; 90]).unwrap();
    let parts = tmp.0.join("parts");
    let job = Job::Split { src: tmp.0.join("f.bin"), target: parts.clone(), part_size: 30 };
    assert!(run_job(job, Resolution::Cancel).0.errors.is_empty());
    // Damage the middle part (same size): the join is kept, with an error.
    fs::write(parts.join("f.bin.002"), vec![8u8; 30]).unwrap();
    let job = Job::Combine { first: parts.join("f.bin.001"), target: tmp.0.join("out") };
    let (o, _) = run_job(job, Resolution::Cancel);
    assert_eq!(o.errors.len(), 1);
    assert!(o.errors[0].1.contains("damaged"), "{:?}", o.errors);
    assert_eq!(fs::metadata(tmp.0.join("out/f.bin")).unwrap().len(), 90);
    // Without the crc file there is no check.
    fs::remove_file(parts.join("f.bin.crc")).unwrap();
    let job = Job::Combine { first: parts.join("f.bin.001"), target: tmp.0.join("out2") };
    assert!(run_job(job, Resolution::Cancel).0.errors.is_empty());
    // A missing middle part is named, and nothing is written.
    fs::remove_file(parts.join("f.bin.002")).unwrap();
    let job = Job::Combine { first: parts.join("f.bin.001"), target: tmp.0.join("out3") };
    let (o, _) = run_job(job, Resolution::Cancel);
    assert_eq!(o.errors.len(), 1);
    assert!(o.errors[0].1.contains("f.bin.002"), "{:?}", o.errors);
    assert!(!tmp.0.join("out3/f.bin").exists());
}

#[test]
fn split_asks_about_existing_parts_and_cancel_removes_the_output() {
    let tmp = TempDir::new("split-exists");
    fs::write(tmp.0.join("f.bin"), vec![1u8; 60]).unwrap();
    let parts = tmp.0.join("parts");
    fs::create_dir_all(&parts).unwrap();
    fs::write(parts.join("f.bin.002"), b"old").unwrap();
    let job = Job::Split { src: tmp.0.join("f.bin"), target: parts.clone(), part_size: 20 };
    let (o, asked) = run_job(job.clone(), Resolution::Cancel);
    assert!(o.cancelled && asked == 1);
    // The part written before the question is gone; the old one stays.
    assert!(!parts.join("f.bin.001").exists() && !parts.join("f.bin.003").exists());
    assert_eq!(fs::read(parts.join("f.bin.002")).unwrap(), b"old");
    let (o, asked) = run_job(job, Resolution::SkipAll);
    assert!(o.errors.is_empty() && asked == 1 && o.skipped == 1);
    assert_eq!(fs::read(parts.join("f.bin.002")).unwrap(), b"old");
    assert_eq!(fs::metadata(parts.join("f.bin.003")).unwrap().len(), 20);
    let crc = crate::split::CrcFile::parse(&fs::read_to_string(parts.join("f.bin.crc")).unwrap()).unwrap();
    assert_eq!(crc.crc32, crc32fast::hash(&[1u8; 60]));
}

#[test]
fn resumed_size_must_match_the_source() {
    assert!(check_resumed(10, 10).is_ok());
    for got in [9, 11, 20] {
        let e = check_resumed(got, 10).unwrap_err().to_string();
        assert!(e.contains("After resuming") && e.contains(&format!("{got} bytes instead of 10")), "{e}");
    }
}

#[test]
fn local_copies_never_resume() {
    let tmp = TempDir::new("no-resume");
    fs::write(tmp.0.join("a.txt"), b"abcdef").unwrap();
    fs::create_dir_all(tmp.0.join("out")).unwrap();
    fs::write(tmp.0.join("out/a.txt"), b"ab").unwrap();
    let ts = plan_transfer(&[tmp.0.join("a.txt")], &tmp.0.join("out")).unwrap();
    let mut r = Auto { answer: Resolution::ResumeAll, asked: 0 };
    let outcome = run(&Job::Copy(ts), &Control::default(), &mut r);
    // Not offered, so the answer counts as Skip.
    assert_eq!((r.asked, outcome.skipped), (1, 1));
    assert_eq!(fs::read(tmp.0.join("out/a.txt")).unwrap(), b"ab");
}

#[cfg(windows)]
#[test]
fn set_attrib_job_goes_into_subfolders_only_when_asked() {
    use crate::attrib::{self, Change, Tri};
    let tmp = TempDir::new("setattrib");
    let inner = tmp.0.join("d").join("in.txt");
    fs::create_dir_all(inner.parent().unwrap()).unwrap();
    fs::write(&inner, b"x").unwrap();
    let change = Change { flags: [Tri::Leave, Tri::Set, Tri::Leave, Tri::Leave], ..Default::default() };
    let hidden = |p: &Path| attrib::get_attributes(p).unwrap() & attrib::HIDDEN != 0;
    let job = Job::SetAttrib { paths: vec![tmp.0.join("d")], change: change.clone(), recursive: false };
    let (outcome, _) = run_job(job, Resolution::Skip);
    assert!(outcome.errors.is_empty());
    assert!(hidden(&tmp.0.join("d")) && !hidden(&inner));
    let job = Job::SetAttrib { paths: vec![tmp.0.join("d")], change, recursive: true };
    let (outcome, _) = run_job(job, Resolution::Skip);
    assert!(outcome.errors.is_empty() && outcome.done_items == 2);
    assert!(hidden(&inner));
    // A missing path is reported and the rest still done.
    let change = Change { flags: [Tri::Leave, Tri::Clear, Tri::Leave, Tri::Leave], ..Default::default() };
    let job = Job::SetAttrib { paths: vec![tmp.0.join("nope"), inner.clone()], change, recursive: false };
    let (outcome, _) = run_job(job, Resolution::Skip);
    assert_eq!(outcome.errors.len(), 1);
    assert!(!hidden(&inner));
}

struct TempDir(PathBuf);
impl TempDir {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("rc-ops-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn tree(root: &Path) -> PathBuf {
    let src = root.join("src");
    fs::create_dir_all(src.join("sub/deep")).unwrap();
    fs::write(src.join("a.txt"), b"aaa").unwrap();
    fs::write(src.join("sub/b.bin"), vec![7u8; BUFFER_SIZE * 2 + 5]).unwrap();
    fs::write(src.join("sub/deep/c.txt"), b"c").unwrap();
    src
}

#[test]
fn copies_tree() {
    let tmp = TempDir::new("copy");
    let src = tree(&tmp.0);
    let dest = tmp.0.join("dest");
    fs::create_dir(&dest).unwrap();

    let ts = plan_transfer(std::slice::from_ref(&src), &dest).unwrap();
    assert_eq!(ts[0].dst, dest.join("src"));
    let (o, _) = run_job(Job::Copy(ts), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(fs::read(dest.join("src/sub/b.bin")).unwrap().len(), BUFFER_SIZE * 2 + 5);
    assert_eq!(fs::read(dest.join("src/sub/deep/c.txt")).unwrap(), b"c");
    assert!(src.join("a.txt").exists());
}

#[test]
fn copies_off_a_phone_but_writes_none_to_it() {
    use rc_platform::mtp::FakeDevice;
    let dev = Arc::new(FakeDevice::new());
    let storage = dev.add_storage("Internal");
    let dcim = dev.add_dir(&storage, "DCIM");
    dev.add_file(&dcim, "a.jpg", b"picture");
    let sub = dev.add_dir(&dcim, "Sub");
    dev.add_file(&sub, "b.txt", b"bee");
    let name = crate::mtp::register("Ops Phone", dev.clone());
    let src = crate::mtp::path_of(&name, "Internal/DCIM");
    let tmp = TempDir::new("phone");

    // Phone → disk: the folder with what's in it.
    let ts = plan_transfer(std::slice::from_ref(&src), &tmp.0).unwrap();
    assert_eq!(ts[0].dst, tmp.0.join("DCIM"));
    let (o, _) = run_job(Job::Copy(ts), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(fs::read(tmp.0.join("DCIM/a.jpg")).unwrap(), b"picture");
    assert_eq!(fs::read(tmp.0.join("DCIM/Sub/b.txt")).unwrap(), b"bee");

    // Anything changing the phone is refused, and the phone stays as it was.
    let local = tmp.0.join("DCIM/a.jpg");
    let objects = dev.len();
    let jobs = [
        Job::Copy(vec![Transfer { src: local.clone(), dst: src.join("new.jpg") }]),
        Job::Move(vec![Transfer { src: src.join("a.jpg"), dst: tmp.0.join("moved.jpg") }]),
        Job::Delete { paths: vec![src.join("a.jpg")], to_trash: false },
        Job::MakeDir(src.join("New")),
        Job::Rename { from: src.join("a.jpg"), to: src.join("b.jpg") },
    ];
    for job in jobs {
        let (o, _) = run_job(job, Resolution::Overwrite);
        assert_eq!(o.errors.len(), 1);
        assert_eq!(o.errors[0].1, crate::mtp::NO_WRITES);
    }
    assert_eq!(dev.len(), objects);
    assert!(!tmp.0.join("moved.jpg").exists());
    crate::mtp::unregister(&name);
}

#[test]
fn copy_with_rename_and_conflicts() {
    let tmp = TempDir::new("conflict");
    let a = tmp.0.join("a.txt");
    let b = tmp.0.join("b.txt");
    fs::write(&a, b"new").unwrap();
    fs::write(&b, b"old").unwrap();

    // Single source onto a non-folder target = copy under the new name.
    let ts = plan_transfer(std::slice::from_ref(&a), &b).unwrap();
    let (o, asked) = run_job(Job::Copy(ts.clone()), Resolution::Skip);
    assert_eq!((asked, o.skipped), (1, 1));
    assert_eq!(fs::read(&b).unwrap(), b"old");

    let (o, _) = run_job(Job::Copy(ts), Resolution::Overwrite);
    assert!(o.errors.is_empty());
    assert_eq!(fs::read(&b).unwrap(), b"new");
}

#[test]
fn overwrite_option_never_asks() {
    let tmp = TempDir::new("overwrite-option");
    let (a, b) = (tmp.0.join("a"), tmp.0.join("b"));
    fs::create_dir_all(a.join("sub")).unwrap();
    fs::create_dir_all(b.join("sub")).unwrap();
    fs::write(a.join("sub/x.txt"), b"new").unwrap();
    fs::write(b.join("sub/x.txt"), b"old").unwrap();
    let ts = vec![Transfer { src: a.join("sub/x.txt"), dst: b.join("sub/x.txt") }];
    let mut r = Auto { answer: Resolution::Cancel, asked: 0 };
    let o = run_with(&Job::Copy(ts), true, &Control::default(), &mut r);
    assert!(o.errors.is_empty() && !o.cancelled, "{:?}", o.errors);
    assert_eq!(r.asked, 0);
    assert_eq!(fs::read(b.join("sub/x.txt")).unwrap(), b"new");
    assert!(o.undo.is_none()); // what was overwritten is gone
}

#[test]
fn extracts_from_zip() {
    let tmp = TempDir::new("extract");
    let zip = tmp.0.join("a.zip");
    crate::vfs::tests::make_zip(&zip);
    let out = tmp.0.join("out");
    fs::create_dir(&out).unwrap();
    let sources = [zip.join("sub"), zip.join("Readme.md")];
    let ts = plan_transfer(&sources, &out).unwrap();
    assert_eq!(ts[0].dst, out.join("sub"));
    let (o, asked) = run_job(Job::Copy(ts.clone()), Resolution::Skip);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!((asked, o.done_items, o.done_bytes), (0, 4, 5009));
    assert_eq!(fs::read(out.join("sub/deep/x.txt")).unwrap(), b"deep file");
    assert_eq!(fs::read(out.join("Readme.md")).unwrap(), vec![b'r'; 5000]);

    // Existing targets: asked once per file, skipped files untouched.
    fs::write(out.join("Readme.md"), b"mine").unwrap();
    let (o, asked) = run_job(Job::Copy(ts.clone()), Resolution::Skip);
    assert_eq!((asked, o.skipped), (2, 2));
    assert_eq!(fs::read(out.join("Readme.md")).unwrap(), b"mine");
    let (o, _) = run_job(Job::Copy(ts), Resolution::OverwriteAll);
    assert!(o.errors.is_empty());
    assert_eq!(fs::read(out.join("Readme.md")).unwrap(), vec![b'r'; 5000]);

    // Single file under a new name; moving out deletes it in the zip.
    let ts = plan_transfer(&[zip.join("a.txt")], &out.join("renamed.txt")).unwrap();
    let (o, _) = run_job(Job::Copy(ts.clone()), Resolution::Skip);
    assert!(o.errors.is_empty());
    assert_eq!(fs::read(out.join("renamed.txt")).unwrap(), b"hello zip");
    let ts = plan_transfer(&[zip.join("a.txt"), zip.join("sub")], &out.join("moved")).unwrap();
    let (o, _) = run_job(Job::Move(ts), Resolution::Skip);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(fs::read(out.join("moved/a.txt")).unwrap(), b"hello zip");
    assert_eq!(fs::read(out.join("moved/sub/deep/x.txt")).unwrap(), b"deep file");
    assert_eq!(zip_names(&zip), ["Readme.md"]);
}

/// Every file and folder in a zip (inner paths, sorted), as listed.
fn zip_names(zip: &Path) -> Vec<String> {
    let vfs = vfs::open(zip).unwrap();
    let mut names: Vec<String> =
        vfs.walk(zip).unwrap().iter().map(|e| inner_of(zip, &e.path).unwrap()).collect();
    names.sort();
    names
}

fn zip_read(path: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    vfs::open(path).unwrap().read_files(&[path.to_path_buf()], &mut |_, r| r.read_to_end(&mut out).map(|_| true)).unwrap();
    out
}

#[test]
fn copies_and_moves_into_zip() {
    let tmp = TempDir::new("zip-in");
    let src = tree(&tmp.0);
    let zip = tmp.0.join("a.zip");
    crate::vfs::tests::make_zip(&zip);

    // The archive itself is a folder to copy into.
    let ts = plan_transfer(std::slice::from_ref(&src), &zip).unwrap();
    assert_eq!(ts[0].dst, zip.join("src"));
    let (o, asked) = run_job(Job::Copy(ts.clone()), Resolution::Skip);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!((asked, o.done_items), (0, 6));
    let names = zip_names(&zip);
    let expected = ["Readme.md", "a.txt", "src", "src/a.txt", "src/sub", "src/sub/b.bin", "src/sub/deep"];
    assert_eq!(names[..7], expected);
    assert_eq!(zip_read(&zip.join("src/sub/b.bin")), vec![7u8; BUFFER_SIZE * 2 + 5]);
    // Entries that were there are copied over unchanged.
    assert_eq!(zip_read(&zip.join("Readme.md")), vec![b'r'; 5000]);
    assert_eq!(zip_read(&zip.join("sub/deep/x.txt")), b"deep file");
    // Dates are kept (zip: 2 s steps).
    let local = fs::metadata(src.join("a.txt")).unwrap().modified().unwrap();
    let stored: SystemTime = vfs::open(&zip).unwrap().stat(&zip.join("src/a.txt")).unwrap().unwrap().modified.unwrap().into();
    assert!(local.duration_since(stored).unwrap_or_default() <= Duration::from_secs(2));

    // Again: every file is a conflict.
    let (o, asked) = run_job(Job::Copy(ts.clone()), Resolution::SkipAll);
    assert_eq!((asked, o.skipped), (1, 3));
    fs::write(src.join("a.txt"), b"changed").unwrap();
    let (o, _) = run_job(Job::Copy(ts.clone()), Resolution::OverwriteAll);
    assert!(o.errors.is_empty());
    assert_eq!(zip_read(&zip.join("src/a.txt")), b"changed");
    assert_eq!(zip_names(&zip).len(), names.len());

    // Into a folder inside, under a new name; then a move.
    let ts = plan_transfer(&[src.join("a.txt")], &zip.join("sub").join("new.txt")).unwrap();
    let (o, _) = run_job(Job::Copy(ts), Resolution::Skip);
    assert!(o.errors.is_empty());
    assert_eq!(zip_read(&zip.join("sub/new.txt")), b"changed");
    let ts = plan_transfer(std::slice::from_ref(&src), &zip.join("sub")).unwrap();
    let (o, _) = run_job(Job::Move(ts), Resolution::Skip);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert!(!src.exists());
    assert_eq!(zip_read(&zip.join("sub/src/sub/deep/c.txt")), b"c");
}

#[test]
fn updates_edited_entry() {
    let tmp = TempDir::new("zip-update");
    let zip = tmp.0.join("a.zip");
    crate::vfs::tests::make_zip(&zip);
    let entry = zip.join("sub").join("deep").join("x.txt");
    let opened = entry_stamp(&entry).unwrap();
    assert_eq!(opened.map(|s| s.0), Some(9));
    let copy = tmp.0.join("x.txt");

    // Saved in the editor: replaced without asking, the rest kept.
    fs::write(&copy, b"edited").unwrap();
    let (o, asked) = run_job(Job::Update { src: copy.clone(), dst: entry.clone(), expect: opened }, Resolution::Cancel);
    assert!(o.errors.is_empty() && !o.cancelled, "{:?}", o.errors);
    assert_eq!((asked, o.done_items), (0, 1));
    assert_eq!(zip_read(&entry), b"edited");
    assert_eq!(zip_names(&zip), ["Readme.md", "a.txt", "sub", "sub/deep", "sub/deep/x.txt"]);
    assert_eq!(zip_read(&zip.join("Readme.md")), vec![b'r'; 5000]);
    let saved = entry_stamp(&entry).unwrap();
    assert_eq!(saved.map(|s| s.0), Some(6));

    // Saved again, with the stamp from after the last save.
    fs::write(&copy, b"edited twice").unwrap();
    let (o, _) = run_job(Job::Update { src: copy.clone(), dst: entry.clone(), expect: saved }, Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(zip_read(&entry), b"edited twice");

    // Changed in the archive by someone else meanwhile: not overwritten.
    let other = tmp.0.join("other");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("x.txt"), b"someone else's change").unwrap();
    let theirs = entry_stamp(&entry).unwrap();
    let ts = plan_transfer(&[other.join("x.txt")], &zip.join("sub").join("deep")).unwrap();
    let (o, _) = run_job(Job::Copy(ts), Resolution::OverwriteAll);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    fs::write(&copy, b"mine").unwrap();
    let (o, _) = run_job(Job::Update { src: copy.clone(), dst: entry.clone(), expect: theirs }, Resolution::Overwrite);
    assert_eq!(o.errors.len(), 1);
    assert!(o.errors[0].1.contains("changed in the archive"), "{:?}", o.errors);
    assert_eq!(zip_read(&entry), b"someone else's change");

    // Removed meanwhile: not put back.
    let now = entry_stamp(&entry).unwrap();
    let (o, _) = run_job(Job::Delete { paths: vec![entry.clone()], to_trash: false }, Resolution::Cancel);
    assert!(o.errors.is_empty());
    let (o, _) = run_job(Job::Update { src: copy.clone(), dst: entry.clone(), expect: now }, Resolution::Overwrite);
    assert!(o.errors.len() == 1 && o.errors[0].1.contains("removed"), "{:?}", o.errors);
    assert_eq!(entry_stamp(&entry).unwrap(), None);

    // In a 7z it works the same way: the file is put back into the 7z.
    let seven = tmp.0.join("s.7z");
    let mut w = sevenz_rust2::ArchiveWriter::create(&seven).unwrap();
    w.push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("x.txt"), Some(&b"old"[..])).unwrap();
    w.finish().unwrap();
    let in_seven = seven.join("x.txt");
    let expect = entry_stamp(&in_seven).unwrap();
    let (o, _) = run_job(Job::Update { src: copy.clone(), dst: in_seven.clone(), expect }, Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(zip_read(&in_seven), b"mine");
}

/// Shift+F4 in a zip: an empty file is added with `expect: None`, which
/// refuses to replace a file or folder that exists by then.
#[test]
fn adds_new_empty_entry() {
    let tmp = TempDir::new("zip-new");
    let zip = tmp.0.join("a.zip");
    crate::vfs::tests::make_zip(&zip);
    let empty = tmp.0.join("new.txt");
    fs::write(&empty, b"").unwrap();
    let entry = zip.join("sub").join("new.txt");
    let (o, _) = run_job(Job::Update { src: empty.clone(), dst: entry.clone(), expect: None }, Resolution::Cancel);
    assert!(o.errors.is_empty() && !o.cancelled, "{:?}", o.errors);
    assert_eq!(zip_read(&entry), b"");
    assert_eq!(entry_stamp(&entry).unwrap().map(|s| s.0), Some(0));
    assert_eq!(zip_names(&zip).len(), 6);

    // It exists by now (e.g. added by another instance): not replaced.
    let before = fs::read(&zip).unwrap();
    fs::write(&empty, b"x").unwrap();
    let (o, _) = run_job(Job::Update { src: empty.clone(), dst: entry.clone(), expect: None }, Resolution::Overwrite);
    assert!(o.errors.len() == 1 && o.errors[0].1.contains("added to the archive meanwhile"), "{:?}", o.errors);
    // A folder of that name: refused, the zip untouched.
    let (o, _) = run_job(Job::Update { src: empty, dst: zip.join("sub").join("deep"), expect: None }, Resolution::Overwrite);
    assert_eq!(o.errors.len(), 1, "{:?}", o.errors);
    assert_eq!(fs::read(&zip).unwrap(), before);
}

#[test]
fn edits_inside_zip() {
    let tmp = TempDir::new("zip-edit");
    let zip = tmp.0.join("a.zip");
    crate::vfs::tests::make_zip(&zip);
    let ok = |job| {
        let (o, _) = run_job(job, Resolution::Cancel);
        assert!(o.errors.is_empty() && !o.cancelled, "{:?}", o.errors);
        o
    };

    // Deleting the only file of an implicit folder keeps the folder.
    let o = ok(Job::Delete { paths: vec![zip.join("sub/deep/x.txt")], to_trash: true });
    assert_eq!(o.done_items, 1);
    assert_eq!(zip_names(&zip), ["Readme.md", "a.txt", "sub", "sub/deep"]);

    ok(Job::MakeDir(zip.join("sub/new/inner")));
    assert_eq!(zip_names(&zip), ["Readme.md", "a.txt", "sub", "sub/deep", "sub/new", "sub/new/inner"]);
    let (o, _) = run_job(Job::MakeDir(zip.join("SUB")), Resolution::Cancel);
    assert_eq!(o.errors.len(), 1);

    // Rename a file (also case only) and a folder with its contents.
    ok(Job::Rename { from: zip.join("a.txt"), to: zip.join("b.txt") });
    ok(Job::Rename { from: zip.join("b.txt"), to: zip.join("B.txt") });
    ok(Job::Rename { from: zip.join("sub"), to: zip.join("folder") });
    assert_eq!(zip_names(&zip), ["B.txt", "Readme.md", "folder", "folder/deep", "folder/new", "folder/new/inner"]);
    assert_eq!(zip_read(&zip.join("B.txt")), b"hello zip");
    let (o, _) = run_job(Job::Rename { from: zip.join("B.txt"), to: zip.join("readme.md") }, Resolution::Cancel);
    assert_eq!(o.errors.len(), 1);

    // Copy and move within the archive.
    let ts = plan_transfer(&[zip.join("B.txt")], &zip.join("folder")).unwrap();
    ok(Job::Copy(ts));
    let ts = plan_transfer(&[zip.join("Readme.md")], &zip.join("folder").join("new")).unwrap();
    ok(Job::Move(ts));
    assert_eq!(zip_read(&zip.join("folder/B.txt")), b"hello zip");
    assert_eq!(zip_read(&zip.join("folder/new/Readme.md")), vec![b'r'; 5000]);
    assert_eq!(
        zip_names(&zip),
        ["B.txt", "folder", "folder/B.txt", "folder/deep", "folder/new", "folder/new/Readme.md", "folder/new/inner"]
    );

    ok(Job::Delete { paths: vec![zip.join("folder"), zip.join("B.txt")], to_trash: false });
    assert!(zip_names(&zip).is_empty());
}

/// A 7z with a run of two files (one block) and one file of its own.
fn make_7z(at: &Path) {
    let mut w = sevenz_rust2::ArchiveWriter::create(at).unwrap();
    let entries: Vec<sevenz_rust2::ArchiveEntry> =
        ["sub/deep/x.txt", "sub/Readme.md"].map(sevenz_rust2::ArchiveEntry::new_file).to_vec();
    let data: [&[u8]; 2] = [b"hello 7z", &[b'r'; 5000]];
    w.push_archive_entries(entries, data.into_iter().map(Into::into).collect()).unwrap();
    w.push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("a.txt"), Some(&b"hello 7z"[..])).unwrap();
    w.finish().unwrap();
}

#[test]
fn edits_inside_7z() {
    let tmp = TempDir::new("7z-edit");
    let seven = tmp.0.join("a.7z");
    make_7z(&seven);
    assert_eq!(zip_names(&seven), ["a.txt", "sub", "sub/Readme.md", "sub/deep", "sub/deep/x.txt"]);
    let ok = |job| {
        let (o, _) = run_job(job, Resolution::Cancel);
        assert!(o.errors.is_empty() && !o.cancelled, "{:?}", o.errors);
        o
    };

    // Deleting the only file of an implicit folder keeps the folder.
    let o = ok(Job::Delete { paths: vec![seven.join("sub/deep/x.txt")], to_trash: true });
    assert_eq!(o.done_items, 1);
    assert_eq!(zip_names(&seven), ["a.txt", "sub", "sub/Readme.md", "sub/deep"]);

    ok(Job::MakeDir(seven.join("sub/new/inner")));
    assert_eq!(
        zip_names(&seven),
        ["a.txt", "sub", "sub/Readme.md", "sub/deep", "sub/new", "sub/new/inner"]
    );
    let (o, _) = run_job(Job::MakeDir(seven.join("SUB")), Resolution::Cancel);
    assert_eq!(o.errors.len(), 1);

    // Rename a file (also case only) and a folder with its contents.
    ok(Job::Rename { from: seven.join("a.txt"), to: seven.join("b.txt") });
    ok(Job::Rename { from: seven.join("b.txt"), to: seven.join("B.txt") });
    ok(Job::Rename { from: seven.join("sub"), to: seven.join("folder") });
    assert_eq!(zip_names(&seven), ["B.txt", "folder", "folder/Readme.md", "folder/deep", "folder/new", "folder/new/inner"]);
    assert_eq!(zip_read(&seven.join("B.txt")), b"hello 7z");
    assert_eq!(zip_read(&seven.join("folder/Readme.md")), &[b'r'; 5000]);
    let (o, _) = run_job(Job::Rename { from: seven.join("B.txt"), to: seven.join("folder") }, Resolution::Cancel);
    assert_eq!(o.errors.len(), 1);

    // Copy and move within the archive.
    let ts = plan_transfer(&[seven.join("B.txt")], &seven.join("folder")).unwrap();
    ok(Job::Copy(ts));
    let ts = plan_transfer(&[seven.join("folder/Readme.md")], &seven.join("folder").join("new")).unwrap();
    ok(Job::Move(ts));
    assert_eq!(zip_read(&seven.join("folder/B.txt")), b"hello 7z");
    assert_eq!(zip_read(&seven.join("folder/new/Readme.md")), &[b'r'; 5000]);
    assert_eq!(
        zip_names(&seven),
        [
            "B.txt", "folder", "folder/B.txt", "folder/deep", "folder/new",
            "folder/new/Readme.md", "folder/new/inner"
        ]
    );

    // Pack a folder in, then drop everything.
    let local = tmp.0.join("in");
    fs::create_dir_all(local.join("deep")).unwrap();
    fs::write(local.join("deep/note.txt"), b"note").unwrap();
    ok(Job::Pack { sources: vec![local], archive: seven.clone(), password: None });
    assert_eq!(zip_read(&seven.join("in/deep/note.txt")), b"note");
    ok(Job::Delete { paths: vec![seven.join("in"), seven.join("folder"), seven.join("B.txt")], to_trash: false });
    assert!(zip_names(&seven).is_empty());
}

#[test]
fn edits_7z_with_a_folder_inside_a_solid_block() {
    // A folder between the files of a solid block: deleting a file
    // recompresses the block, adding one keeps it; nothing shifts.
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
    let tmp = TempDir::new("7z-solid-dir");
    let seven = tmp.0.join("s.7z");
    let mut w = ArchiveWriter::create(&seven).unwrap();
    let entries = vec![ArchiveEntry::new_file("one.txt"), ArchiveEntry::new_directory("dir"), ArchiveEntry::new_file("dir/two.txt"), ArchiveEntry::new_file("three.txt")];
    let data: [&[u8]; 4] = [b"first", b"", b"second", &[b'3'; 3000]];
    w.push_archive_entries(entries, data.into_iter().map(Into::into).collect()).unwrap();
    w.finish().unwrap();
    assert_eq!(zip_names(&seven), ["dir", "dir/two.txt", "one.txt", "three.txt"]);
    assert_eq!(zip_read(&seven.join("dir/two.txt")), b"second");

    let local = tmp.0.join("new.txt");
    fs::write(&local, b"added").unwrap();
    let (o, _) = run_job(Job::Copy(plan_transfer(std::slice::from_ref(&local), &seven).unwrap()), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(zip_names(&seven), ["dir", "dir/two.txt", "new.txt", "one.txt", "three.txt"]);
    assert_eq!(zip_read(&seven.join("one.txt")), b"first");
    assert_eq!(zip_read(&seven.join("dir/two.txt")), b"second");

    let (o, _) = run_job(Job::Delete { paths: vec![seven.join("one.txt")], to_trash: false }, Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(zip_names(&seven), ["dir", "dir/two.txt", "new.txt", "three.txt"]);
    assert_eq!(zip_read(&seven.join("dir/two.txt")), b"second");
    assert_eq!(zip_read(&seven.join("three.txt")), &[b'3'; 3000]);
    assert_eq!(zip_read(&seven.join("new.txt")), b"added");
}

#[test]
fn files_move_out_of_7z() {
    // A file moved out of a 7z into a folder, and copied back in.
    let tmp = TempDir::new("7z-out");
    let seven = tmp.0.join("a.7z");
    make_7z(&seven);
    let out = tmp.0.join("out");
    fs::create_dir(&out).unwrap();
    let (o, _) = run_job(Job::Move(plan_transfer(&[seven.join("sub/Readme.md")], &out).unwrap()), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(zip_read(&out.join("Readme.md")), &[b'r'; 5000]);
    assert_eq!(zip_names(&seven), ["a.txt", "sub", "sub/deep", "sub/deep/x.txt"]);
    let (o, _) = run_job(Job::Copy(plan_transfer(&[out.join("Readme.md")], &seven).unwrap()), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(zip_read(&seven.join("Readme.md")), &[b'r'; 5000]);
}

#[test]
fn encrypted_7z_is_not_changed() {
    // Encrypted files (names plain) and encrypted names (password given):
    // both refused, the archive untouched.
    use sevenz_rust2::{encoder_options::AesEncoderOptions, ArchiveEntry, ArchiveWriter, EncoderMethod};
    let tmp = TempDir::new("7z-aes");
    let local = tmp.0.join("note.txt");
    fs::write(&local, b"note").unwrap();
    for hide_names in [false, true] {
        let seven = tmp.0.join(format!("s{hide_names}.7z"));
        let mut w = ArchiveWriter::create(&seven).unwrap();
        w.set_content_methods(vec![AesEncoderOptions::new("pw".into()).into(), EncoderMethod::LZMA2.into()]);
        w.set_encrypt_header(hide_names);
        w.push_archive_entry(ArchiveEntry::new_file("x.txt"), Some(&b"secret"[..])).unwrap();
        w.finish().unwrap();
        if hide_names {
            assert!(vfs::try_password(&seven, "pw").unwrap());
        }
        let before = fs::read(&seven).unwrap();
        let (o, _) = run_job(Job::Copy(plan_transfer(std::slice::from_ref(&local), &seven).unwrap()), Resolution::Cancel);
        assert!(o.errors.len() == 1 && o.errors[0].1.contains("encrypted"), "{:?}", o.errors);
        assert_eq!(fs::read(&seven).unwrap(), before);
    }
}

/// Every file under `root` (relative `/` path, contents), sorted.
fn files_under(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = LocalFs
        .walk(root)
        .unwrap()
        .into_iter()
        .filter(|e| !e.is_dir())
        .map(|e| (inner_of(root, &e.path).unwrap(), fs::read(&e.path).unwrap()))
        .collect();
    out.sort();
    out
}

fn secret(p: &str) -> Option<Secret> {
    Some(Secret(p.into()))
}

#[test]
fn packs_encrypted_zip_and_7z() {
    let tmp = TempDir::new("pack-pw");
    let src = tree(&tmp.0);
    fs::create_dir_all(src.join("empty")).unwrap();
    fs::write(src.join("sub/nothing.txt"), b"").unwrap();
    for name in ["enc.zip", "enc.7z"] {
        let archive = tmp.0.join(name);
        let job = Job::Pack { sources: vec![src.clone()], archive: archive.clone(), password: secret("s3cret pw") };
        assert!(!format!("{job:?}").contains("s3cret"), "{job:?}");
        let (o, _) = run_job(job, Resolution::Cancel);
        assert!(o.errors.is_empty() && !o.cancelled, "{name}: {:?}", o.errors);
        let left: Vec<_> = fs::read_dir(&tmp.0).unwrap().flatten().map(|e| e.file_name()).collect();
        assert!(!left.iter().any(|n| n.to_string_lossy().contains(".rc")), "{name}: temp files left: {left:?}");

        if name.ends_with(".zip") {
            // Names show, every file is AES-encrypted, folders are plain.
            let mut zip = zip::ZipArchive::new(File::open(&archive).unwrap()).unwrap();
            for i in 0..zip.len() {
                let f = zip.by_index_raw(i).unwrap();
                assert_eq!(f.encrypted(), !f.is_dir(), "{name}: {:?}", f.name());
            }
            assert!(vfs::needs_password(&archive));
            let listed = vfs::list(&archive.join("src"), true).unwrap();
            assert!(listed.iter().any(|e| e.name == "a.txt"));
        } else {
            // The names are hidden too.
            let err = vfs::list(&archive, true).unwrap_err();
            assert!(err.to_string().contains(vfs::PASSWORD_REQUIRED), "{err}");
        }
        let err = vfs::open(&archive)
            .and_then(|v| v.read_files(&[archive.join("src/a.txt")], &mut |_, r| io::copy(r, &mut io::sink()).map(|_| true)));
        assert!(err.is_err(), "{name}: read without the password");

        assert!(!vfs::try_password(&archive, "wrong").unwrap(), "{name}");
        assert!(vfs::try_password(&archive, "s3cret pw").unwrap(), "{name}");
        let out = tmp.0.join(format!("out-{name}"));
        let (o, _) = run_job(Job::Unpack { archives: vec![archive.clone()], target: out.clone() }, Resolution::Cancel);
        assert!(o.errors.is_empty(), "{name}: {:?}", o.errors);
        assert_eq!(files_under(&out.join("src")), files_under(&src), "{name}");
        assert!(out.join("src/empty").is_dir(), "{name}");

        // An existing archive takes no password: refused, left as it was.
        let before = fs::read(&archive).unwrap();
        let job = Job::Pack { sources: vec![src.clone()], archive: archive.clone(), password: secret("pw") };
        let (o, _) = run_job(job, Resolution::Cancel);
        assert!(o.errors.len() == 1 && o.errors[0].1.contains("existing archive"), "{name}: {:?}", o.errors);
        assert_eq!(fs::read(&archive).unwrap(), before, "{name}");
    }
}

#[test]
fn password_refused_for_tar_and_empty() {
    let tmp = TempDir::new("pack-pw-tar");
    let src = tree(&tmp.0);
    for name in ["a.tar", "a.tar.gz", "a.tgz", "a.tar.bz2", "a.txt.gz"] {
        let archive = tmp.0.join(name);
        let job = Job::Pack { sources: vec![src.clone()], archive: archive.clone(), password: secret("pw") };
        let (o, _) = run_job(job, Resolution::Cancel);
        assert!(o.errors.len() == 1 && o.errors[0].1 == vfs::NO_ENCRYPTION, "{name}: {:?}", o.errors);
        assert!(!archive.exists(), "{name}");
    }
    assert!(Rewrite::begin(&tmp.0.join("b.tar"), Some("pw")).is_err());
    assert!(!tmp.0.join("b.tar").exists());
    let archive = tmp.0.join("e.zip");
    let (o, _) = run_job(Job::Pack { sources: vec![src], archive: archive.clone(), password: secret("") }, Resolution::Cancel);
    assert!(o.errors.len() == 1 && o.errors[0].1.contains("empty"), "{:?}", o.errors);
    assert!(!archive.exists());
}

#[test]
fn cancelled_encrypted_pack_leaves_nothing() {
    struct CancelAtArchive(Arc<Control>, PathBuf);
    impl Reporter for CancelAtArchive {
        fn progress(&mut self, p: &Progress) {
            if p.current.as_deref() == Some(self.1.as_path()) {
                self.0.cancel();
            }
        }
        fn conflict(&mut self, _: Conflict) -> Resolution {
            Resolution::Cancel
        }
    }
    let tmp = TempDir::new("pack-pw-cancel");
    let src = tree(&tmp.0);
    for name in ["c.zip", "c.7z"] {
        let archive = tmp.0.join(name);
        let control = Arc::new(Control::default());
        let job = Job::Pack { sources: vec![src.clone()], archive: archive.clone(), password: secret("pw") };
        let o = run(&job, &control, &mut CancelAtArchive(control.clone(), archive.clone()));
        assert!(o.cancelled, "{name}");
        let left: Vec<_> = fs::read_dir(&tmp.0).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, ["src"], "{name}");
        assert_eq!(files_under(&src).len(), 3, "{name}: sources kept");
    }
}

#[test]
fn cancelled_7z_write_leaves_archive_intact() {
    let tmp = TempDir::new("7z-fail");
    let seven = tmp.0.join("a.7z");
    make_7z(&seven);
    let original = fs::read(&seven).unwrap();
    let no_temp = || {
        let left: Vec<_> =
            fs::read_dir(&tmp.0).unwrap().flatten().filter(|e| {
                let entry = e.file_name();
                let n = entry.to_string_lossy();
                n.ends_with(".rctmp") || n.ends_with(".rcspool")
            }).collect();
        assert!(left.is_empty(), "temp files left behind: {:?}", left);
    };

    // Cancelled while writing: the temp file exists by the second report.
    struct CancelOnSecondProgress(Arc<Control>, usize);
    impl Reporter for CancelOnSecondProgress {
        fn progress(&mut self, p: &Progress) {
            self.1 += 1;
            if self.1 >= 2 && p.current.is_some() {
                self.0.cancel();
            }
        }
        fn conflict(&mut self, _: Conflict) -> Resolution {
            Resolution::Cancel
        }
    }
    let control = Arc::new(Control::default());
    let ts = plan_transfer(&[seven.join("a.txt")], &seven.join("sub")).unwrap();
    let o = run(&Job::Move(ts), &control, &mut CancelOnSecondProgress(control.clone(), 0));
    assert!(o.cancelled && o.errors.is_empty());
    assert_eq!(fs::read(&seven).unwrap(), original);
    no_temp();

    // Cancelled at a conflict: a disk file copied into the archive twice.
    let local = tmp.0.join("note.txt");
    fs::write(&local, b"note").unwrap();
    let (o, _) = run_job(Job::Copy(plan_transfer(std::slice::from_ref(&local), &seven).unwrap()), Resolution::Cancel);
    assert_eq!(o.done_items, 1);
    let with_copy = fs::read(&seven).unwrap();
    // Cancelled at the conflict of the same copy again.
    let (o, asked) = run_job(Job::Copy(plan_transfer(&[local], &seven).unwrap()), Resolution::Cancel);
    assert!(o.cancelled && asked == 1);
    assert_eq!(fs::read(&seven).unwrap(), with_copy);
    no_temp();

    // The temp file can't be made: an error, the archive is untouched.
    let blocker = tmp.0.join(format!(".a.7z.{}.rctmp", std::process::id()));
    fs::create_dir(&blocker).unwrap();
    let (o, _) = run_job(Job::Delete { paths: vec![seven.join("sub/deep/x.txt")], to_trash: false }, Resolution::Cancel);
    assert_eq!(o.errors.len(), 1);
    assert_eq!(fs::read(&seven).unwrap(), with_copy);
    fs::remove_dir(&blocker).unwrap();
    no_temp();
}

#[test]
fn failed_or_cancelled_zip_write_leaves_archive_intact() {
    let tmp = TempDir::new("zip-fail");
    let src = tree(&tmp.0);
    let zip = tmp.0.join("a.zip");
    crate::vfs::tests::make_zip(&zip);
    let original = fs::read(&zip).unwrap();
    let ts = plan_transfer(std::slice::from_ref(&src), &zip).unwrap();

    // Cancelled while writing (when it starts rewriting the archive).
    struct CancelOnProgress(Arc<Control>, PathBuf);
    impl Reporter for CancelOnProgress {
        fn progress(&mut self, p: &Progress) {
            if p.current.as_ref() == Some(&self.1) {
                self.0.cancel();
            }
        }
        fn conflict(&mut self, _: Conflict) -> Resolution {
            Resolution::Cancel
        }
    }
    let control = Arc::new(Control::default());
    let o = run(&Job::Move(ts.clone()), &control, &mut CancelOnProgress(control.clone(), zip.clone()));
    assert!(o.cancelled && o.errors.is_empty());
    assert_eq!(o.done_items, 0);
    assert_eq!(fs::read(&zip).unwrap(), original);
    assert!(src.join("sub/b.bin").exists());

    // Cancelled at a conflict.
    let (o, _) = run_job(Job::Copy(plan_transfer(&[src.join("a.txt")], &zip).unwrap()), Resolution::Skip);
    assert!(o.errors.is_empty());
    let with_a = fs::read(&zip).unwrap();
    let (o, asked) = run_job(Job::Copy(plan_transfer(&[src.join("a.txt")], &zip).unwrap()), Resolution::Cancel);
    assert!(o.cancelled && asked == 1);
    assert_eq!(fs::read(&zip).unwrap(), with_a);

    // The temp file can't be made: an error, the archive is untouched.
    let blocker = tmp.0.join(format!(".a.zip.{}.rctmp", std::process::id()));
    fs::create_dir(&blocker).unwrap();
    let before = fs::read(&zip).unwrap();
    let (o, _) = run_job(Job::Delete { paths: vec![zip.join("Readme.md")], to_trash: false }, Resolution::Cancel);
    assert_eq!(o.errors.len(), 1);
    assert_eq!(fs::read(&zip).unwrap(), before);
    fs::remove_dir(&blocker).unwrap();
    // No temp files left behind.
    let left: Vec<_> = fs::read_dir(&tmp.0).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".rctmp")).collect();
    assert!(left.is_empty());
}

#[test]
fn rewriting_keeps_encrypted_entries() {
    use std::io::Write as _;
    let tmp = TempDir::new("zip-aes");
    let zip = tmp.0.join("s.zip");
    let mut w = zip::ZipWriter::new(File::create(&zip).unwrap());
    let opts = zip::write::SimpleFileOptions::default();
    w.start_file("plain.txt", opts).unwrap();
    w.write_all(b"open").unwrap();
    w.start_file("aes.txt", opts.with_aes_encryption(zip::AesMode::Aes256, "pw")).unwrap();
    w.write_all(b"classified").unwrap();
    w.finish().unwrap();
    let (o, _) = run_job(Job::Delete { paths: vec![zip.join("plain.txt")], to_trash: false }, Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    let (o, _) = run_job(Job::Rename { from: zip.join("aes.txt"), to: zip.join("renamed.txt") }, Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(zip_names(&zip), ["renamed.txt"]);
    assert!(vfs::try_password(&zip, "pw").unwrap());
    assert_eq!(zip_read(&zip.join("renamed.txt")), b"classified");
}

/// A zip made by 7-Zip with ZipCrypto (password "abc"): `keep.txt`
/// ("kept secret") and `drop.txt`.
const ZIPCRYPTO: &[u8] = &[
    0x50, 0x4b, 0x03, 0x04, 0x14, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21, 0x50, 0x83, 0x16, 0xdc, 0x8c, 0x0d, 0x00,
    0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x64, 0x72, 0x6f, 0x70, 0x2e, 0x74, 0x78, 0x74, 0x4e, 0x74,
    0xbf, 0x62, 0x69, 0xf4, 0x90, 0x7a, 0x21, 0x96, 0x48, 0xb2, 0xd2, 0x50, 0x4b, 0x03, 0x04, 0x14, 0x00, 0x01, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x21, 0x50, 0xc1, 0x43, 0xd8, 0xd5, 0x17, 0x00, 0x00, 0x00, 0x0b, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00,
    0x00, 0x6b, 0x65, 0x65, 0x70, 0x2e, 0x74, 0x78, 0x74, 0x84, 0x60, 0x33, 0x13, 0x22, 0x38, 0x14, 0x98, 0xc5, 0x7e, 0xb4,
    0xc6, 0x0b, 0xe7, 0xa6, 0xdd, 0xc8, 0xf9, 0x08, 0x14, 0x02, 0xe5, 0x76, 0x50, 0x4b, 0x01, 0x02, 0x3f, 0x00, 0x14, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21, 0x50, 0x83, 0x16, 0xdc, 0x8c, 0x0d, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x08, 0x00, 0x24, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x64, 0x72,
    0x6f, 0x70, 0x2e, 0x74, 0x78, 0x74, 0x0a, 0x00, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x18, 0x00, 0x00, 0x98,
    0x40, 0x07, 0x2e, 0xc0, 0xd5, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x50, 0x4b, 0x01, 0x02, 0x3f, 0x00, 0x14, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21, 0x50, 0xc1, 0x43,
    0xd8, 0xd5, 0x17, 0x00, 0x00, 0x00, 0x0b, 0x00, 0x00, 0x00, 0x08, 0x00, 0x24, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x20, 0x00, 0x00, 0x00, 0x33, 0x00, 0x00, 0x00, 0x6b, 0x65, 0x65, 0x70, 0x2e, 0x74, 0x78, 0x74, 0x0a, 0x00, 0x20, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x18, 0x00, 0x00, 0x98, 0x40, 0x07, 0x2e, 0xc0, 0xd5, 0x01, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x50, 0x4b, 0x05, 0x06, 0x00, 0x00, 0x00, 0x00,
    0x02, 0x00, 0x02, 0x00, 0xb4, 0x00, 0x00, 0x00, 0x70, 0x00, 0x00, 0x00, 0x00, 0x00,
];

#[test]
fn zipcrypto_entries_survive_a_rewrite() {
    let tmp = TempDir::new("zipcrypto");
    let zip = tmp.0.join("zc.zip");
    fs::write(&zip, ZIPCRYPTO).unwrap();
    assert!(vfs::needs_password(&zip));
    assert!(!vfs::try_password(&zip, "abd").unwrap());
    assert!(vfs::try_password(&zip, "abc").unwrap());
    assert_eq!(zip_read(&zip.join("keep.txt")), b"kept secret");
    // Deleting an entry keeps the encrypted one encrypted and readable.
    let (o, _) = run_job(Job::Delete { paths: vec![zip.join("drop.txt")], to_trash: false }, Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_ne!(fs::read(&zip).unwrap(), ZIPCRYPTO);
    assert_eq!(zip_names(&zip), ["keep.txt"]);
    assert_eq!(zip_read(&zip.join("keep.txt")), b"kept secret");
    // Renaming it keeps it encrypted too.
    let (o, _) = run_job(Job::Rename { from: zip.join("keep.txt"), to: zip.join("moved.txt") }, Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(zip_names(&zip), ["moved.txt"]);
    assert_eq!(zip_read(&zip.join("moved.txt")), b"kept secret");
    // A plain file can be added next to it.
    let local = tmp.0.join("note.txt");
    fs::write(&local, b"note").unwrap();
    let (o, _) = run_job(Job::Copy(plan_transfer(std::slice::from_ref(&local), &zip).unwrap()), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(zip_read(&zip.join("note.txt")), b"note");
    assert_eq!(zip_read(&zip.join("moved.txt")), b"kept secret");
}

#[test]
fn copies_and_moves_between_archives() {
    struct Asked(Vec<PathBuf>);
    impl Reporter for Asked {
        fn progress(&mut self, _: &Progress) {}
        fn conflict(&mut self, c: Conflict) -> Resolution {
            self.0.push(c.src);
            Resolution::Skip
        }
    }
    let staging_left = || {
        let prefix = format!("copy-{}-", std::process::id());
        fs::read_dir(vfs::temp_root()).into_iter().flatten().flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(&prefix))
    };
    let tmp = TempDir::new("zip-zip");
    let from = tmp.0.join("from.zip");
    let to = tmp.0.join("to.zip");
    crate::vfs::tests::make_zip(&from);
    crate::vfs::tests::make_zip(&to);
    let from_names = zip_names(&from);

    // A folder and a file into a folder of the other zip.
    let ts = plan_transfer(&[from.join("sub"), from.join("Readme.md")], &to.join("sub")).unwrap();
    assert_eq!(ts[0].dst, to.join("sub").join("sub"));
    let (o, asked) = run_job(Job::Copy(ts.clone()), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(asked, 0);
    // Counted once, though extracted and then packed.
    assert_eq!((o.done_items, o.done_bytes), (4, 5009));
    assert_eq!(zip_read(&to.join("sub/sub/deep/x.txt")), b"deep file");
    assert_eq!(zip_read(&to.join("sub/Readme.md")), vec![b'r'; 5000]);
    assert!(zip_names(&to).contains(&"sub/sub/deep".to_string()));
    // Entries that were there are kept.
    assert_eq!(zip_read(&to.join("sub/deep/x.txt")), b"deep file");
    assert_eq!(zip_read(&to.join("a.txt")), b"hello zip");
    assert_eq!(zip_names(&from), from_names);
    assert!(!staging_left());

    // Again: questions name the original files, skipped ones stay.
    let mut r = Asked(Vec::new());
    let o = run(&Job::Copy(ts), &Control::default(), &mut r);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    r.0.sort();
    assert_eq!(r.0, [from.join("Readme.md"), from.join("sub").join("deep").join("x.txt")]);
    assert_eq!(o.skipped, 2);

    // A move deletes the source once it's in.
    let ts = plan_transfer(&[from.join("a.txt")], &to.join("sub")).unwrap();
    let (o, _) = run_job(Job::Move(ts), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(zip_read(&to.join("sub/a.txt")), b"hello zip");
    assert!(!zip_names(&from).contains(&"a.txt".to_string()));
    assert!(!staging_left());

    // From a tar: copying and moving work (tars can be changed too).
    let tar = tmp.0.join("t.tar");
    crate::vfs::tests::make_tar(File::create(&tar).unwrap());
    let ts = plan_transfer(&[tar.join("docs")], &to).unwrap();
    let (o, _) = run_job(Job::Copy(ts), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(zip_read(&to.join("docs/one.txt")), b"first");
    let ts = plan_transfer(&[tar.join("top.txt")], &to).unwrap();
    let (o, _) = run_job(Job::Move(ts), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(zip_read(&to.join("top.txt")), vec![b't'; 3000]);
    assert!(!zip_names(&tar).contains(&"top.txt".to_string()));

    // From a 7z: moving works, and the file is dropped from the 7z.
    let seven = tmp.0.join("s.7z");
    let mut w = sevenz_rust2::ArchiveWriter::create(&seven).unwrap();
    w.push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("x.txt"), Some(&b"seven"[..])).unwrap();
    w.finish().unwrap();
    let ts = plan_transfer(&[seven.join("x.txt")], &to).unwrap();
    let (o, _) = run_job(Job::Move(ts), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(zip_read(&to.join("x.txt")), b"seven");
    assert_eq!(entry_stamp(&seven.join("x.txt")).unwrap(), None);

    // Into a tar and into a 7z: added.
    let ts = plan_transfer(&[from.join("Readme.md")], &tar).unwrap();
    let (o, _) = run_job(Job::Copy(ts), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(zip_read(&tar.join("Readme.md")), vec![b'r'; 5000]);
    let ts = plan_transfer(&[from.join("Readme.md")], &seven).unwrap();
    let (o, _) = run_job(Job::Copy(ts), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(zip_read(&seven.join("Readme.md")), vec![b'r'; 5000]);
    assert!(!staging_left());
}

#[test]
fn writes_into_nested_archives() {
    let tmp = TempDir::new("nested");
    let src = tree(&tmp.0);
    let inner = tmp.0.join("inner.zip");
    crate::vfs::tests::make_zip(&inner);
    let (o, _) = run_job(Job::Pack { sources: vec![inner.clone()], archive: tmp.0.join("outer.zip"), password: None }, Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    let outer = tmp.0.join("outer.zip");
    let nested = outer.join("inner.zip");
    assert_eq!(vfs::archive_writable(&nested), Some(true));
    let ok = |job: Job| {
        let what = format!("{job:?}");
        let (o, _) = run_job(job, Resolution::OverwriteAll);
        assert!(o.errors.is_empty() && !o.cancelled, "{what}: {:?}", o.errors);
        o
    };

    // Copy in, rename, new folder, delete: the inner zip is rewritten
    // and put back into the outer one.
    let ts = plan_transfer(&[src.join("a.txt")], &nested).unwrap();
    assert_eq!(ts[0].dst, nested.join("a.txt"));
    let o = ok(Job::Copy(ts));
    assert_eq!(o.done_items, 1);
    assert_eq!(zip_read(&nested.join("a.txt")), b"aaa");
    ok(Job::Rename { from: nested.join("a.txt"), to: nested.join("b.txt") });
    ok(Job::MakeDir(nested.join("new")));
    ok(Job::Delete { paths: vec![nested.join("Readme.md")], to_trash: false });
    assert_eq!(zip_names(&nested), ["b.txt", "new", "sub", "sub/deep", "sub/deep/x.txt"]);
    assert_eq!(zip_names(&outer), ["inner.zip"]);
    // The outer zip itself holds the change (read without the mount).
    let mut z = zip::ZipArchive::new(File::open(&outer).unwrap()).unwrap();
    let mut bytes = Vec::new();
    z.by_name("inner.zip").unwrap().read_to_end(&mut bytes).unwrap();
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut b = String::new();
    z.by_name("b.txt").unwrap().read_to_string(&mut b).unwrap();
    assert_eq!(b, "aaa");

    // F4 save-back into it.
    let entry = nested.join("b.txt");
    let stamp = entry_stamp(&entry).unwrap();
    let copy = tmp.0.join("edited.txt");
    fs::write(&copy, b"edited").unwrap();
    ok(Job::Update { src: copy, dst: entry.clone(), expect: stamp });
    assert_eq!(zip_read(&entry), b"edited");

    // Refused inside: both untouched.
    let before = fs::read(&outer).unwrap();
    let (o, _) = run_job(Job::MakeDir(nested.join("NEW")), Resolution::Cancel);
    assert_eq!(o.errors.len(), 1);
    assert_eq!(fs::read(&outer).unwrap(), before);
    // The outer zip can't be replaced (read-only file): an error, both
    // zips as they were, no temp files left.
    let writable = fs::metadata(&outer).unwrap().permissions();
    let mut perms = writable.clone();
    perms.set_readonly(true);
    fs::set_permissions(&outer, perms).unwrap();
    let (o, _) = run_job(Job::MakeDir(nested.join("other")), Resolution::Cancel);
    fs::set_permissions(&outer, writable).unwrap();
    assert_eq!(o.errors.len(), 1, "{:?}", o.errors);
    assert_eq!(fs::read(&outer).unwrap(), before);
    assert_eq!(zip_names(&nested), ["b.txt", "new", "sub", "sub/deep", "sub/deep/x.txt"]);
    let names = fs::read_dir(&tmp.0).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
    assert!(!names.into_iter().any(|n| n.contains(".rctmp")));
    let staged = fs::read_dir(vfs::temp_root()).into_iter().flatten().flatten();
    let prefix = format!("copy-nested-{}-", std::process::id());
    assert!(!staged.into_iter().any(|e| e.file_name().to_string_lossy().starts_with(&prefix)));

    // Reading out of it works: copy out and unpack.
    let out = tmp.0.join("out");
    let (o, _) = run_job(Job::Copy(plan_transfer(&[nested.join("sub")], &out.join("x")).unwrap()), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(fs::read(out.join("x/deep/x.txt")).unwrap(), b"deep file");
    let (o, _) = run_job(Job::Unpack { archives: vec![nested.clone()], target: out.join("all") }, Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(fs::read(out.join("all/b.txt")).unwrap(), b"edited");
    let _ = fs::remove_dir_all(vfs::temp_path(&nested).parent().unwrap());
}

#[test]
fn packs_and_unpacks_plain_7z() {
    // Pack → list → unpack keeps contents, empty files and folders, and
    // file and folder dates.
    let tmp = TempDir::new("pack-7z");
    let src = tree(&tmp.0);
    fs::create_dir_all(src.join("empty")).unwrap();
    fs::write(src.join("sub/nothing.txt"), b"").unwrap();
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    File::options().write(true).open(src.join("a.txt")).unwrap().set_modified(old).unwrap();
    set_dir_modified(&src.join("sub").join("deep"), old).unwrap();
    let archive = tmp.0.join("p.7z");
    let (o, _) = run_job(Job::Pack { sources: vec![src.clone()], archive: archive.clone(), password: None }, Resolution::Cancel);
    assert!(o.errors.is_empty() && !o.cancelled, "{:?}", o.errors);
    assert!(!vfs::needs_password(&archive));
    assert_eq!(
        zip_names(&archive),
        ["src", "src/a.txt", "src/empty", "src/sub", "src/sub/b.bin", "src/sub/deep", "src/sub/deep/c.txt", "src/sub/nothing.txt"]
    );
    let listed = vfs::list(&archive.join("src"), true).unwrap();
    let a = listed.iter().find(|e| e.name == "a.txt").unwrap();
    assert_eq!(a.size, 3);
    assert_eq!(a.modified.unwrap().timestamp(), 1_500_000_000);

    let out = tmp.0.join("out");
    let (o, _) = run_job(Job::Unpack { archives: vec![archive], target: out.clone() }, Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(files_under(&out.join("src")), files_under(&src));
    assert!(out.join("src/empty").is_dir());
    assert_eq!(fs::metadata(out.join("src/a.txt")).unwrap().modified().unwrap(), old);
    let got = fs::metadata(out.join("src/sub/deep")).unwrap().modified().unwrap();
    assert!(got.duration_since(old).unwrap_or_default() <= Duration::from_secs(2), "{got:?}");
}

#[test]
fn packs_and_unpacks() {
    let tmp = TempDir::new("pack");
    let src = tree(&tmp.0);
    let archive = tmp.0.join("out").join("new.zip");
    fs::create_dir(tmp.0.join("out")).unwrap();
    let sources = vec![src.join("sub"), src.join("a.txt")];
    let (o, _) = run_job(Job::Pack { sources: sources.clone(), archive: archive.clone(), password: None }, Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(zip_names(&archive), ["a.txt", "sub", "sub/b.bin", "sub/deep", "sub/deep/c.txt"]);
    // Packing again into it asks about each file.
    let (o, asked) = run_job(Job::Pack { sources, archive: archive.clone(), password: None }, Resolution::SkipAll);
    assert_eq!((asked, o.skipped), (1, 3));

    // A folder's date survives the round trip.
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    set_dir_modified(&src.join("sub").join("deep"), old).unwrap();
    let (o, _) = run_job(Job::Pack { sources: vec![src.join("sub")], archive: tmp.0.join("d.zip"), password: None }, Resolution::OverwriteAll);
    assert!(o.errors.is_empty());

    let target = tmp.0.join("unpacked");
    let job = Job::Unpack { archives: vec![archive], target: target.clone() };
    let (o, _) = run_job(job, Resolution::OverwriteAll);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(fs::read(target.join("a.txt")).unwrap(), b"aaa");
    assert_eq!(fs::read(target.join("sub/b.bin")).unwrap(), vec![7u8; BUFFER_SIZE * 2 + 5]);
    let dated = tmp.0.join("dated");
    let (o, _) = run_job(Job::Unpack { archives: vec![tmp.0.join("d.zip")], target: dated.clone() }, Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    let got = fs::metadata(dated.join("sub").join("deep")).unwrap().modified().unwrap();
    assert!(got.duration_since(old).unwrap_or_default() <= Duration::from_secs(2), "{got:?}");

    // A 7z can be changed too: packing adds a file, and its old entries
    // are kept; deleting rewrites it without one.
    let seven = tmp.0.join("b.7z");
    let mut w = sevenz_rust2::ArchiveWriter::create(&seven).unwrap();
    w.push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("x.txt"), Some(&b"x"[..])).unwrap();
    w.finish().unwrap();
    let ts = plan_transfer(&[target.join("a.txt")], &seven).unwrap();
    let (o, _) = run_job(Job::Copy(ts), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(zip_read(&seven.join("a.txt")), b"aaa");
    assert_eq!(zip_read(&seven.join("x.txt")), b"x");
    let (o, _) = run_job(Job::Delete { paths: vec![seven.join("x.txt")], to_trash: false }, Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(entry_stamp(&seven.join("x.txt")).unwrap(), None);
    assert_eq!(zip_read(&seven.join("a.txt")), b"aaa");
}

#[test]
fn moves_and_merges() {
    let tmp = TempDir::new("move");
    let src = tree(&tmp.0);
    let dest = tmp.0.join("dest");
    fs::create_dir(&dest).unwrap();

    // Pre-existing folder with one clashing file forces the copy path.
    fs::create_dir_all(dest.join("src/sub")).unwrap();
    fs::write(dest.join("src/sub/b.bin"), b"x").unwrap();

    let ts = plan_transfer(std::slice::from_ref(&src), &dest).unwrap();
    let (o, asked) = run_job(Job::Move(ts), Resolution::SkipAll);
    assert_eq!(asked, 1);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(fs::read(dest.join("src/a.txt")).unwrap(), b"aaa");
    // Skipped file stays in the source; everything else moved.
    assert!(src.join("sub/b.bin").exists());
    assert!(!src.join("a.txt").exists());
    assert!(!src.join("sub/deep").exists());

    // Plain rename path.
    let ts = plan_transfer(&[dest.join("src/a.txt")], &tmp.0.join("renamed.txt")).unwrap();
    let (o, _) = run_job(Job::Move(ts), Resolution::Cancel);
    assert!(o.errors.is_empty());
    assert!(tmp.0.join("renamed.txt").exists());
}

#[test]
fn deletes_permanently_including_readonly() {
    let tmp = TempDir::new("delete");
    let src = tree(&tmp.0);
    let ro = src.join("sub/deep/c.txt");
    let mut perms = fs::metadata(&ro).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&ro, perms).unwrap();

    let (o, _) = run_job(Job::Delete { paths: vec![src.clone()], to_trash: false }, Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert!(!src.exists());
    assert_eq!(o.done_items, 6);
}

#[test]
fn rejects_copy_into_itself() {
    let tmp = TempDir::new("self");
    let src = tree(&tmp.0);
    assert!(plan_transfer(std::slice::from_ref(&src), &src.join("sub")).is_err());
    assert!(plan_transfer(&[src.join("a.txt")], &src).is_err());
    assert!(plan_transfer(&[src.join("a.txt")], &src.join("A.TXT")).is_err() == cfg!(windows));
}

/// A sandbox with `target/inside.txt` and `src/` holding a junction `j`
/// to `target`.
#[cfg(windows)]
fn junction_tree(root: &Path) -> (PathBuf, PathBuf) {
    let target = root.join("target");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("inside.txt"), b"keep me").unwrap();
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();
    junction::create(&target, src.join("j")).unwrap();
    (src, target)
}

#[cfg(windows)]
fn assert_target_intact(target: &Path) {
    assert_eq!(fs::read(target.join("inside.txt")).unwrap(), b"keep me");
}

#[cfg(windows)]
#[test]
fn copies_junction_as_junction() {
    let tmp = TempDir::new("junction-copy");
    let (src, target) = junction_tree(&tmp.0);
    if crate::junction_untrusted(&src.join("j")) {
        return;
    }
    let dest = tmp.0.join("dest");
    fs::create_dir(&dest).unwrap();

    let ts = plan_transfer(std::slice::from_ref(&src), &dest).unwrap();
    let (o, _) = run_job(Job::Copy(ts), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    let copy = dest.join("src/j");
    assert!(junction::exists(&copy).unwrap());
    assert_eq!(normalize(&junction::get_target(&copy).unwrap()), normalize(&target));
    assert_eq!(fs::read(copy.join("inside.txt")).unwrap(), b"keep me");
    assert_eq!(fs::read_dir(&target).unwrap().count(), 1);

    // The link alone, too; copying it into its own target is fine.
    let ts = plan_transfer(&[src.join("j")], &target).unwrap();
    let (o, _) = run_job(Job::Copy(ts), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert!(junction::exists(target.join("j")).unwrap());
    fs::remove_dir(target.join("j")).unwrap();
    assert_target_intact(&target);
}

#[cfg(windows)]
#[test]
fn overwrites_link_not_its_target() {
    let tmp = TempDir::new("junction-over");
    let (src, target) = junction_tree(&tmp.0);
    let other = tmp.0.join("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("o.txt"), b"o").unwrap();
    let dest = tmp.0.join("dest");
    fs::create_dir(&dest).unwrap();
    junction::create(&other, dest.join("j")).unwrap();

    let ts = plan_transfer(&[src.join("j")], &dest).unwrap();
    let (o, asked) = run_job(Job::Copy(ts.clone()), Resolution::Skip);
    assert_eq!((asked, o.skipped), (1, 1));
    let (o, _) = run_job(Job::Copy(ts), Resolution::Overwrite);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(normalize(&junction::get_target(dest.join("j")).unwrap()), normalize(&target));
    assert_eq!(fs::read(other.join("o.txt")).unwrap(), b"o");
    assert_target_intact(&target);

    // A real folder in the way is an error, and left alone.
    fs::create_dir(dest.join("k")).unwrap();
    let ts = plan_transfer(&[src.join("j")], &dest.join("k")).unwrap();
    assert_eq!(ts[0].dst, dest.join("k/j"));
    fs::create_dir(dest.join("k/j")).unwrap();
    let (o, _) = run_job(Job::Copy(ts), Resolution::Overwrite);
    assert_eq!(o.errors.len(), 1);
    assert!(dest.join("k/j").is_dir() && !is_link(&dest.join("k/j")));
}

#[cfg(windows)]
#[test]
fn moves_junction_without_touching_target() {
    let tmp = TempDir::new("junction-move");
    let (src, target) = junction_tree(&tmp.0);
    if crate::junction_untrusted(&src.join("j")) {
        return;
    }
    let dest = tmp.0.join("dest");

    // Rename path.
    let ts = plan_transfer(&[src.join("j")], &tmp.0.join("renamed")).unwrap();
    let (o, _) = run_job(Job::Move(ts), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert!(junction::exists(tmp.0.join("renamed")).unwrap());
    assert!(fs::symlink_metadata(src.join("j")).is_err());
    assert_target_intact(&target);

    // Copy + delete path (merging into an existing folder, as across drives).
    fs::rename(tmp.0.join("renamed"), src.join("j")).unwrap();
    fs::create_dir_all(dest.join("src")).unwrap();
    let ts = plan_transfer(std::slice::from_ref(&src), &dest).unwrap();
    let (o, _) = run_job(Job::Move(ts), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert!(!src.exists());
    assert!(junction::exists(dest.join("src/j")).unwrap());
    assert_target_intact(&target);
}

#[cfg(windows)]
#[test]
fn deletes_junction_only() {
    let tmp = TempDir::new("junction-delete");
    let (src, target) = junction_tree(&tmp.0);
    let (o, _) = run_job(Job::Delete { paths: vec![src.clone()], to_trash: false }, Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert!(!src.exists());
    assert_target_intact(&target);
    assert_eq!(fs::read_dir(&target).unwrap().count(), 1);
}

/// Symlinks need developer mode or admin rights on Windows; skipped
/// (with a note) without them.
#[test]
fn copies_symlinks_as_links() {
    let tmp = TempDir::new("symlink");
    let target = tmp.0.join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("inside.txt"), b"keep me").unwrap();
    let src = tmp.0.join("src");
    fs::create_dir(&src).unwrap();
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_dir(r"..\target", src.join("d"))
        .and_then(|_| std::os::windows::fs::symlink_file(r"..\target\inside.txt", src.join("f")));
    #[cfg(not(windows))]
    let made = std::os::unix::fs::symlink("../target", src.join("d"))
        .and_then(|_| std::os::unix::fs::symlink("../target/inside.txt", src.join("f")));
    if let Err(e) = made {
        eprintln!("skipping symlink test: {e}");
        return;
    }
    let dest = tmp.0.join("dest");
    fs::create_dir(&dest).unwrap();
    let ts = plan_transfer(std::slice::from_ref(&src), &dest).unwrap();
    let (o, _) = run_job(Job::Copy(ts), Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    for name in ["d", "f"] {
        let copy = dest.join("src").join(name);
        assert!(is_link(&copy), "{name}");
        assert_eq!(fs::read_link(&copy).unwrap(), fs::read_link(src.join(name)).unwrap());
    }

    let (o, _) = run_job(Job::Delete { paths: vec![dest.clone(), src.clone()], to_trash: false }, Resolution::Cancel);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert!(!dest.exists() && !src.exists());
    assert_eq!(fs::read(target.join("inside.txt")).unwrap(), b"keep me");
}

#[test]
fn records_undo_for_completed_items_only() {
    use crate::undo::UndoStep;
    let tmp = TempDir::new("undo-record");
    let (src, dst) = (tmp.0.join("src"), tmp.0.join("dst"));
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dst).unwrap();
    for n in ["a", "b"] {
        fs::write(src.join(n), n).unwrap();
    }
    fs::write(dst.join("b"), b"old").unwrap();
    let ts = plan_transfer(&[src.join("a"), src.join("b")], &dst).unwrap();
    // b is there already and skipped: only a is recorded.
    let (o, _) = run_job(Job::Copy(ts.clone()), Resolution::Skip);
    match o.undo {
        Some(UndoStep::Copy(v)) => assert_eq!(v.iter().map(|c| c.dst.clone()).collect::<Vec<_>>(), [dst.join("a")]),
        other => panic!("{other:?}"),
    }
    // b overwritten: nothing can be undone.
    fs::remove_file(dst.join("a")).unwrap();
    let (o, _) = run_job(Job::Copy(ts.clone()), Resolution::Overwrite);
    assert!(o.errors.is_empty() && o.undo.is_none(), "{:?}", o.undo);
    // Move: a renamed into place is recorded, the skipped b isn't.
    fs::remove_file(dst.join("a")).unwrap();
    fs::write(dst.join("b"), b"old").unwrap();
    let (o, _) = run_job(Job::Move(ts), Resolution::Skip);
    match &o.undo {
        Some(UndoStep::Move(v)) => {
            assert_eq!(v.iter().map(|m| (m.from.clone(), m.to.clone())).collect::<Vec<_>>(), [(src.join("a"), dst.join("a"))])
        }
        other => panic!("{other:?}"),
    }
    assert!(src.join("b").exists());
    // And it undoes.
    o.undo.unwrap().undo_with(&crate::undo::RecycleBin).unwrap();
    assert_eq!(fs::read(src.join("a")).unwrap(), b"a");
    assert!(!dst.join("a").exists());
}

#[test]
fn copy_merged_into_an_existing_folder_is_not_recorded() {
    let tmp = TempDir::new("undo-merge");
    let src = tree(&tmp.0);
    let dst = tmp.0.join("dst");
    fs::create_dir_all(dst.join("src")).unwrap();
    fs::write(dst.join("src").join("mine.txt"), b"mine").unwrap();
    let (o, _) = run_job(Job::Copy(plan_transfer(&[src], &dst).unwrap()), Resolution::Skip);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert!(o.undo.is_none(), "{:?}", o.undo);
}

#[test]
fn records_local_rename_job() {
    let tmp = TempDir::new("undo-rename");
    let (a, b) = (tmp.0.join("a"), tmp.0.join("b"));
    fs::write(&a, b"a").unwrap();
    let (o, _) = run_job(Job::Rename { from: a.clone(), to: b.clone() }, Resolution::Skip);
    assert!(matches!(o.undo, Some(crate::undo::UndoStep::Rename(_))), "{:?}", o.undo);
    // Renamed over an existing file: not undoable.
    fs::write(&a, b"a2").unwrap();
    let (o, _) = run_job(Job::Rename { from: a, to: b }, Resolution::Skip);
    assert!(o.undo.is_none());
}
