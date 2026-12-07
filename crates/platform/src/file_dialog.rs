//! The Windows "Save as" dialog.

use std::path::{Path, PathBuf};

/// Shows the Save dialog owned by `owner` (an HWND), starting in `dir` with `name` filled in. `filter` is
/// `(label, pattern)`, e.g. `("PNG image (*.png)", "*.png")`; `ext` is the default extension without the
/// dot. Asks before overwriting. Blocks until the dialog closes; `None` when cancelled or it failed.
#[cfg(windows)]
pub fn save_file_dialog(owner: isize, dir: &Path, name: &str, filter: (&str, &str), ext: &str) -> Option<PathBuf> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, IBindCtx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FileSaveDialog, IFileSaveDialog, IShellItem, SHCreateItemFromParsingName, FOS_FORCEFILESYSTEM,
        FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, SIGDN_FILESYSPATH,
    };

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let (label, pattern) = (wide(filter.0.as_ref()), wide(filter.1.as_ref()));
        let spec = [COMDLG_FILTERSPEC { pszName: PCWSTR(label.as_ptr()), pszSpec: PCWSTR(pattern.as_ptr()) }];
        let _ = dialog.SetFileTypes(&spec);
        let _ = dialog.SetFileTypeIndex(1);
        let ext = wide(ext.as_ref());
        let _ = dialog.SetDefaultExtension(PCWSTR(ext.as_ptr()));
        let name = wide(name.as_ref());
        let _ = dialog.SetFileName(PCWSTR(name.as_ptr()));
        if let Ok(options) = dialog.GetOptions() {
            let _ = dialog.SetOptions(options | FOS_OVERWRITEPROMPT | FOS_PATHMUSTEXIST | FOS_FORCEFILESYSTEM);
        }
        let folder = wide(dir.as_os_str());
        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(folder.as_ptr()), None::<&IBindCtx>) {
            let _ = dialog.SetFolder(&item);
        }
        dialog.Show(Some(HWND(owner as *mut c_void))).ok()?;
        let item = dialog.GetResult().ok()?;
        let text = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = PathBuf::from(text.to_string().ok()?);
        CoTaskMemFree(Some(text.0 as *const c_void));
        Some(path)
    }
}

#[cfg(not(windows))]
pub fn save_file_dialog(_owner: isize, _dir: &Path, _name: &str, _filter: (&str, &str), _ext: &str) -> Option<PathBuf> {
    None
}
