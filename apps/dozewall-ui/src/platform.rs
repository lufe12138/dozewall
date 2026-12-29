//! `dozewall-ui` 跨平台系统能力统一出口（macOS 走 `dozewall-platform-mac`，Windows 走 `dozewall-platform-win`）。

#[cfg(target_os = "macos")]
pub use dozewall_platform_mac::autostart::{is_autostart_enabled, set_autostart_enabled};
#[cfg(target_os = "macos")]
pub use dozewall_platform_mac::credentials::{
    WEBDAV_CREDENTIAL_TARGET, delete_secret, has_secret, load_secret, save_secret,
};
#[cfg(target_os = "macos")]
pub use dozewall_platform_mac::ipc_sock::send_ipc_command;
#[cfg(target_os = "macos")]
pub use dozewall_platform_mac::runtime::{
    install_ui_standard_menu, local_datetime_ymdhms, move_path_to_trash, spawn_sibling_executable,
};

#[cfg(not(target_os = "macos"))]
pub use dozewall_platform_win::autostart::{is_autostart_enabled, set_autostart_enabled};
#[cfg(not(target_os = "macos"))]
pub use dozewall_platform_win::credentials::{
    WEBDAV_CREDENTIAL_TARGET, delete_secret, has_secret, load_secret, save_secret,
};
#[cfg(not(target_os = "macos"))]
pub use dozewall_platform_win::ipc_pipe::send_ipc_command;
#[cfg(not(target_os = "macos"))]
pub use dozewall_platform_win::runtime::{local_datetime_ymdhms, spawn_sibling_executable};

#[cfg(not(target_os = "macos"))]
pub fn install_ui_standard_menu() {}

#[cfg(not(target_os = "macos"))]
#[allow(dead_code)]
pub fn move_path_to_trash(_path: &std::path::Path) -> Result<(), dozewall_core::traits::PlatformError> {
    Err(dozewall_core::traits::PlatformError::new(
        "移入废纸篓接口仅在 macOS 上可用",
    ))
}
