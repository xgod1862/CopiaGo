//! The Save As dialog, run on its own STA thread so the host's message loop keeps running.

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
            Common::COMDLG_FILTERSPEC, FOLDERID_Downloads, FOS_FORCEFILESYSTEM,
            FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FileSaveDialog, IFileSaveDialog, IShellItem,
            KF_FLAG_DEFAULT, SHGetKnownFolderItem, SIGDN_FILESYSPATH,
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
