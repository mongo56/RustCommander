//! OS integration: drives, file icons, the shell context menu, disk space
//! and launching files. Windows gets the real thing via `windows-rs`; other
//! platforms get simple fallbacks for now.

use std::io;
use std::path::{Path, PathBuf};

mod attrib;
pub mod credentials;
mod editors;
mod file_dialog;
mod fileid;
mod dead_key;
mod flash;
mod message_box;
pub mod mtp;
pub mod net_discover;
mod netuse;
mod process_info;
mod rename;
mod shares;
mod taskbar;
mod terminals;
pub use attrib::set_file_attributes;
pub use editors::{detect_editors, pick_program, FoundEditor};
pub use file_dialog::save_file_dialog;
pub use fileid::{file_id, read_dir_ids, DirItem, DirRead};
pub use dead_key::{clear_dead_key, key_left_of_1};
pub use flash::flash_taskbar;
pub use message_box::ask_yes_no;
pub use netuse::{connect_share, is_logon_code, share_error, share_root, ShareError};
pub use process_info::{foreground_child, process_cwd, raise_console_hosts, raise_own_priority, resource_note};
pub use rename::rename_no_replace;
pub use shares::{shares, Share};
pub use taskbar::set_window_app_id;
pub use terminals::{detect_terminals, find_pwsh, FoundTerminal};
#[cfg(windows)]
mod clipboard_win;
#[cfg(windows)]
mod drive_win;
#[cfg(windows)]
pub mod elevation;
#[cfg(windows)]
mod thumb_win;
#[cfg(windows)]
mod virtual_clip;
#[cfg(windows)]
pub use virtual_clip::{VirtualFiles, VirtualItem};
#[cfg(windows)]
mod virtual_drop;
#[cfg(windows)]
mod win;
#[cfg(windows)]
mod wpd;

/// An RGBA icon bitmap (straight alpha).
#[derive(Debug, Clone)]
pub struct Icon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// What the user picked in the shell context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAction {
    /// Menu dismissed.
    Nothing,
    /// A shell command ran (verb, possibly empty). Folders may have changed.
    Invoked(String),
    /// "Rename" — handled by the app, since there's no Explorer view to do it.
    Rename,
    /// "Delete" — handled by the app so it goes through the job queue.
    Delete,
    /// Our own "Run in terminal" on a script (or its "Run with PowerShell"
    /// when [`ScriptMenu::take_run_with_powershell`]): the app runs it in
    /// the built-in terminal.
    RunInTerminal,
    /// Our own "Run in external terminal" on a script.
    RunExternal,
}

/// The context menu is for one script file (.ps1, .cmd, .bat): our own
/// "Run in terminal" and "Run in external terminal" go at the top.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptMenu {
    /// The shell's "Run with PowerShell" gives [`MenuAction::RunInTerminal`]
    /// instead of starting a PowerShell window.
    pub take_run_with_powershell: bool,
}

/// Whether a picked context-menu command is "Run with PowerShell": the
/// `.ps1` verb `0` (what Windows registers it as), or, for a handler that
/// names it differently, its English text (`&` mnemonics ignored).
pub fn is_run_with_powershell(verb: &str, text: &str) -> bool {
    let text = text.replace('&', "").trim().to_ascii_lowercase();
    verb == "0" || text.starts_with("run with powershell")
}

/// How a drag to another application ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragOutcome {
    Cancelled,
    Copied,
    Moved,
    Linked,
}

/// Mounted roots: drive letters on Windows, `/` elsewhere.
pub fn roots() -> Vec<String> {
    #[cfg(windows)]
    {
        win::drives()
    }
    #[cfg(not(windows))]
    {
        vec!["/".to_string()]
    }
}

/// The name the OS shows for a root from `roots` ("Local Disk (C:)"), if
/// any. May block on network or optical drives: call it off the UI thread.
pub fn drive_label(root: &str) -> Option<String> {
    #[cfg(windows)]
    {
        drive_win::drive_label(root)
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        None
    }
}

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// Opens a file with its default application (or runs it), without blocking.
pub fn open_default(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    win::allow_foreground();
    open::that_detached(path)
}

/// Mounts a disk image (iso, vhd, ...) the way Windows does when you
/// double-click it. Must run on the UI thread (COM menu).
pub fn mount_disk_image(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        win::mount_iso(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("not supported on this platform".to_string())
    }
}

