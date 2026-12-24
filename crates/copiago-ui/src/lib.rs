//! Composition popup, animation, and settings views. The `stream` model is
//! platform-independent so its rules can be tested on any system.

#[cfg(windows)]
pub mod animation;
#[cfg(windows)]
pub mod components;
#[cfg(windows)]
pub mod composition;
#[cfg(windows)]
pub mod focus;
#[cfg(windows)]
pub mod history;
#[cfg(windows)]
pub mod page_transition;
#[cfg(windows)]
pub mod panel;
#[cfg(windows)]
pub mod settings_page;
#[cfg(any(windows, test))]
mod shortcut;
pub mod stream;

#[cfg(any(windows, test))]
mod zoom;
