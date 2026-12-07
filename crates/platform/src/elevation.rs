//! Named pipe and process launch for jobs run with administrator rights
//! (`rc_core::ops::elevated`): the normal process creates a pipe only the
//! current user (and elevated administrators) can open, starts
//! `rustcommander.exe --elevated-job <pipe>` through UAC and accepts exactly
//! that process as the client; the helper connects back and checks it is
//! talking to the process named in the pipe name. The helper is the trusted,
//! more privileged side: the checks here keep anyone else from driving it or
//! talking to the parent in its place.
//!
//! All I/O is overlapped, so one thread can read while another writes (a
//! synchronous pipe handle serialises them: a pending read would block every
//! write).

use std::io;
use std::path::{Component, Path, Prefix};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_CANCELLED, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_ELEVATION,
    TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetDriveTypeW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
    FILE_GENERIC_READ, FILE_SHARE_NONE, FILE_WRITE_DATA, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, GetProcessId, OpenProcess, OpenProcessToken,
    QueryFullProcessImageNameW, WaitForMultipleObjects, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

const PIPE_PREFIX: &str = r"\\.\pipe\RustCommander-";
/// How long the launched helper has to connect once it runs.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Pipe buffer sizes (a hint; bigger messages still go through).
const BUFFER: u32 = 64 * 1024;

/// A Win32 error as the `io::Error` of its code (not of the HRESULT, which
/// would show as "os error -2147024894" and have no `ErrorKind`).
fn os(e: windows::core::Error) -> io::Error {
    io::Error::from_raw_os_error(e.code().0 & 0xFFFF)
}

/// A handle closed when dropped.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: a handle we opened and own.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// SAFETY: kernel handles may be used and closed from any thread.
unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}

/// One end of a connected pipe. `&Pipe` reads and writes, from several
/// threads at once (one reader, one writer).
pub struct Pipe(Owned);

impl Pipe {
    /// One overlapped read or write, waited for.
    fn transfer(&self, read: Option<&mut [u8]>, write: Option<&[u8]>) -> io::Result<usize> {
        // SAFETY: the OVERLAPPED and its event outlive the operation: we wait
        // for it to finish (GetOverlappedResult with wait) before returning.
        unsafe {
            let event = Owned(CreateEventW(None, true, false, PCWSTR::null()).map_err(os)?);
            let mut ov = OVERLAPPED { hEvent: event.0, ..Default::default() };
            let started = match (read, write) {
                (Some(buf), _) => ReadFile(self.0 .0, Some(buf), None, Some(&mut ov)),
                (_, Some(buf)) => WriteFile(self.0 .0, Some(buf), None, Some(&mut ov)),
                _ => return Ok(0),
            };
            if let Err(e) = started {
                if e.code() != ERROR_IO_PENDING.to_hresult() {
                    return Err(os(e));
                }
            }
            let mut n = 0;
            GetOverlappedResult(self.0 .0, &ov, &mut n, true).map_err(os)?;
            Ok(n as usize)
        }
    }

    pub fn read_exact(&self, buf: &mut [u8]) -> io::Result<()> {
        let mut done = 0;
        while done < buf.len() {
            match self.transfer(Some(&mut buf[done..]), None)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                n => done += n,
            }
        }
        Ok(())
    }

    pub fn write_all(&self, buf: &[u8]) -> io::Result<()> {
        let mut done = 0;
        while done < buf.len() {
            match self.transfer(None, Some(&buf[done..]))? {
                0 => return Err(io::ErrorKind::WriteZero.into()),
                n => done += n,
            }
        }
        Ok(())
    }
}

/// A started helper process (`process` is `None` for a helper running on a
/// thread of this process, in tests).
pub struct Helper {
    pid: u32,
    process: Option<Owned>,
}

impl Helper {
    /// The helper loop runs on a thread of this process (tests): the client
    /// is this process.
    pub fn in_process() -> Helper {
        // SAFETY: no preconditions.
        Helper { pid: unsafe { GetCurrentProcessId() }, process: None }
    }

