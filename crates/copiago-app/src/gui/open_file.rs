//! Only an explicit OpenFile action may hand a local file to Windows.
use super::{
    Host,
    reveal_file::{ShellAction, ShellNotice},
};
use copiago_core::i18n::message;
use copiago_ui::history::FileTarget;
use std::{io, os::windows::ffi::OsStrExt, path::Path};
use windows_sys::{
    Win32::{
        Foundation::ERROR_CANCELLED,
        UI::{
            Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW},
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
    w,
};

impl Host<'_> {
    pub(super) fn open_file(&mut self, target: FileTarget) {
        let Some(file) = self.history_page.local_file(target).cloned() else {
            return;
        };
        self.run_file_shell(ShellAction::Open, move || {
            let Ok(pin) = file.pin() else {
                return Some(ShellNotice(
                    message!("文件可能已移动、删除、替换或无法访问"),
                    Some(target),
                ));
            };
            match copiago_win::dialog::with_shell(|| shell_open(pin.path())) {
                Ok(Ok(())) => None,
                Ok(Err(err)) if err.raw_os_error() == Some(ERROR_CANCELLED as i32) => None,
                _ => Some(ShellNotice(
                    message!("Windows 无法打开文件，请检查默认应用和访问权限"),
                    None,
                )),
            }
        });
    }
}

pub(super) fn shell_open(path: &Path) -> io::Result<()> {
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: all optional parameters are null and no handle is requested.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    // Keep the file guarded through dispatch. No parameters, environment
    // expansion, elevation or suppression of Windows security prompts.
    info.fMask = SEE_MASK_NOASYNC;
    info.lpVerb = w!("open");
    info.lpFile = path.as_ptr();
    info.nShow = SW_SHOWNORMAL;
    // SAFETY: the checked absolute path and verb are NUL-terminated and live
    // through the call. The struct is initialized and writable.
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
