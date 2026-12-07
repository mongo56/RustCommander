//! The administrator helper as a separate process: `rustcommander.exe
//! --elevated-job <pipe>` started as a plain child (no UAC prompt, no extra
//! rights), copying a folder over the pipe.
#![cfg(windows)]

use rc_core::ops::elevated::{spawn_helper, Launch};
use rc_core::ops::{plan_transfer, Job, JobEvent, Resolution};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_rustcommander");

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn helper_process_copies_a_folder() {
    // The helper only checks its server's program when elevated; an
    // elevated test run would refuse the test binary as the server.
    if rc_platform::elevation::is_elevated() {
        eprintln!("skipped: running elevated");
        return;
    }
    let tmp = TempDir(std::env::temp_dir().join(format!("rc-helper-exe-{}", std::process::id())));
    let _ = fs::remove_dir_all(&tmp.0);
    let src = tmp.0.join("src");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("a.txt"), b"aaa").unwrap();
    fs::write(src.join("sub/b.txt"), b"bbb").unwrap();
    let dest = tmp.0.join("dest");
    fs::create_dir_all(dest.join("src")).unwrap();
    fs::write(dest.join("src/a.txt"), b"old").unwrap();

    let job = Job::Copy(plan_transfer(std::slice::from_ref(&src), &dest).unwrap());
    let (tx, rx) = mpsc::channel();
    let handle = spawn_helper(job, false, Launch::Plain(EXE.into()), move |e| tx.send(e).unwrap()).unwrap();
    let mut conflicts = 0;
    let outcome = loop {
        match rx.recv_timeout(Duration::from_secs(30)).expect("helper events") {
            JobEvent::Conflict(c) => {
                assert_eq!(c.dst, dest.join("src").join("a.txt"));
                conflicts += 1;
                handle.answer(Resolution::Overwrite);
            }
            JobEvent::Progress(_) => {}
            JobEvent::Finished(outcome) => break outcome,
        }
    };
    assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
    assert_eq!(conflicts, 1);
    assert_eq!(fs::read(dest.join("src/a.txt")).unwrap(), b"aaa");
    assert_eq!(fs::read(dest.join("src/sub/b.txt")).unwrap(), b"bbb");
}

#[test]
fn helper_with_a_bad_pipe_name_exits_with_an_error() {
    for args in [
        &["--elevated-job", r"\\.\pipe\RustCommander-1-1"][..],
        &["--elevated-job", r"\\host\pipe\RustCommander-1-1"],
        &["--elevated-job", r"C:\Windows\win.ini"],
        &["--elevated-job"],
        &["--elevated-job", r"\\.\pipe\RustCommander-1-1", "extra"],
    ] {
        let start = Instant::now();
        let status = Command::new(EXE).args(args).output().unwrap().status;
        assert!(!status.success(), "{args:?}");
        assert!(start.elapsed() < Duration::from_secs(10), "{args:?}");
    }
}