    /// A child started without elevation (tests: no UAC prompt).
    pub fn from_child(child: std::process::Child) -> Helper {
        use std::os::windows::io::IntoRawHandle;
        let pid = child.id();
        Helper { pid, process: Some(Owned(HANDLE(child.into_raw_handle()))) }
    }
}

/// A new pipe name `\\.\pipe\RustCommander-<pid>-<n>`: the helper checks
/// that the pipe's server is process `<pid>`.
pub fn new_pipe_name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    // SAFETY: no preconditions.
    let pid = unsafe { GetCurrentProcessId() };
    format!("{PIPE_PREFIX}{pid}-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// The pid in a name made by [`new_pipe_name`]; `None` for anything else.
/// (Threat: a helper pointed at another path, e.g. a remote pipe
/// `\\host\pipe\x` or a file, would connect to something we don't control
/// or send credentials over the network.)
pub fn pipe_name_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix(PIPE_PREFIX)?;
    let (pid, n) = rest.split_once('-')?;
    let digits = |s: &str| !s.is_empty() && s.len() <= 10 && s.bytes().all(|b| b.is_ascii_digit());
    (digits(pid) && digits(n) && n.parse::<u32>().is_ok()).then(|| pid.parse().ok())?
}

/// Starts `exe args` elevated through UAC ("runas"), hidden. Blocks while
/// the UAC prompt is up. A declined prompt is an error saying so.
pub fn run_elevated(exe: &Path, args: &str) -> io::Result<Helper> {
    let file = HSTRING::from(exe.as_os_str());
    let params = HSTRING::from(args);
    let verb = HSTRING::from("runas");
    // SAFETY: the strings outlive the call; COM is set up for ShellExecuteEx
    // on this thread and torn down again if we set it up.
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok();
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        let result = ShellExecuteExW(&mut info);
        if com {
            CoUninitialize();
        }
        match result {
            Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => {
                Err(io::Error::other("The administrator prompt (UAC) was declined"))
            }
            Err(e) => Err(os(e)),
            Ok(()) if info.hProcess.is_invalid() => Err(io::Error::other("The administrator helper did not start")),
            Ok(()) => {
                let process = Owned(info.hProcess);
                match GetProcessId(process.0) {
                    0 => Err(io::Error::last_os_error()),
                    pid => Ok(Helper { pid, process: Some(process) }),
                }
            }
        }
    }
}

/// The SID of this process's user, as a string (`S-1-5-21-...`).
fn user_sid() -> io::Result<String> {
    // SAFETY: the buffer is sized as GetTokenInformation asks and aligned
    // for TOKEN_USER (u64 storage); the SID string is freed with LocalFree.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(os)?;
        let token = Owned(token);
        let mut len = 0;
        let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        GetTokenInformation(token.0, TokenUser, Some(buf.as_mut_ptr().cast()), len, &mut len).map_err(os)?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text).map_err(os)?;
        let sid = text.to_string();
        LocalFree(Some(HLOCAL(text.0.cast())));
        sid.map_err(|_| io::Error::other("bad SID"))
    }
}

