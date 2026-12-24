//! Shell operations, run on dedicated STA threads so the host's message loop keeps running.

mod reveal_file;
pub use reveal_file::reveal_files;

use std::io;
use std::path::PathBuf;
use std::thread;

use windows::{
    Win32::{
        Foundation::{ERROR_CANCELLED, RPC_E_CHANGED_MODE},
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoTaskMemFree, CoUninitialize,
        },
        UI::Shell::{
            Common::COMDLG_FILTERSPEC, FOLDERID_Downloads, FOS_ALLOWMULTISELECT,
            FOS_DONTADDTORECENT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NODEREFERENCELINKS,
            FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog,
            FileSaveDialog, IFileOpenDialog, IFileSaveDialog, IShellItem, KF_FLAG_DEFAULT,
            SHGetKnownFolderItem, SIGDN_FILESYSPATH,
        },
    },
    core::{HRESULT, HSTRING, PCWSTR},
};

/// Localized text for one Save As dialog.
pub struct SaveRequest {
    pub title: String,
    pub file_name: String,
    /// The file type label, such as "ZIP archive".
    pub type_name: String,
    /// The extension without a dot, such as "zip".
    pub extension: String,
}

/// Shows the dialog without an owner, first opening in Downloads unless the user chose
/// another folder before. `done` runs on the dialog thread with the chosen path, or None
/// when the user canceled or the dialog failed.
pub fn save_file(
    request: SaveRequest,
    done: impl FnOnce(Option<PathBuf>) + Send + 'static,
) -> io::Result<()> {
    thread::Builder::new()
        .name("copiago-save-dialog".into())
        .spawn(move || done(show(&request).ok().flatten()))?;
    Ok(())
}

fn show(request: &SaveRequest) -> windows::core::Result<Option<PathBuf>> {
    let _apartment = Apartment::initialize()?;
    let title = HSTRING::from(&request.title);
    let file_name = HSTRING::from(&request.file_name);
    let type_name = HSTRING::from(&request.type_name);
    let pattern = HSTRING::from(format!("*.{}", request.extension));
    let extension = HSTRING::from(&request.extension);
    // SAFETY: COM is initialized on this thread for the dialog's lifetime. Every string
    // passed to the dialog outlives the call that receives it.
    unsafe {
        let dialog: IFileSaveDialog =
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetTitle(&title)?;
        dialog.SetFileName(&file_name)?;
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
            pszName: PCWSTR(type_name.as_ptr()),
            pszSpec: PCWSTR(pattern.as_ptr()),
        }])?;
        dialog.SetDefaultExtension(&extension)?;
        let options = dialog.GetOptions()?;
        dialog
            .SetOptions(options | FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)?;
        if let Ok(folder) =
            SHGetKnownFolderItem::<IShellItem>(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None)
        {
            dialog.SetDefaultFolder(&folder)?;
        }
        if let Err(error) = dialog.Show(None) {
            return if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = name.to_string();
        CoTaskMemFree(Some(name.0.cast()));
        Ok(Some(PathBuf::from(path?)))
    }
}

/// Run on a dedicated STA thread. The caller validates the selected directory
/// against local storage and cleanup policy before persisting it.
pub fn choose_folder(title: &str) -> windows::core::Result<Option<PathBuf>> {
    let _apartment = Apartment::initialize()?;
    // SAFETY: All COM objects stay on this initialized thread. The result name
    // is copied and released with the COM task allocator, including on error.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetTitle(&HSTRING::from(title))?;
        dialog.SetOptions(
            dialog.GetOptions()?
                | FOS_PICKFOLDERS
                | FOS_FORCEFILESYSTEM
                | FOS_PATHMUSTEXIST
                | FOS_DONTADDTORECENT
                | FOS_NODEREFERENCELINKS,
        )?;
        if let Err(error) = dialog.Show(None) {
            return if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = name.to_string();
        CoTaskMemFree(Some(name.0.cast()));
        Ok(Some(PathBuf::from(path?)))
    }
}

/// The caller runs this on a dedicated STA thread. Nothing is added to Recent Items.
/// An empty selection means the user closed the dialog without pressing Send.
pub fn choose_files(title: &str, confirm: &str) -> windows::core::Result<Vec<PathBuf>> {
    let _apartment = Apartment::initialize()?;
    // SAFETY: All COM calls and releases stay on this initialized dialog thread.
    // The shell allocates each display name with the COM task allocator.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetTitle(&HSTRING::from(title))?;
        dialog.SetOkButtonLabel(&HSTRING::from(confirm))?;
        dialog.SetOptions(
            dialog.GetOptions()?
                | FOS_ALLOWMULTISELECT
                | FOS_FORCEFILESYSTEM
                | FOS_FILEMUSTEXIST
                | FOS_PATHMUSTEXIST
                | FOS_DONTADDTORECENT
                | FOS_NODEREFERENCELINKS,
        )?;
        if let Err(error) = dialog.Show(None) {
            return if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                Ok(Vec::new())
            } else {
                Err(error)
            };
        }
        let items = dialog.GetResults()?;
        (0..items.GetCount()?)
            .map(|index| {
                let name = items.GetItemAt(index)?.GetDisplayName(SIGDN_FILESYSPATH)?;
                let path = name.to_string();
                CoTaskMemFree(Some(name.0.cast()));
                Ok(PathBuf::from(path?))
            })
            .collect()
    }
}

/// Initialize COM for Shell calls on a worker thread. Keep teardown on
/// that same thread, even when the operation fails.
pub fn with_shell<T>(work: impl FnOnce() -> T) -> windows::core::Result<T> {
    let _apartment = Apartment::initialize()?;
    Ok(work())
}

struct Apartment(bool);

impl Apartment {
    fn initialize() -> windows::core::Result<Self> {
        // SAFETY: A null reserved pointer is required. S_OK and S_FALSE are balanced on drop.
        let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if result == RPC_E_CHANGED_MODE {
            return Ok(Self(false));
        }
        result.ok()?;
        Ok(Self(true))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: This value owns a matching initialization on this thread.
            unsafe { CoUninitialize() };
        }
    }
}
