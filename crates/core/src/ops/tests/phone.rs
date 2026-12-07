//! Copying onto, off and on phones, against `rc_platform::mtp::FakeDevice`.

use super::*;
use crate::mtp;
use rc_platform::mtp::{FakeDevice, MtpDevice};

/// A fake phone registered under a name of its own (unregistered when
/// dropped), with the storage `Internal` holding `DCIM/a.jpg` and
/// `DCIM/Sub/b.txt`.
struct Phone {
    dev: Arc<FakeDevice>,
    name: String,
}

impl Phone {
    fn new(name: &str, dev: FakeDevice) -> Self {
        let dev = Arc::new(dev);
        let storage = dev.add_storage("Internal");
        let dcim = dev.add_dir(&storage, "DCIM");
        dev.add_file(&dcim, "a.jpg", b"picture");
        let sub = dev.add_dir(&dcim, "Sub");
        dev.add_file(&sub, "b.txt", b"bee");
        let name = mtp::register(name, dev.clone());
        Phone { dev, name }
    }

    /// `inner` (`/`-separated, below the device) as an `mtp:` path.
    fn path(&self, inner: &str) -> PathBuf {
        mtp::path_of(&self.name, inner)
    }

    /// The names in the folder `inner`, in device order.
    fn names(&self, inner: &str) -> Vec<String> {
        let dir = self.path(inner);
        mtp::forget(&dir);
        crate::vfs::list(&dir, true).unwrap().into_iter().filter(|e| !e.is_parent()).map(|e| e.name).collect()
    }

    fn read(&self, inner: &str) -> Vec<u8> {
        let path = self.path(inner);
        let mut out = Vec::new();
        crate::vfs::open(&path).unwrap().read_files(&[path], &mut |_, r| r.read_to_end(&mut out).map(|_| true)).unwrap();
        out
    }

    fn exists(&self, inner: &str) -> bool {
        let path = self.path(inner);
        mtp::forget(&path);
        crate::vfs::open(&path).unwrap().stat(&path).unwrap().is_some()
    }
}

impl Drop for Phone {
    fn drop(&mut self) {
        mtp::unregister(&self.name);
    }
}

fn ok(job: Job) -> Outcome {
    let (o, _) = run_job(job, Resolution::Cancel);
    assert!(o.errors.is_empty() && !o.cancelled, "{:?}", o.errors);
    o
}

