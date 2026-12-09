//! Notices when the window can no longer be drawn, and logs the renderer's
//! errors to `errors.log`.
//!
//! When the displays change (a monitor turned off, a TV on, a remote desktop
//! session), the GPU device can be lost. iced 0.14 then fails to present
//! every frame: it logs the error and redraws again, and never makes a new
//! device. The app keeps running and takes input, but the window shows its
//! last frame forever. Nothing but the log tells: this logger counts those
//! errors, and when they go on for a few seconds `stalls()` yields, so the
//! app can offer a restart (a new process makes a new device).

use iced::futures::channel::mpsc;
use iced::futures::{SinkExt, StreamExt};
use iced::Subscription;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Present errors closer together than this belong to one streak.
const GAP: Duration = Duration::from_secs(2);
/// A streak this long means the window isn't drawing any more.
const HOLD: Duration = Duration::from_secs(3);
/// The same message goes to `errors.log` at most this often.
const REPEAT: Duration = Duration::from_secs(60);

static LOGGER: Logger = Logger;
static STATE: Mutex<State> = Mutex::new(State { streak: Streak::new(), logged: None });
static WAKE: Mutex<Option<mpsc::UnboundedSender<()>>> = Mutex::new(None);

/// Installs the logger: errors from any crate, warnings from the renderer's.
pub fn init() {
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Warn);
    }
}

/// Yields once per streak of failed presents (see the module comment).
pub fn stalls() -> Subscription<()> {
    Subscription::run_with("render-stalls", |_| {
        iced::stream::channel(1, move |mut output: mpsc::Sender<()>| async move {
            let (tx, mut rx) = mpsc::unbounded();
            *WAKE.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
            while rx.next().await.is_some() {
                if output.send(()).await.is_err() {
                    break;
                }
            }
        })
    })
}

struct State {
    streak: Streak,
    /// When each message (by `log_key`) last went to `errors.log`.
    logged: Option<HashMap<String, Instant>>,
}

/// Failed presents close together.
struct Streak {
    first: Option<Instant>,
    last: Option<Instant>,
    told: bool,
}

impl Streak {
    const fn new() -> Self {
        Streak { first: None, last: None, told: false }
    }

    /// Counts a failed present at `now`; true once a streak has lasted `HOLD`.
    fn note(&mut self, now: Instant) -> bool {
        if self.last.is_none_or(|last| now.saturating_duration_since(last) > GAP) {
            self.first = Some(now);
            self.told = false;
        }
        self.last = Some(now);
        let long = self.first.is_some_and(|first| now.saturating_duration_since(first) >= HOLD);
        if long && !self.told {
            self.told = true;
            return true;
        }
        false
    }
}

/// The renderer's crates, whose warnings are logged too.
fn is_renderer(target: &str) -> bool {
    ["wgpu", "naga", "iced", "tiny_skia", "softbuffer"].iter().any(|t| target.starts_with(t))
}

/// iced_winit's message for a frame it couldn't show.
fn is_present_error(target: &str, text: &str) -> bool {
    target.starts_with("iced_winit") && text.contains("presenting surface")
}

/// Messages that differ only after this many characters count as the same.
fn log_key(target: &str, text: &str) -> String {
    format!("{target}: {}", text.chars().take(80).collect::<String>())
}

struct Logger;

impl log::Log for Logger {
    fn enabled(&self, meta: &log::Metadata) -> bool {
        meta.level() <= log::Level::Error || (meta.level() <= log::Level::Warn && is_renderer(meta.target()))
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let target = record.target();
        let text = record.args().to_string();
        let now = Instant::now();
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if is_present_error(target, &text) && state.streak.note(now) {
            if let Some(tx) = WAKE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                let _ = tx.unbounded_send(());
            }
        }
        let logged = state.logged.get_or_insert_with(HashMap::new);
        let key = log_key(target, &text);
        if logged.get(&key).is_some_and(|at| now.saturating_duration_since(*at) < REPEAT) {
            return;
        }
        if logged.len() > 200 {
            logged.clear();
        }
        logged.insert(key, now);
        drop(state);
        crate::error_log::record(&format!("{} {target}: {text}", record.level()));
    }

    fn flush(&self) {}
}

/// Debug builds: `RC_FAKE_RENDER_STALL=<seconds>` logs failed presents for
/// a while after that many seconds, to test the restart offer. Read and
/// removed at start, so a restarted app doesn't inherit it.
#[cfg(debug_assertions)]
pub fn fake_stall_from_env() {
    let Some(secs) = std::env::var("RC_FAKE_RENDER_STALL").ok().and_then(|v| v.parse::<u64>().ok()) else { return };
    // `main` calls this before other threads start.
    std::env::remove_var("RC_FAKE_RENDER_STALL");
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(secs));
        let end = Instant::now() + HOLD + Duration::from_secs(1);
        while Instant::now() < end {
            log::error!(target: "iced_winit", "Error Timeout when presenting surface.");
            std::thread::sleep(Duration::from_millis(50));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streak_tells_once_after_hold() {
        let t0 = Instant::now();
        let mut s = Streak::new();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        assert!(!s.note(at(0)));
        assert!(!s.note(at(1500)));
        assert!(!s.note(at(2900)));
        assert!(s.note(at(3000)));
        assert!(!s.note(at(3500)), "only once per streak");
        // A gap starts a new streak, which tells again once it lasts.
        assert!(!s.note(at(6000)));
        assert!(!s.note(at(8000)));
        assert!(s.note(at(9000)));
    }

    #[test]
    fn gaps_keep_a_streak_from_growing() {
        let t0 = Instant::now();
        let mut s = Streak::new();
        // One failure every 2.5 s (a frame now and then that fails) never tells.
        for i in 0..10 {
            assert!(!s.note(t0 + Duration::from_millis(i * 2500)));
        }
    }

    #[test]
    fn recognises_iced_present_error() {
        assert!(is_present_error("iced_winit", "Error Timeout when presenting surface."));
        assert!(!is_present_error("wgpu_core", "Error Timeout when presenting surface."));
        assert!(!is_present_error("iced_winit", "something else"));
        assert!(is_renderer("wgpu_hal::dx12") && is_renderer("iced_wgpu") && !is_renderer("russh"));
    }
}
