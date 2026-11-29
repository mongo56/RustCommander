//! `errors.log` next to `config.toml`: every error the status line shows,
//! with the time and the system's memory and our handle counts, so a
//! failure that a restart cured can still be looked into afterwards.

use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

/// Past this size the log moves to `errors.old.log` (replacing that one).
const MAX_SIZE: u64 = 512 * 1024;

/// Appends one entry on a worker thread (the disk may be slow when the
/// system is busy, which is when errors happen). Failures are ignored.
pub fn record(text: &str) {
    let Some(dir) = crate::config::dir() else { return };
    let line = entry(&chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(), text);
    std::thread::spawn(move || {
        // Entries from threads started close together stay whole lines.
        static WRITING: Mutex<()> = Mutex::new(());
        let _one = WRITING.lock();
        let _ = append(&dir, &line);
    });
}

/// One log line: the time, the message on one line, then the resources.
fn entry(time: &str, text: &str) -> String {
    let text = text.split(['\r', '\n']).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" / ");
    let note = rc_platform::resource_note();
    if note.is_empty() {
        format!("{time}  {text}\n")
    } else {
        format!("{time}  {text}  [{note}]\n")
    }
}

fn append(dir: &Path, line: &str) -> std::io::Result<()> {
    let path = dir.join("errors.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() >= MAX_SIZE) {
        let _ = std::fs::rename(&path, dir.join("errors.old.log"));
    }
    std::fs::create_dir_all(dir)?;
    std::fs::OpenOptions::new().create(true).append(true).open(&path)?.write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_is_one_line() {
        let line = entry("2026-11-29 10:00:00", "Can't open x:\r\nAccess is denied. (os error 5)\n");
        assert!(line.starts_with("2026-11-29 10:00:00  Can't open x: / Access is denied. (os error 5)"), "{line}");
        assert_eq!(line.matches('\n').count(), 1);
        assert!(line.ends_with('\n'));
        #[cfg(windows)]
        assert!(line.contains("[RAM ") && line.contains("GDI "), "{line}");
    }

    #[test]
    fn appends_and_rolls_over() {
        let dir = std::env::temp_dir().join(format!("rc-error-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        append(&dir, "one\n").unwrap();
        append(&dir, "two\n").unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("errors.log")).unwrap(), "one\ntwo\n");
        std::fs::write(dir.join("errors.log"), vec![b'x'; MAX_SIZE as usize]).unwrap();
        append(&dir, "three\n").unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("errors.log")).unwrap(), "three\n");
        assert_eq!(std::fs::metadata(dir.join("errors.old.log")).unwrap().len(), MAX_SIZE);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