#[test]
fn copies_onto_and_off_a_phone_with_conflicts() {
    let phone = Phone::new("Ops Phone copy", FakeDevice::new());
    let tmp = TempDir::new("phone-copy");
    let src = tree(&tmp.0);
    let dcim = phone.path("Internal/DCIM");

    // Disk → phone: the folder with what's in it, progress counted once.
    let ts = plan_transfer(std::slice::from_ref(&src), &dcim).unwrap();
    assert_eq!(ts[0].dst, dcim.join("src"));
    let o = ok(Job::Copy(ts.clone()));
    assert_eq!((o.done_items, o.done_bytes), (6, 3 + BUFFER_SIZE as u64 * 2 + 5 + 1));
    assert_eq!(phone.names("Internal/DCIM/src"), ["a.txt", "sub"]);
    assert_eq!(phone.read("Internal/DCIM/src/a.txt"), b"aaa");
    assert_eq!(phone.read("Internal/DCIM/src/sub/b.bin").len(), BUFFER_SIZE * 2 + 5);
    assert_eq!(phone.read("Internal/DCIM/src/sub/deep/c.txt"), b"c");
    assert!(src.join("a.txt").exists());

    // Again: every file is a conflict. Skip leaves the phone as it was.
    fs::write(src.join("a.txt"), b"changed").unwrap();
    let objects = phone.dev.len();
    let (o, asked) = run_job(Job::Copy(ts.clone()), Resolution::Skip);
    assert_eq!((asked, o.skipped, o.errors.len()), (3, 3, 0));
    assert_eq!(phone.read("Internal/DCIM/src/a.txt"), b"aaa");
    // Overwrite replaces the files (no second file of the same name).
    let (o, asked) = run_job(Job::Copy(ts.clone()), Resolution::Overwrite);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert_eq!(asked, 3);
    assert_eq!(phone.read("Internal/DCIM/src/a.txt"), b"changed");
    assert_eq!(phone.names("Internal/DCIM/src"), ["sub", "a.txt"]);
    assert_eq!(phone.dev.len(), objects);
    // Cancel at the question: nothing more happens.
    let (o, asked) = run_job(Job::Copy(ts), Resolution::Cancel);
    assert!(o.cancelled && asked == 1);
    assert_eq!(phone.dev.len(), objects);

    // A file onto a folder (and the reverse) is an error, not a merge.
    fs::create_dir(tmp.0.join("Sub")).unwrap();
    let (o, _) = run_job(Job::Copy(vec![Transfer { src: tmp.0.join("Sub"), dst: dcim.join("a.jpg") }]), Resolution::Overwrite);
    assert_eq!(o.errors.len(), 1);
    let file = tmp.0.join("file");
    fs::write(&file, b"f").unwrap();
    let (o, _) = run_job(Job::Copy(vec![Transfer { src: file.clone(), dst: dcim.join("Sub") }]), Resolution::Overwrite);
    assert_eq!(o.errors.len(), 1);
    assert_eq!(phone.read("Internal/DCIM/a.jpg"), b"picture");
    assert_eq!(phone.names("Internal/DCIM/Sub"), ["b.txt"]);

    // Into folders that don't exist yet (typed with a trailing separator).
    let mut typed = phone.path("Internal/New/Deeper").into_os_string();
    typed.push("\\");
    let ts = plan_transfer(std::slice::from_ref(&file), Path::new(&typed)).unwrap();
    ok(Job::Copy(ts));
    assert_eq!(phone.read("Internal/New/Deeper/file"), b"f");

    // Phone → disk, with a conflict there.
    let out = tmp.0.join("out");
    fs::create_dir(&out).unwrap();
    let ts = plan_transfer(std::slice::from_ref(&dcim), &out).unwrap();
    ok(Job::Copy(ts.clone()));
    assert_eq!(fs::read(out.join("DCIM/a.jpg")).unwrap(), b"picture");
    assert_eq!(fs::read(out.join("DCIM/src/sub/deep/c.txt")).unwrap(), b"c");
    fs::write(out.join("DCIM/a.jpg"), b"local").unwrap();
    let (_, asked) = run_job(Job::Copy(ts), Resolution::SkipAll);
    assert_eq!(asked, 1);
    assert_eq!(fs::read(out.join("DCIM/a.jpg")).unwrap(), b"local");
}

#[test]
fn moves_onto_and_off_a_phone() {
    let phone = Phone::new("Ops Phone move", FakeDevice::new());
    let tmp = TempDir::new("phone-move");
    let src = tree(&tmp.0);
    let dcim = phone.path("Internal/DCIM");

    // Disk → phone: the source goes once all of it arrived.
    let o = ok(Job::Move(plan_transfer(std::slice::from_ref(&src), &dcim).unwrap()));
    assert_eq!(o.done_items, 6);
    assert!(!src.exists());
    assert_eq!(phone.read("Internal/DCIM/src/sub/deep/c.txt"), b"c");

    // Phone → disk: deleted on the phone once copied.
    let o = ok(Job::Move(plan_transfer(&[dcim.join("src")], &tmp.0).unwrap()));
    assert_eq!(o.done_items, 6);
    assert!(!phone.exists("Internal/DCIM/src"));
    assert_eq!(fs::read(tmp.0.join("src/sub/deep/c.txt")).unwrap(), b"c");
    assert_eq!(phone.names("Internal/DCIM"), ["a.jpg", "Sub"]);

    // A skipped file keeps the source (both ways).
    fs::write(tmp.0.join("a.jpg"), b"local").unwrap();
    let (o, _) = run_job(Job::Move(plan_transfer(&[dcim.join("a.jpg")], &tmp.0).unwrap()), Resolution::Skip);
    assert_eq!(o.skipped, 1);
    assert!(phone.exists("Internal/DCIM/a.jpg"));
    let (o, _) = run_job(Job::Move(plan_transfer(&[tmp.0.join("a.jpg")], &dcim).unwrap()), Resolution::Skip);
    assert_eq!(o.skipped, 1);
    assert!(tmp.0.join("a.jpg").exists());
    assert_eq!(phone.read("Internal/DCIM/a.jpg"), b"picture");
    // Overwritten: replaced on the phone, gone here.
    let (o, _) = run_job(Job::Move(plan_transfer(&[tmp.0.join("a.jpg")], &dcim).unwrap()), Resolution::Overwrite);
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    assert!(!tmp.0.join("a.jpg").exists());
    assert_eq!(phone.read("Internal/DCIM/a.jpg"), b"local");
}

