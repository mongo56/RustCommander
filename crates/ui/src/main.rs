// Hide the console window in release builds on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod columns;
mod config;
mod editor;
mod error_log;
mod follow;
mod terminal;
mod icon;
mod icon_art;
mod keymap;
mod press_probe;
mod ring;
mod scroll_layer;
mod scrollbar;
mod hotlist;
mod name_part;
mod session;
mod sites;
mod startup;
mod theme;
mod update;
mod watch;

/// "0.1.0" — the version from Cargo.toml.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Prints the version for `--version` / `-V`. The release exe has no console
/// (windows_subsystem), so attach to the parent's and write to CONOUT$.
fn print_version() {
    let line = format!("RustCommander {VERSION}");
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn AttachConsole(process_id: u32) -> i32;
            fn GetStdHandle(which: u32) -> isize;
        }
        use std::io::Write;
        // SAFETY: plain Win32 calls; STD_OUTPUT_HANDLE = -11, ATTACH_PARENT_PROCESS = -1.
        let h = unsafe { GetStdHandle(-11i32 as u32) };
        if h != 0 && h != -1 {
            // Redirected or piped: stdout works as usual.
            println!("{line}");
            return;
        }
        let attached = unsafe { AttachConsole(u32::MAX) } != 0;
        if attached {
            if let Ok(mut con) = std::fs::OpenOptions::new().write(true).open("CONOUT$") {
                let _ = writeln!(con, "{line}");
                return;
            }
        }
    }
    println!("{line}");
}

/// `rustcommander.exe --elevated-job <pipe>`: the administrator helper
/// (`rc_core::ops::elevated`) runs one job for the process that started it
/// and exits, without a window. Exactly these two arguments, else refused.
#[cfg(windows)]
fn run_elevated_job() -> i32 {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let pipe = match args.as_slice() {
        [_, pipe] => pipe.to_str(),
        _ => None,
    };
    let Some(pipe) = pipe else {
        eprintln!("usage: rustcommander {} <pipe name>", rc_core::ops::elevated::HELPER_SWITCH);
        return 2;
    };
    match rc_core::ops::elevated::run_helper(pipe) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("rustcommander: elevated job: {e}");
            1
        }
    }
}

fn main() -> iced::Result {
    #[cfg(windows)]
    if std::env::args_os().nth(1).is_some_and(|a| a == rc_core::ops::elevated::HELPER_SWITCH) {
        std::process::exit(run_elevated_job());
    }
    startup::init();
    if std::env::args().skip(1).any(|a| a == "--version" || a == "-V") {
        print_version();
        return Ok(());
    }
    let mut session = session::load();
    startup::mark("session loaded");
    if let Some(dir) = config::dir() {
        // SFTP host keys are trusted in known_hosts there.
        rc_core::remote::set_settings_dir(dir);
    }
    let old_compare = session.as_ref().and_then(|s| s.compare);
    if let Err(e) = config::create_if_missing(session.as_ref().map_or("", |s| &s.editor), old_compare) {
        eprintln!("could not create config.toml: {e}");
    }
    // Compare options moved from session.toml to config.toml: add them
    // there unless it has a [compare] already; the session then saves
    // without them (kept there if this failed, to try again next start).
    if let (Some(s), Some(compare)) = (&mut session, old_compare) {
        match config::write(&[config::Edit::CompareIfMissing(compare)]) {
            Ok(()) => s.compare = None,
            Err(e) => eprintln!("could not move the compare options to config.toml: {e}"),
        }
    }
    // A network folder that answers slowly can still stall the UI thread:
    // no "(Not Responding)" ghost window, whose title can stick on the taskbar.
    rc_platform::disable_ghosting();
    // The renderer is picked when iced starts: set it before that, and
    // before other threads run. GPU (wgpu) unless config.toml asks for
    // software rendering (a missing or broken file means GPU); a user-set ICED_BACKEND wins.
    let loaded = config::load();
    if std::env::var_os("ICED_BACKEND").is_none() && loaded.as_ref().is_ok_and(|c| c.software_rendering) {
        std::env::set_var("ICED_BACKEND", "tiny-skia");
    }
    // Before iced's threads start (a missing or broken file means on).
    if loaded.as_ref().map_or(true, |c| c.raise_priority) {
        rc_platform::raise_own_priority();
    }
    // iced tries the listed backends in order: the first is the one used.
    let software = std::env::var("ICED_BACKEND").is_ok_and(|v| v.split(',').find(|b| !b.is_empty()) == Some("tiny-skia"));
    theme::set_software(software);
    // Temp copies of files in archives or on servers left by earlier runs.
    std::thread::spawn(|| rc_core::vfs::clean_temp(rc_core::vfs::TEMP_MAX_AGE));
    startup::mark("config ready");
    let size = session.as_ref().map_or(iced::Size::new(1280.0, 800.0), |s| {
        iced::Size::new(s.width.max(400.0), s.height.max(300.0))
    });
    let hidden = app::hidden_until_placed(&session);
    let session = std::cell::Cell::new(session);
    let window = iced::window::Settings {
        size,
        min_size: Some(iced::Size::new(640.0, 400.0)),
        icon: icon::window_icon(),
        visible: !hidden,
        // Windows 11: round the corners explicitly (the system default does for normal windows).
        #[cfg(windows)]
        platform_specific: iced::window::settings::platform::PlatformSpecific {
            corner_preference: iced::window::settings::platform::CornerPreference::Round,
            ..Default::default()
        },
        // Closing goes through the app so it can save the session.
        exit_on_close_request: false,
        ..Default::default()
    };
    let window = std::cell::Cell::new(Some(window));
    // A daemon, so more windows can be opened (it opens none itself: `App::new`
    // opens the main one, and quitting ends with `iced::exit`).
    iced::daemon(
        move || {
            startup::mark("iced started");
            app::load_fonts();
            app::App::new(session.take(), window.take().unwrap_or_default())
        },
        app::App::update,
        app::App::window_view,
    )
        .title(app::App::window_title)
        .theme(app::App::theme)
        .subscription(app::App::subscription)
        .antialiasing(true)
        // iced's default sans-serif is Fira Sans, which Windows lacks; cosmic-text
        // then fell back to Segoe UI word by word. Name it directly.
        .default_font(iced::Font::with_name("Segoe UI"))
        .run()
}