/// Starts `program` with `args` in `dir` without waiting for it, letting
/// it take the foreground. The child can be polled to see when it exits
/// (dropping it doesn't stop the program).
pub fn spawn_detached(program: &str, args: &[std::ffi::OsString], dir: &Path) -> io::Result<std::process::Child> {
    #[cfg(windows)]
    win::allow_foreground();
    std::process::Command::new(program).args(args).current_dir(dir).spawn()
}

/// Starts `program` in a new console window (Windows: CREATE_NEW_CONSOLE,
/// also when we have a console ourselves) in `dir`, with `raw_args` put on
/// its command line as they are (cmd.exe's quoting isn't the usual one).
/// Doesn't wait for it.
pub fn spawn_console(program: &str, raw_args: &str, dir: &Path) -> io::Result<()> {
    let mut command = std::process::Command::new(program);
    command.current_dir(dir);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        win::allow_foreground();
        command.raw_arg(raw_args).creation_flags(CREATE_NEW_CONSOLE);
    }
    #[cfg(not(windows))]
    command.args(raw_args.split_whitespace());
    command.spawn().map(|_| ())
}

/// Starts the program `path` with the command line `args` through the
/// shell, so a program that needs administrator rights gets the UAC prompt
/// (a plain `CreateProcess` fails for those). Doesn't wait for it.
pub fn run_program(path: &Path, args: &str) -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows::core::{HSTRING, PCWSTR};
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        win::allow_foreground();
        let (file, params) = (HSTRING::from(path.as_os_str()), HSTRING::from(args));
        let dir = path.parent().map(|d| HSTRING::from(d.as_os_str()));
        // SAFETY: all strings live until the call returns.
        let result = unsafe {
            ShellExecuteW(
                None,
                &HSTRING::from("open"),
                &file,
                &params,
                dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
                SW_SHOWNORMAL,
            )
        };
        // Values above 32 mean success; below are old-style error codes.
        match result.0 as isize {
            n if n > 32 => Ok(()),
            5 => Err(io::Error::new(io::ErrorKind::PermissionDenied, "access denied or cancelled")),
            2 | 3 => Err(io::Error::new(io::ErrorKind::NotFound, "program not found")),
            n => Err(io::Error::other(format!("ShellExecute failed ({n})"))),
        }
    }
    #[cfg(not(windows))]
    {
        let dir = path.parent().unwrap_or(Path::new("."));
        let args: Vec<std::ffi::OsString> = args.split_whitespace().map(Into::into).collect();
        std::process::Command::new(path).args(args).current_dir(dir).spawn().map(drop)
    }
}

/// Opens a web address (http or https only) in the default browser, without
/// blocking. Anything else is refused, so text from a terminal can't make
/// the shell run a program or open another URL scheme.
pub fn open_url(url: &str) -> io::Result<()> {
    if !is_web_url(url) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "only http and https addresses are opened"));
    }
    #[cfg(windows)]
    {
        use windows::core::{HSTRING, PCWSTR};
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        win::allow_foreground();
        // SAFETY: the strings live until the call returns.
        let result = unsafe {
            ShellExecuteW(None, &HSTRING::from("open"), &HSTRING::from(url), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL)
        };
        match result.0 as isize {
            n if n > 32 => Ok(()),
            n => Err(io::Error::other(format!("ShellExecute failed ({n})"))),
        }
    }
    #[cfg(not(windows))]
    {
        open::that_detached(url)
    }
}

/// `url` is an http(s) address with a host and no spaces or control characters.
pub fn is_web_url(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &url[8..]
    } else if lower.starts_with("http://") {
        &url[7..]
    } else {
        return false;
    };
    !rest.is_empty() && !rest.starts_with('/') && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// True for files that start a program rather than open a document.
pub fn is_executable(path: &Path) -> bool {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if cfg!(windows) {
        matches!(ext.as_str(), "exe" | "com" | "bat" | "cmd" | "msi" | "lnk" | "ps1" | "appref-ms")
    } else {
        ext.is_empty() || ext == "sh" || ext == "appimage"
    }
}

/// Stops Windows from replacing the window with a "(Not Responding)" ghost
/// when the UI thread is busy for a few seconds. The ghost's title can stay
/// on the taskbar button after the program has recovered.
pub fn disable_ghosting() {
    #[cfg(windows)]
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::DisableProcessWindowsGhosting();
    }
}