#[test]
fn moves_and_copies_on_phones() {
    let phone = Phone::new("Ops Phone on", FakeDevice::new());
    let other = Phone::new("Ops Phone other", FakeDevice::new());
    let dcim = phone.path("Internal/DCIM");

    // Within a folder a move is a rename (the object stays).
    let id = phone.dev.list(&phone.dev.list(&phone.dev.list(rc_platform::mtp::ROOT).unwrap()[0].object_id).unwrap()[0].object_id)
        .unwrap()[0]
        .object_id
        .clone();
    let o = ok(Job::Move(plan_transfer(&[dcim.join("a.jpg")], &dcim.join("c.jpg")).unwrap()));
    assert_eq!(o.done_items, 1);
    assert_eq!(phone.names("Internal/DCIM"), ["c.jpg", "Sub"]);
    assert_eq!(phone.dev.data(&id).unwrap(), b"picture");

    // To another folder: copied (through a temp file), then deleted.
    let o = ok(Job::Move(plan_transfer(&[dcim.join("c.jpg")], &dcim.join("Sub")).unwrap()));
    assert_eq!((o.done_items, o.done_bytes), (1, 7));
    assert_eq!(phone.names("Internal/DCIM"), ["Sub"]);
    assert_eq!(phone.read("Internal/DCIM/Sub/c.jpg"), b"picture");

    // A folder copied within the phone, and onto another phone.
    ok(Job::Copy(plan_transfer(&[dcim.join("Sub")], &phone.path("Internal")).unwrap()));
    assert_eq!(phone.names("Internal/Sub"), ["b.txt", "c.jpg"]);
    ok(Job::Move(plan_transfer(&[phone.path("Internal/Sub")], &other.path("Internal")).unwrap()));
    assert!(!phone.exists("Internal/Sub"));
    assert_eq!(other.read("Internal/Sub/c.jpg"), b"picture");
    assert_eq!(other.names("Internal"), ["DCIM", "Sub"]);

    // Not onto or into itself (names on a phone match in any case).
    assert!(plan_transfer(std::slice::from_ref(&dcim), &phone.path("internal/dcim/sub")).is_err());
    assert!(plan_transfer(&[dcim.join("Sub")], &phone.path("Internal/DCIM/SUB")).is_err());
    assert!(plan_transfer(&[dcim.join("Sub")], &phone.path("Internal")).is_ok());

    // From a zip onto the phone.
    let tmp = TempDir::new("phone-zip");
    let zip = tmp.0.join("a.zip");
    ok(Job::Pack { sources: vec![tree(&tmp.0)], archive: zip.clone(), password: None });
    ok(Job::Copy(plan_transfer(&[zip.join("src")], &dcim).unwrap()));
    assert_eq!(phone.read("Internal/DCIM/src/sub/deep/c.txt"), b"c");
    assert_eq!(phone.read("Internal/DCIM/src/sub/b.bin").len(), BUFFER_SIZE * 2 + 5);
}