/// Whether this process runs with administrator rights (an elevated token).
pub fn is_elevated() -> bool {
    // SAFETY: TOKEN_ELEVATION is the documented output of TokenElevation.
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let token = Owned(token);
        let mut info = TOKEN_ELEVATION::default();
        let mut len = 0;
        GetTokenInformation(
            token.0,
            TokenElevation,
            Some((&mut info as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok()
            && info.TokenIsElevated != 0
    }
}

/// Full path of the program process `pid` runs (`None`: can't tell).
fn process_image(pid: u32) -> Option<String> {
    // SAFETY: the buffer length is passed in and updated by the call.
    unsafe {
        let process = Owned(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// Creates the pipe `name`, starts the helper with `launch` and waits until
/// it connects. Only that process is accepted as the client.
pub fn serve(name: &str, launch: impl FnOnce() -> io::Result<Helper>) -> io::Result<Pipe> {
    if pipe_name_pid(name).is_none() {
        return Err(io::Error::other("bad pipe name"));
    }
    // DACL (protected, no inherited entries): read + write data only (not
    // FILE_CREATE_PIPE_INSTANCE, which "generic write" includes), for this
    // user and for elevated administrators (a standard user's helper runs
    // as the administrator who typed the password). Threat: other users'
    // processes opening the pipe and driving or impersonating the helper.
    let rights = (FILE_GENERIC_READ | FILE_WRITE_DATA).0;
    let sddl = HSTRING::from(format!("D:P(A;;0x{rights:x};;;{})(A;;0x{rights:x};;;BA)", user_sid()?));
    let name_w = HSTRING::from(name);
    // SAFETY: the security descriptor lives until after CreateNamedPipeW and
    // is freed with LocalFree; the OVERLAPPED and its event outlive the
    // connect: it's waited for (or cancelled and then waited for).
    unsafe {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(&sddl, SDDL_REVISION_1, &mut sd, None).map_err(os)?;
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        // FIRST_PIPE_INSTANCE: fail if someone created this name first
        // (threat: a squatter's pipe receiving the helper). One instance:
        // nobody can add another to grab the helper's connection.
        // REJECT_REMOTE_CLIENTS: no connections over the network.
        let handle = CreateNamedPipeW(
            &name_w,
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            BUFFER,
            BUFFER,
            0,
            Some(&attrs),
        );
        LocalFree(Some(HLOCAL(sd.0)));
        if handle.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        let pipe = Pipe(Owned(handle));
        let helper = launch()?;

        let event = Owned(CreateEventW(None, true, false, PCWSTR::null()).map_err(os)?);
        let mut ov = OVERLAPPED { hEvent: event.0, ..Default::default() };
        match ConnectNamedPipe(handle, Some(&mut ov)) {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                let mut waits = vec![event.0];
                waits.extend(helper.process.as_ref().map(|p| p.0));
                let woke = WaitForMultipleObjects(&waits, false, CONNECT_TIMEOUT.as_millis() as u32);
                if woke != WAIT_OBJECT_0 {
                    let _ = CancelIoEx(handle, Some(&ov));
                }
                let mut n = 0;
                if GetOverlappedResult(handle, &ov, &mut n, true).is_err() || woke != WAIT_OBJECT_0 {
                    let why = match woke.0 {
                        1 => "The administrator helper ended before it connected",
                        _ => "The administrator helper did not connect in time",
                    };
                    return Err(io::Error::other(why));
                }
            }
            Err(e) => return Err(os(e)),
        }
        // Threat: another process connecting first and receiving the job
        // or answering for the helper.
        let mut client = 0;
        GetNamedPipeClientProcessId(handle, &mut client).map_err(os)?;
        if client != helper.pid {
            return Err(io::Error::other(format!(
                "An unexpected process ({client}) connected instead of the administrator helper ({})",
                helper.pid
            )));
        }
        Ok(pipe)
    }
}

/// The helper's side: opens the pipe `name` (made by [`new_pipe_name`]) and
/// checks its server is the process the name says, running this same
/// program when we're elevated.
pub fn connect(name: &str) -> io::Result<Pipe> {
    let pid = pipe_name_pid(name).ok_or_else(|| io::Error::other("bad pipe name"))?;
    let name_w = HSTRING::from(name);
    // SAFETY: plain Win32 calls; the handle is owned by `Pipe`.
    unsafe {
        // SECURITY_IDENTIFICATION: the server may learn who we are but can't
        // act as us (threat: the pipe's creator impersonating our elevated
        // token). Read + write data only, as the pipe's DACL grants.
        let handle = CreateFileW(
            &name_w,
            (FILE_GENERIC_READ | FILE_WRITE_DATA).0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            None,
        ).map_err(os)?;
        let pipe = Pipe(Owned(handle));
        // Threat: a pipe of the same name created by another process.
        let mut server = 0;
        GetNamedPipeServerProcessId(handle, &mut server).map_err(os)?;
        if server != pid {
            return Err(io::Error::other(format!("The pipe belongs to process {server}, not {pid}")));
        }
        // Threat: another program of this user starting us with UAC and
        // feeding us jobs (the prompt would say RustCommander). It can't be
        // told apart from RustCommander if it controls that process too.
        if is_elevated() {
            let same = match (process_image(GetCurrentProcessId()), process_image(server)) {
                (Some(ours), Some(theirs)) => ours.to_lowercase() == theirs.to_lowercase(),
                _ => false,
            };
            if !same {
                return Err(io::Error::other("The pipe's server is not RustCommander"));
            }
        }
        Ok(pipe)
    }
}

/// Whether `path`'s drive (`C:\...`) is a local one: fixed, removable,
/// optical or RAM disk, not a mapped network drive. False for other paths.
pub fn on_local_drive(path: &Path) -> bool {
    let Some(Component::Prefix(prefix)) = path.components().next() else { return false };
    let Prefix::Disk(letter) = prefix.kind() else { return false };
    let root = HSTRING::from(format!("{}:\\", letter as char));
    // SAFETY: plain Win32 call with a NUL-terminated string.
    let kind = unsafe { GetDriveTypeW(&root) };
    // DRIVE_REMOVABLE, DRIVE_FIXED, DRIVE_CDROM, DRIVE_RAMDISK.
    matches!(kind, 2 | 3 | 5 | 6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_names() {
        let name = new_pipe_name();
        assert_eq!(pipe_name_pid(&name), Some(std::process::id()));
        for bad in [
            r"\\.\pipe\RustCommander-12",
            r"\\.\pipe\RustCommander-12-",
            r"\\.\pipe\RustCommander--1",
            r"\\.\pipe\RustCommander-1a-1",
            r"\\.\pipe\RustCommander-1-1\x",
            r"\\host\pipe\RustCommander-1-1",
            r"\\.\pipe\Other-1-1",
            r"C:\RustCommander-1-1",
            r"\\.\pipe\RustCommander-99999999999-1",
        ] {
            assert_eq!(pipe_name_pid(bad), None, "{bad}");
        }
    }

    #[test]
    fn pipe_round_trip_and_client_check() {
        let name = new_pipe_name();
        let client_name = name.clone();
        let client = std::thread::spawn(move || {
            // Retry until the server created the pipe.
            for _ in 0..200 {
                if let Ok(pipe) = connect(&client_name) {
                    let mut buf = [0u8; 5];
                    pipe.read_exact(&mut buf).unwrap();
                    pipe.write_all(&buf.map(|b| b.to_ascii_uppercase())).unwrap();
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("no pipe");
        });
        let pipe = serve(&name, || Ok(Helper::in_process())).unwrap();
        pipe.write_all(b"hello").unwrap();
        let mut buf = [0u8; 5];
        pipe.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"HELLO");
        client.join().unwrap();
        drop(pipe);

        // A client that isn't the launched process is refused.
        let name = new_pipe_name();
        let client_name = name.clone();
        let client = std::thread::spawn(move || {
            for _ in 0..200 {
                if connect(&client_name).is_ok() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let other = Helper { pid: 4, process: None };
        assert!(serve(&name, || Ok(other)).is_err());
        client.join().unwrap();
    }

    #[test]
    fn squatted_name_is_refused() {
        let name = new_pipe_name();
        let (tx, rx) = std::sync::mpsc::channel();
        let first_name = name.clone();
        let first = std::thread::spawn(move || {
            // Holds the name until the second attempt is done.
            let _ = serve(&first_name, || {
                tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(300));
                Err(io::Error::other("stop"))
            });
        });
        rx.recv().unwrap();
        assert!(serve(&name, || Ok(Helper::in_process())).is_err());
        first.join().unwrap();
    }

    #[test]
    fn local_drives() {
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        assert!(on_local_drive(Path::new(&format!(r"{system}\Windows"))));
        assert!(!on_local_drive(Path::new(r"\\server\share\x")));
        assert!(!on_local_drive(Path::new(r"relative\x")));
    }
}
