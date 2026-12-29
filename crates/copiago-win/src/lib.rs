//! Windows clipboard, imaging, tray, startup, and HTTP integration.

#[cfg(windows)]
pub mod clipboard;
#[cfg(windows)]
pub mod dialog;
#[cfg(any(windows, test))]
mod heic;
#[cfg(windows)]
pub mod explorer;
#[cfg(windows)]
pub mod http;
#[cfg(windows)]
pub mod image;
#[cfg(windows)]
pub mod instance;
#[cfg(any(windows, test))]
mod read_sequence;
#[cfg(windows)]
mod registry;
#[cfg(windows)]
pub mod startup;
#[cfg(windows)]
pub mod tray;
#[cfg(windows)]
pub mod update;