#[test]
fn deletes_makes_folders_and_renames_on_a_phone() {
    let phone = Phone::new("Ops Phone delete", FakeDevice::new());
    let dcim = phone.path("Internal/DCIM");

    // New folders, with missing parents; an existing name is an error.
    ok(Job::MakeDir(dcim.join(r"New\Deeper")));
    assert_eq!(phone.names("Internal/DCIM/New"), ["Deeper"]);
    let (o, _) = run_job(Job::MakeDir(dcim.join("a.jpg")), Resolution::Cancel);
    assert_eq!(o.errors.len(), 1);

    // Rename; onto an existing name it fails.
    ok(Job::Rename { from: dcim.join("a.jpg"), to: dcim.join("b.jpg") });
    assert_eq!(phone.read("Internal/DCIM/b.jpg"), b"picture");
    let (o, _) = run_job(Job::Rename { from: dcim.join("b.jpg"), to: dcim.join("Sub") }, Resolution::Cancel);
    assert_eq!(o.errors.len(), 1);
    assert!(phone.exists("Internal/DCIM/b.jpg"));

    // Delete: folders with everything in them, permanently.
    let o = ok(Job::Delete { paths: vec![dcim.join("Sub"), dcim.join("New"), dcim.join("b.jpg")], to_trash: true });
    assert_eq!(o.done_items, 5);
    assert!(phone.names("Internal/DCIM").is_empty());
    assert_eq!(phone.dev.len(), 2);

    // A device that can't rename says so.
    let fixed = Phone::new("Ops Phone fixed", FakeDevice::new().without_rename());
    let d = fixed.path("Internal/DCIM");
    let (o, _) = run_job(Job::Rename { from: d.join("a.jpg"), to: d.join("x.jpg") }, Resolution::Cancel);
    assert_eq!(o.errors.len(), 1);
    assert!(fixed.exists("Internal/DCIM/a.jpg"));
}

#[test]
fn a_cancelled_or_failed_upload_leaves_nothing() {
    let control = Arc::new(Control::default());
    let c = control.clone();
    // Cancelled after the first chunk of the big file; `unplug` fails one.
    let dev = FakeDevice::new().on_write(move |name, n| match name {
        "b.bin" if n > 0 => {
            c.cancel();
            Ok(())
        }
        "unplug.bin" if n > 0 => Err(io::Error::other("The device was unplugged")),
        _ => Ok(()),
    });
    let phone = Phone::new("Ops Phone cancel", dev);
    let tmp = TempDir::new("phone-cancel");
    let src = tree(&tmp.0);
    let dcim = phone.path("Internal/DCIM");

    let mut r = Auto { answer: Resolution::Cancel, asked: 0 };
    let o = run(&Job::Move(plan_transfer(std::slice::from_ref(&src), &dcim).unwrap()), &control, &mut r);
    assert!(o.cancelled && o.errors.is_empty(), "{:?}", o.errors);
    // What was done stays, the cut-off file isn't there, the source is all there.
    assert_eq!(phone.read("Internal/DCIM/src/a.txt"), b"aaa");
    assert!(!phone.exists("Internal/DCIM/src/sub/b.bin") && !phone.exists("Internal/DCIM/src/sub/deep/c.txt"));
    assert_eq!(fs::read(src.join("sub/b.bin")).unwrap().len(), BUFFER_SIZE * 2 + 5);
    assert!(src.join("a.txt").exists());

    // A device error midway: an error, no file, the moved source stays.
    let big = tmp.0.join("unplug.bin");
    fs::write(&big, vec![1u8; 200_000]).unwrap();
    let (o, _) = run_job(Job::Move(plan_transfer(std::slice::from_ref(&big), &dcim).unwrap()), Resolution::Cancel);
    assert_eq!(o.errors.len(), 1);
    assert!(o.errors[0].1.contains("unplugged"), "{:?}", o.errors);
    assert!(!phone.exists("Internal/DCIM/unplug.bin"));
    assert!(big.exists());
}

