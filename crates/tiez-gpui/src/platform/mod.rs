//! Platform backends. UI code keeps using `crate::win32` as the single
//! panel-integration facade; Windows re-exports the original implementation.

#[cfg(windows)]
#[path = "windows/mod.rs"]
pub mod win32;

#[cfg(target_os = "macos")]
#[path = "macos/mod.rs"]
pub mod win32;