/// True for a path on another computer: a UNC path (`\\server\share\..`) or
/// one on a mapped network drive. Doesn't contact the server, so the UI
/// thread may ask; anything that touches such a path may block for long.
pub fn is_network_path(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(prefix)) = path.components().next() else { return false };
    match prefix.kind() {
        Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => is_remote_drive(letter),
        _ => false,
    }
}

#[cfg(windows)]
fn is_remote_drive(letter: u8) -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    const DRIVE_REMOTE: u32 = 4;
    let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
    unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_REMOTE }
}

#[cfg(not(windows))]
fn is_remote_drive(_letter: u8) -> bool {
    false
}

/// (free, total) bytes on the volume containing `path`.
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    #[cfg(windows)]
    {
        win::disk_space(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

/// Bytes per cluster of the volume holding `path` (1 where unknown).
pub fn cluster_size(path: &Path) -> u64 {
    #[cfg(windows)]
    {
        win::cluster_size(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        1
    }
}

/// Bytes a compressed, sparse or cloud-placeholder file takes on disk
/// (`None` where unknown or on error).
pub fn allocated_size(path: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        win::allocated_size(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

/// Cache key for [`file_icon`]: icons that differ per file (programs,
/// shortcuts, drives) get a per-path key, everything else shares one per
/// extension.
pub fn icon_key(path: &Path, is_dir: bool) -> String {
    if is_dir {
        return if path.parent().is_none() {
            format!("drive:{}", path.display())
        } else {
            "dir".into()
        };
    }
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if has_own_icon(&ext) {
        format!("file:{}", path.display())
    } else {
        format!("ext:{ext}")
    }
}

fn has_own_icon(ext: &str) -> bool {
    matches!(ext, "exe" | "ico" | "lnk" | "url" | "cur" | "ani" | "msc" | "appref-ms" | "scr")
}

/// The path to ask the shell about for an icon cached under [`icon_key`]. All
/// folders share one key, so the answer must not depend on which one is asked
/// first: the shell gives a server or a share (the `..` of a share's root)
/// another icon than a folder, which would then show on every folder.
#[cfg(windows)]
fn icon_path(path: &Path, is_dir: bool) -> &Path {
    if is_dir && path.parent().is_some() { Path::new("folder") } else { path }
}

/// The system's small icon for a file or folder.
pub fn file_icon(path: &Path, is_dir: bool) -> Option<Icon> {
    #[cfg(windows)]
    {
        let per_file = if is_dir {
            path.parent().is_none()
        } else {
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            // Reading a program's own icon opens the file: over the network
            // that can take seconds, and icons are read while drawing.
            has_own_icon(&ext) && !is_network_path(path)
        };
        win::file_icon(icon_path(path, is_dir), is_dir, !per_file)
    }
    #[cfg(not(windows))]
    {
        let _ = (path, is_dir);
        None
    }
}

/// The icons of drive roots (`C:\`), for a worker thread: sets up COM
/// there first, as the shell asks. A network drive's icon shows whether it
/// is connected.
pub fn drive_icons(drives: &[String]) -> Vec<Option<Icon>> {
    // COM stays set up until the thread ends.
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    drives.iter().map(|d| file_icon(Path::new(d), true)).collect()
}

/// Shell icons for network things that are no files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StockIcon {
    /// A computer (`\\server`).
    Server,
    /// A share (`\\server\share`).
    Share,
}

/// The system's small stock icon `kind`. Never touches the disk or the
/// network, so it is safe on the UI thread for servers and shares.
pub fn stock_icon(kind: StockIcon) -> Option<Icon> {
    #[cfg(windows)]
    {
        win::stock_icon(kind)
    }
    #[cfg(not(windows))]
    {
        let _ = kind;
        None
    }
}

/// The shell's thumbnail of a file (pictures, videos, PDFs, ... whatever
/// Explorer previews), fitting `size`×`size`. `None` when there is none:
/// it never falls back to an icon. Slow (decodes the file unless the
/// system's thumbnail cache has it): call it off the UI thread.
pub fn thumbnail(path: &Path, size: u32) -> Option<Icon> {
    #[cfg(windows)]
    {
        thumb_win::thumbnail(path, size)
    }
    #[cfg(not(windows))]
    {
        let _ = (path, size);
        None
    }
}

/// The system's large (48 px) icon for a file or folder; cache it by
/// [`icon_key`] like [`file_icon`]. Works for paths that don't exist
/// (inside archives) unless their icon is per file.
pub fn large_icon(path: &Path, is_dir: bool) -> Option<Icon> {
    #[cfg(windows)]
    {
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let per_file = if is_dir { path.parent().is_none() } else { has_own_icon(&ext) };
        thumb_win::large_icon(icon_path(path, is_dir), is_dir, !per_file || !path.exists())
    }
    #[cfg(not(windows))]
    {
        let _ = (path, is_dir);
        None
    }
}

/// Shows the native context menu at the mouse position for `items` (all
/// inside `folder`), or the folder's background menu when `items` is empty.
/// Must run on the UI thread; `window` is the native window handle.
/// `script`: the one item is a script (own items at the top, see [`ScriptMenu`]).
pub fn show_context_menu(
    window: isize,
    folder: &Path,
    items: &[PathBuf],
    extended: bool,
    script: Option<ScriptMenu>,
) -> Result<MenuAction, String> {
    #[cfg(windows)]
    {
        win::show_context_menu(window, folder, items, extended, script)
    }
    #[cfg(not(windows))]
    {
        let _ = (window, folder, items, extended, script);
        Err("Context menu is not available on this platform yet".into())
    }
}

/// Starts a native drag of `items` (all inside `folder`) so they can be
/// dropped on Explorer, the desktop or any other app. Blocks until the
/// drop; must run on the UI thread while the mouse button is held.
pub fn drag_out(window: isize, folder: &Path, items: &[PathBuf]) -> Result<DragOutcome, String> {
    #[cfg(windows)]
    {
        win::drag_out(window, folder, items)
    }
    #[cfg(not(windows))]
    {
        let _ = (window, folder, items);
        Err("Dragging to other apps is not available on this platform yet".into())
    }
}

/// Puts files on the system clipboard (Explorer's format) for pasting in
/// other apps; `cut` marks them to be moved.
pub fn set_clipboard_files(window: isize, paths: &[PathBuf], cut: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        clipboard_win::set_files(window, paths, cut)
    }
    #[cfg(not(windows))]
    {
        let _ = (window, paths, cut);
        Err("Copying files to the clipboard is not available on this platform yet".into())
    }
}

/// Files on the system clipboard and whether they were cut, or `None`.
pub fn clipboard_files() -> Option<(Vec<PathBuf>, bool)> {
    #[cfg(windows)]
    {
        clipboard_win::get_files()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Whether the system clipboard holds virtual files (see [`VirtualFiles`]):
/// files without a path here, e.g. copied in a remote desktop session.
pub fn clipboard_has_virtual_files() -> bool {
    #[cfg(windows)]
    {
        virtual_clip::available()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Virtual files (see [`VirtualFiles`]) dropped onto the main window from
/// another app. Read them with `VirtualFiles::from_drop(id)` on a worker
/// thread, or give them up with [`discard_virtual_drop`].
#[derive(Debug, Clone, PartialEq)]
pub struct VirtualDrop {
    pub id: u64,
    /// How many items (files and folders).
    pub count: usize,
    /// Where it was dropped, in logical pixels of the window's client area.
    pub position: Option<(f32, f32)>,
    /// The window it was dropped on (its handle, as given to
    /// [`accept_virtual_drops`]).
    pub window: isize,
}

/// Lets `window` (the main window, on its thread) take drops of virtual
/// files; drops of paths still arrive as the window's file drop events.
pub fn accept_virtual_drops(window: isize) -> Result<(), String> {
    #[cfg(windows)]
    {
        virtual_drop::install(window)
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        Ok(())
    }
}

/// Where [`VirtualDrop`]s go (called on the window's thread during the drop).
pub fn on_virtual_drop(sink: Box<dyn Fn(VirtualDrop) + Send>) {
    #[cfg(windows)]
    virtual_drop::set_sink(sink);
    #[cfg(not(windows))]
    let _ = sink;
}

/// Gives up a [`VirtualDrop`] that won't be copied (its source learns the
/// drop failed).
pub fn discard_virtual_drop(id: u64) {
    #[cfg(windows)]
    virtual_drop::discard(id);
    #[cfg(not(windows))]
    let _ = id;
}

/// Whether the system clipboard holds a picture.
pub fn clipboard_has_image() -> bool {
    #[cfg(windows)]
    {
        clipboard_win::has_image()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Right-button drop of `items` (all inside `folder`) onto the folder
/// `target`: the OS shows its drop menu (copy/move/link here and handlers
/// like archive extraction). Blocks until the menu closes.
pub fn drop_menu(window: isize, folder: &Path, items: &[PathBuf], target: &Path) -> Result<DragOutcome, String> {
    #[cfg(windows)]
    {
        win::drop_menu(window, folder, items, target)
    }
    #[cfg(not(windows))]
    {
        let _ = (window, folder, items, target);
        Err("The drop menu is not available on this platform yet".into())
    }
}

/// What the user picked in the small menu shown after a right-button drop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropChoice {
    Copy,
    Move,
    /// Fall back to the OS drop menu (handlers such as archive extraction).
    More,
    Cancel,
}

/// Our own right-drop menu (Copy here / Move here / More options / Cancel)
/// at the cursor. Blocks until the menu closes.
pub fn drop_choice(window: isize) -> Result<DropChoice, String> {
    #[cfg(windows)]
    {
        win::drop_choice(window)
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        Ok(DropChoice::More)
    }
}

/// Mouse position relative to the window's client area, in logical
/// (DPI-independent) pixels.
pub fn cursor_in_window(window: isize) -> Option<(f32, f32)> {
    #[cfg(windows)]
    {
        win::cursor_in_window(window)
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        None
    }
}

/// Whether the logical right mouse button is down.
pub fn right_button_down() -> bool {
    #[cfg(windows)]
    {
        win::right_button_down()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// A window's restored rectangle (screen pixels, Windows workspace
/// coordinates) and maximised state, saved between sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub maximized: bool,
}

/// Where the window is and whether it's maximised; `None` where unsupported.
pub fn window_placement(window: isize) -> Option<Placement> {
    #[cfg(windows)]
    {
        win::window_placement(window)
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        None
    }
}

/// Puts the window back where [`window_placement`] found it and shows it.
pub fn restore_placement(window: isize, placement: &Placement) {
    #[cfg(windows)]
    win::restore_placement(window, placement);
    #[cfg(not(windows))]
    let _ = (window, placement);
}

#[cfg(test)]
mod tests {
    use super::is_run_with_powershell;

    /// Folders share one cached icon: a server (the `..` of a share's root)
    /// asked first must not put its computer icon on all of them.
    #[cfg(windows)]
    #[test]
    fn folders_with_one_key_get_one_icon() {
        use super::{file_icon, icon_key, large_icon};
        use std::path::Path;
        // As on the app's threads; without it the shell's image list crashes
        // when another test's thread ends COM meanwhile.
        unsafe {
            use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let folder = Path::new(r"C:\some\folder");
        let small = file_icon(folder, true).expect("small folder icon").rgba;
        let large = large_icon(folder, true).expect("large folder icon").rgba;
        for p in [r"\\server", r"\\server\share\folder", "net:"] {
            let p = Path::new(p);
            assert_eq!(icon_key(p, true), icon_key(folder, true), "{}", p.display());
            assert!(file_icon(p, true).expect("small icon").rgba == small, "{}", p.display());
            assert!(large_icon(p, true).expect("large icon").rgba == large, "{}", p.display());
        }
    }

    #[cfg(windows)]
    #[test]
    fn unc_paths_are_network_paths() {
        use super::is_network_path;
        use std::path::Path;
        assert!(is_network_path(Path::new(r"\\server\share\folder")));
        assert!(is_network_path(Path::new(r"\\?\UNC\server\share")));
        assert!(!is_network_path(Path::new(r"relative\folder")));
        assert!(!is_network_path(Path::new("net:")));
    }

    #[test]
    fn run_with_powershell_is_recognised() {
        assert!(is_run_with_powershell("0", "Run with PowerShell"));
        assert!(is_run_with_powershell("0", "Mit PowerShell ausführen"));
        assert!(is_run_with_powershell("", "&Run with PowerShell"));
        assert!(is_run_with_powershell("runps", " Run with PowerShell 7 "));
        assert!(!is_run_with_powershell("open", "Open"));
        assert!(!is_run_with_powershell("edit", "Edit"));
        assert!(!is_run_with_powershell("", "Windows PowerShell"));
        assert!(!is_run_with_powershell("runas", "Run as administrator"));
    }
}