#[test]
fn read_only_phones_and_refusals() {
    let phone = Phone::new("Ops Phone ro", FakeDevice::new().read_only());
    let tmp = TempDir::new("phone-ro");
    let file = tmp.0.join("f.txt");
    fs::write(&file, b"f").unwrap();
    let dcim = phone.path("Internal/DCIM");
    let objects = phone.dev.len();
    let jobs = [
        Job::Copy(vec![Transfer { src: file.clone(), dst: dcim.join("f.txt") }]),
        Job::Move(vec![Transfer { src: file.clone(), dst: dcim.join("f.txt") }]),
        Job::Delete { paths: vec![dcim.join("a.jpg")], to_trash: false },
        Job::MakeDir(dcim.join("New")),
        Job::Rename { from: dcim.join("a.jpg"), to: dcim.join("b.jpg") },
    ];
    for job in jobs {
        let (o, _) = run_job(job, Resolution::Overwrite);
        assert_eq!(o.errors.len(), 1, "{:?}", o.errors);
    }
    assert_eq!(phone.dev.len(), objects);
    assert!(file.exists());
    // Moved off a read-only phone: copied, but it stays there (an error).
    let (o, _) = run_job(Job::Move(plan_transfer(&[dcim.join("a.jpg")], &tmp.0).unwrap()), Resolution::Overwrite);
    assert_eq!(o.errors.len(), 1);
    assert!(phone.exists("Internal/DCIM/a.jpg") && tmp.0.join("a.jpg").exists());

    // Refused on any phone: the device list, a device and its storages
    // stay; nothing goes from a phone into an archive; no other jobs.
    let rw = Phone::new("Ops Phone refusals", FakeDevice::new());
    let objects = rw.dev.len();
    let zip = tmp.0.join("z.zip");
    ok(Job::Pack { sources: vec![file.clone()], archive: zip.clone(), password: None });
    let refused = [
        (Job::Delete { paths: vec![rw.path("Internal")], to_trash: false }, mtp::STORAGE_FIXED),
        (Job::Delete { paths: vec![rw.path("")], to_trash: false }, mtp::STORAGE_FIXED),
        (Job::MakeDir(rw.path("New")), mtp::INTO_STORAGE),
        (Job::Rename { from: rw.path("Internal"), to: rw.path("Other") }, mtp::STORAGE_FIXED),
        (Job::Copy(vec![Transfer { src: file.clone(), dst: rw.path("f.txt") }]), mtp::INTO_STORAGE),
        (Job::Copy(vec![Transfer { src: file.clone(), dst: mtp::list_path().join("f.txt") }]), mtp::INTO_STORAGE),
        (Job::Move(vec![Transfer { src: rw.path("Internal"), dst: tmp.0.join("Internal") }]), mtp::STORAGE_FIXED),
        (Job::SetAttrib { paths: vec![rw.path("Internal/DCIM")], change: Default::default(), recursive: false }, mtp::NO_WRITES),
        (Job::Pack { sources: vec![rw.path("Internal/DCIM")], archive: tmp.0.join("p.zip"), password: None }, mtp::NO_WRITES),
        (Job::Split { src: rw.path("Internal/DCIM/a.jpg"), target: tmp.0.clone(), part_size: 2 }, mtp::NO_WRITES),
    ];
    for (job, why) in refused {
        let (o, _) = run_job(job, Resolution::Overwrite);
        assert_eq!(o.errors.len(), 1);
        assert_eq!(o.errors[0].1, why);
    }
    let (o, _) = run_job(Job::Copy(vec![Transfer { src: rw.path("Internal/DCIM/a.jpg"), dst: zip.join("a.jpg") }]), Resolution::Overwrite);
    assert!(o.errors.len() == 1 && o.errors[0].1.contains("into an archive"), "{:?}", o.errors);
    assert_eq!(zip_names(&zip), ["f.txt"]);
    assert_eq!(rw.dev.len(), objects);
    assert!(!tmp.0.join("Internal").exists());
    // A whole storage can be copied off.
    ok(Job::Copy(vec![Transfer { src: rw.path("Internal"), dst: tmp.0.join("Internal") }]));
    assert_eq!(fs::read(tmp.0.join("Internal/DCIM/Sub/b.txt")).unwrap(), b"bee");
}
