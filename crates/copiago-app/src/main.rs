#![cfg_attr(windows, windows_subsystem = "windows")]

use std::{env, process::ExitCode};

#[cfg(windows)]
mod clipboard;
#[cfg(any(windows, test))]
mod connection_history;
#[cfg(any(windows, test))]
mod file_task;
#[cfg(windows)]
mod gui;
#[cfg(windows)]
mod headless;
#[cfg(any(windows, test))]
mod lan;
#[cfg(windows)]
mod launch;
#[cfg(any(windows, test))]
mod pause;
#[cfg(windows)]
mod service;
#[cfg(any(windows, test))]
mod tray_click;
#[cfg(windows)]
mod window;
#[cfg(windows)]
mod worker;

const USAGE: &str = "Usage: copiago [--minimized | --headless]";

#[cfg(windows)]
const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let flag = args.next();
    #[cfg(windows)]
    if flag.as_deref() == Some("--explorer-server".as_ref()) {
        // The COM runtime normally appends -Embedding to LocalServer32.
        let valid = args
            .next()
            .is_none_or(|arg| arg.eq_ignore_ascii_case("-Embedding"))
            && args.next().is_none();
        return if valid && copiago_win::explorer::enabled().unwrap_or(false) {
            start_explorer_server()
        } else {
            ExitCode::FAILURE
        };
    }
    match (flag.as_deref().and_then(|arg| arg.to_str()), args.next()) {
        (Some("--headless"), None) => run(true, false),
        (Some("--minimized"), None) => run(false, true),
        #[cfg(windows)]
        (Some("--remove-explorer-menu"), None) => {
            match copiago_win::explorer::set_enabled(false, "") {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            }
        }
        #[cfg(windows)]
        (Some("--cleanup-paste-files"), None) => {
            match copiago_win::clipboard::cleanup_after_exit() {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            }
        }
        #[cfg(windows)]
        (Some(service::REPAIR_FLAG), None) => {
            // The elevated copy started by the "Repair connection service" button. It
            // must not take the single-instance lock held by the running app.
            ExitCode::from(service::repair().min(255) as u8)
        }
        #[cfg(windows)]
        (Some(service::DRIVER_REPAIR_FLAG), None) => {
            ExitCode::from(service::repair_driver().min(255) as u8)
        }
        (Some("--help" | "-h"), None) => {
            attach_console();
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        (None, None) if flag.is_none() => run(false, false),
        _ => {
            attach_console();
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// COM activation must not silently succeed just because an unrelated portable or
/// installed copy holds the session mutex. Never forward paths to that other copy.
#[cfg(windows)]
fn start_explorer_server() -> ExitCode {
    use copiago_core::i18n::{LanguagePreference, tr};
    use windows::{
        Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK, MessageBoxW},
        core::{HSTRING, w},
    };

    match launch::Launch::acquire(true) {
        Ok(Some(launch)) => {
            if gui::run(launch, true) {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Ok(None) if copiago_win::instance::Instance::other_copy_running() => {
            let message = tr!(
                LanguagePreference::System.resolve(),
                "另一份 CopiaGo 正在运行，文件未发送。请退出托盘中的 CopiaGo 后重新右键发送，或在正在运行的版本中打开「设置 → 通用 → 右键菜单显示『发送到手机』」。"
            );
            // SAFETY: The strings outlive this unowned, synchronous system dialog.
            unsafe {
                let _ = MessageBoxW(
                    None,
                    &HSTRING::from(message.as_ref()),
                    w!("CopiaGo"),
                    MB_OK | MB_ICONWARNING,
                );
            }
            ExitCode::FAILURE
        }
        Ok(None) => ExitCode::SUCCESS,
        Err(error) => {
            gui::report_error("explorer_instance", &error);
            ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
fn run(headless: bool, minimized: bool) -> ExitCode {
    if headless {
        attach_console();
    }
    let start = launch::Launch::acquire(minimized || headless);
    let success = match start {
        Ok(None) => true,
        Ok(Some(launch)) if headless => headless::run(launch),
        Ok(Some(launch)) => gui::run(launch, minimized),
        Err(error) => {
            gui::report_error("instance", &error);
            if headless {
                eprintln!("Could not start CopiaGo: {error}");
            }
            false
        }
    };
    if success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(windows)]
fn attach_console() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: This attaches the calling process to its parent's console, when available.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

#[cfg(not(windows))]
fn attach_console() {}

#[cfg(not(windows))]
fn run(_: bool, _: bool) -> ExitCode {
    eprintln!("CopiaGo requires Windows");
    ExitCode::FAILURE
}
