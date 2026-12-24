//! Shared code of the plotno desktop apps: the sign-in through the browser, the global shortcuts and
//! the offers to finish the installation.
//!
//! @see https://v2.tauri.app/develop/

pub mod account;
mod callback;
#[cfg(any(windows, all(test, target_os = "macos")))]
mod credentials;
pub mod error;
pub mod http;
#[cfg(target_os = "macos")]
pub mod installer;
#[cfg(target_os = "macos")]
mod keychain;
pub mod shortcuts;
