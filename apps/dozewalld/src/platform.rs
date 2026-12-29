//! `dozewalld` 跨平台适配桥接层：把 Windows 与 macOS 底层能力收口为统一的守护进程接口。

use std::process::ExitCode;

use dozewall_core::config::{AccentColor, ThemeMode};
use dozewall_core::hotkeys::HotkeyAction;
use dozewall_core::model::DisplayId;
use dozewall_core::traits::PlatformError;

/// 统一的平台视频渲染诊断快照（供 `diagnostics.rs` 平台无关组装）。
#[derive(Debug, Clone)]
pub struct DaemonVideoDiagnostics {
    pub engine_label: String,
    pub worker_pid: Option<u32>,
    pub worker_private_working_set_bytes: Option<u64>,
    pub worker_working_set_bytes: Option<u64>,
    pub worker_private_commit_bytes: Option<u64>,
    pub native_size: Option<(u32, u32)>,
    pub target_size: (u32, u32),
    pub gpu_name: Option<String>,
    pub gpu_dedicated_capacity_bytes: Option<u64>,
    pub gpu_local_usage_bytes: Option<u64>,
    pub gpu_non_local_usage_bytes: Option<u64>,
}

/// 跨平台托盘/菜单栏动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonTrayAction {
    OpenManager,
    TogglePause,
    ShowDiagnostics,
    ToggleOcclusionPause,
    ToggleGameSuspend,
    #[allow(dead_code)]
    ToggleDesktopIcons,
    ReattachDesktop,
    Quit,
}

/// 跨平台托盘状态摘要。
#[derive(Debug, Clone)]
pub struct DaemonTrayState {
    pub status_label: String,
    pub memory_badge: String,
    pub version_label: String,
    pub is_manual_paused: bool,
    pub pause_on_occluded: bool,
    pub release_on_game: bool,
    #[allow(dead_code)]
    pub desktop_icons_hidden: bool,
    #[allow(dead_code)]
    pub theme: ThemeMode,
    #[allow(dead_code)]
    pub accent: AccentColor,
}

/// 跨平台守护主循环事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum DaemonEvent {
    ShellRestarted,
    DisplayLayoutChanged,
    EnvironmentCheckTick,
    MediaEngineNotification,
    IpcCommandReceived,
    DiagnosticsTimer,
    TrayDoubleClicked,
    TrayContextMenuRequested,
    DesktopBlankDoubleClicked,
    SystemThemeChanged,
    HotkeyPressed(HotkeyAction),
    TrayAction(DaemonTrayAction),
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use dozewall_platform_mac::create_macos_backend;
    use dozewall_platform_mac::desktop_host::MacDesktopLayerHost;
    use dozewall_platform_mac::environment_probe::MacEnvironmentProbe;
    pub use dozewall_platform_mac::hotkeys::{sync_global_hotkeys, unregister_all_global_hotkeys};
    pub use dozewall_platform_mac::ipc_sock::{LocalIpcServer, send_ipc_command};
    use dozewall_platform_mac::media_renderer::MacMediaRenderer;
    use dozewall_platform_mac::runtime::{MacDesktopEvent, MacProcessGuard};
    pub use dozewall_platform_mac::runtime::{
        SingleInstanceGuard, close_sibling_ui_windows, is_system_dark_mode, local_datetime_ymdhms,
        local_minutes_of_day, local_time_hms, query_process_memory_snapshot, request_quit,
        schedule_diagnostics_snapshot_ms, spawn_sibling_executable, try_attach_parent_console,
    };
    use dozewall_platform_mac::tray::{MacSystemTray, MacTrayState, TrayMenuAction};
    pub use dozewall_platform_mac::tray::{show_error_dialog, show_info_dialog};

    pub type PlatformHost = MacDesktopLayerHost;
    pub type PlatformRenderer = MacMediaRenderer;
    pub type PlatformProbe = MacEnvironmentProbe;
    pub type ProcessGuard = MacProcessGuard;

    pub fn maybe_run_video_worker_from_args() -> Option<ExitCode> {
        None
    }

    pub fn create_backend() -> (PlatformHost, PlatformRenderer, PlatformProbe) {
        create_macos_backend()
    }

    pub fn host_mode_label(host: &PlatformHost) -> &'static str {
        host.desktop_mode_label()
    }

    pub fn renderer_video_diagnostics(
        renderer: &PlatformRenderer,
        display_id: &DisplayId,
    ) -> Option<DaemonVideoDiagnostics> {
        renderer.video_diagnostics(display_id).map(|d| DaemonVideoDiagnostics {
            engine_label: d.engine_label,
            worker_pid: d.worker_pid,
            worker_private_working_set_bytes: d.worker_private_working_set_bytes,
            worker_working_set_bytes: d.worker_working_set_bytes,
            worker_private_commit_bytes: d.worker_private_commit_bytes,
            native_size: d.native_size,
            target_size: d.target_size,
            gpu_name: d.gpu_name,
            gpu_dedicated_capacity_bytes: d.gpu_dedicated_capacity_bytes,
            gpu_local_usage_bytes: d.gpu_local_usage_bytes,
            gpu_non_local_usage_bytes: d.gpu_non_local_usage_bytes,
        })
    }

    pub fn tray_mounted_note() -> &'static str {
        "已挂载到顶部状态栏，点击菜单栏图标可快捷控制、暂停或打开管理中心"
    }

    pub fn is_desktop_icons_hidden() -> Option<bool> {
        None
    }

    pub fn set_desktop_icons_hidden(_hidden: bool) -> Result<bool, PlatformError> {
        Ok(false)
    }

    pub fn set_double_click_toggle_enabled(_enabled: bool) -> Result<(), PlatformError> {
        Ok(())
    }

    pub fn sync_double_click_foreground_state() {}

    pub fn shutdown_double_click_listener() {}

    /// macOS 下无需写入系统原生壁纸的空实现（macOS 截屏默认完整包含桌面层窗口）。
    #[derive(Debug, Default)]
    pub struct SystemWallpaperSync;

    impl SystemWallpaperSync {
        pub fn new() -> Self {
            Self
        }

        pub fn is_display_synced(&self, _display_id: &DisplayId) -> bool {
            false
        }

        pub fn sync_static_wallpaper(
            &mut self,
            _display: &dozewall_core::model::DisplayInfo,
            _path: &std::path::Path,
            _scale_mode: dozewall_core::model::ScaleMode,
        ) -> Result<bool, PlatformError> {
            Ok(false)
        }

        pub fn restore_display(&mut self, _display_id: &DisplayId) -> Result<bool, PlatformError> {
            Ok(false)
        }

        pub fn restore_all(&mut self) -> Result<bool, PlatformError> {
            Ok(false)
        }
    }

    fn to_mac_tray_state(s: &DaemonTrayState) -> MacTrayState {
        MacTrayState {
            status_label: s.status_label.clone(),
            memory_badge: s.memory_badge.clone(),
            version_label: s.version_label.clone(),
            is_manual_paused: s.is_manual_paused,
            pause_on_occluded: s.pause_on_occluded,
            release_on_game: s.release_on_game,
        }
    }

    pub struct PlatformTray {
        inner: MacSystemTray,
    }

    impl PlatformTray {
        pub fn new(tooltip: &str, state: &DaemonTrayState) -> Result<Self, PlatformError> {
            Ok(Self {
                inner: MacSystemTray::new(tooltip, &to_mac_tray_state(state))?,
            })
        }

        pub fn update_tooltip(&self, tooltip: &str) {
            self.inner.update_tooltip(tooltip);
        }

        pub fn sync_state(&self, state: &DaemonTrayState) {
            self.inner.update_menu_state(&to_mac_tray_state(state));
        }

        pub fn reinstall(&mut self, tooltip: &str) -> Result<(), PlatformError> {
            self.inner.update_tooltip(tooltip);
            Ok(())
        }

        pub fn show_context_menu(&self, _state: &DaemonTrayState) -> Option<DaemonTrayAction> {
            None
        }
    }

    fn map_action(a: TrayMenuAction) -> DaemonTrayAction {
        match a {
            TrayMenuAction::OpenManager => DaemonTrayAction::OpenManager,
            TrayMenuAction::TogglePause => DaemonTrayAction::TogglePause,
            TrayMenuAction::ShowDiagnostics => DaemonTrayAction::ShowDiagnostics,
            TrayMenuAction::ToggleOcclusionPause => DaemonTrayAction::ToggleOcclusionPause,
            TrayMenuAction::ToggleGameSuspend => DaemonTrayAction::ToggleGameSuspend,
            TrayMenuAction::ReattachDesktop => DaemonTrayAction::ReattachDesktop,
            TrayMenuAction::Quit => DaemonTrayAction::Quit,
        }
    }

    pub fn run_event_loop<F>(mut handler: F) -> Result<(), PlatformError>
    where
        F: FnMut(DaemonEvent),
    {
        dozewall_platform_mac::runtime::run_event_loop(|ev| {
            let mapped = match ev {
                MacDesktopEvent::ShellRestarted => DaemonEvent::ShellRestarted,
                MacDesktopEvent::DisplayLayoutChanged => DaemonEvent::DisplayLayoutChanged,
                MacDesktopEvent::EnvironmentCheckTick => DaemonEvent::EnvironmentCheckTick,
                MacDesktopEvent::MediaEngineNotification => DaemonEvent::MediaEngineNotification,
                MacDesktopEvent::IpcCommandReceived => DaemonEvent::IpcCommandReceived,
                MacDesktopEvent::DiagnosticsTimer => DaemonEvent::DiagnosticsTimer,
                MacDesktopEvent::SystemThemeChanged => DaemonEvent::SystemThemeChanged,
                MacDesktopEvent::HotkeyPressed(act) => DaemonEvent::HotkeyPressed(act),
                MacDesktopEvent::TrayAction(a) => DaemonEvent::TrayAction(map_action(a)),
            };
            handler(mapped);
        })
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::*;
    use dozewall_platform_win::create_windows_backend;
    use dozewall_platform_win::desktop_host::{WinDesktopInjectionMode, WinDesktopLayerHost};
    use dozewall_platform_win::environment_probe::WinEnvironmentProbe;
    pub use dozewall_platform_win::desktop_icons::{
        is_desktop_icons_hidden, set_desktop_icons_hidden, set_double_click_toggle_enabled,
        shutdown_double_click_listener, sync_double_click_foreground_state,
    };
    pub use dozewall_platform_win::hotkeys::{sync_global_hotkeys, unregister_all_global_hotkeys};
    pub use dozewall_platform_win::ipc_pipe::{LocalIpcServer, send_ipc_command};
    use dozewall_platform_win::media_renderer::WinMediaRenderer;
    use dozewall_platform_win::runtime::{WinDesktopEvent, WinProcessGuard};
    pub use dozewall_platform_win::runtime::{
        SingleInstanceGuard, close_sibling_ui_windows, is_system_dark_mode, local_datetime_ymdhms,
        local_minutes_of_day, local_time_hms, query_process_memory_snapshot, request_quit,
        schedule_diagnostics_snapshot_ms, spawn_sibling_executable, try_attach_parent_console,
    };
    pub use dozewall_platform_win::system_wallpaper::WinSystemWallpaperSync as SystemWallpaperSync;
    use dozewall_platform_win::tray::{TrayMenuAction, WinSystemTray};
    pub use dozewall_platform_win::tray::{show_error_dialog, show_info_dialog};
    use dozewall_platform_win::tray_menu::{TrayMenuState, TrayStatusTone};
    use dozewall_platform_win::video_worker::{VIDEO_WORKER_CLI_FLAG, run_video_worker_process};

    pub type PlatformHost = WinDesktopLayerHost;
    pub type PlatformRenderer = WinMediaRenderer;
    pub type PlatformProbe = WinEnvironmentProbe;
    pub type ProcessGuard = WinProcessGuard;

    pub fn maybe_run_video_worker_from_args() -> Option<ExitCode> {
        if std::env::args().nth(1).as_deref() == Some(VIDEO_WORKER_CLI_FLAG) {
            return Some(match run_video_worker_process() {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            });
        }
        None
    }

    pub fn create_backend() -> (PlatformHost, PlatformRenderer, PlatformProbe) {
        create_windows_backend()
    }

    pub fn host_mode_label(host: &PlatformHost) -> &'static str {
        match host.detected_mode() {
            Some(WinDesktopInjectionMode::Win1124H2ProgmanChild) => {
                "Windows 11 24H2+ 分层子窗口模式 (Progman Child)"
            }
            Some(WinDesktopInjectionMode::LegacyTopLevelWorkerW) => {
                "传统顶层 WorkerW 模式 (Windows 10 / Windows 11 23H2)"
            }
            None => "待机监听模式",
        }
    }

    pub fn renderer_video_diagnostics(
        renderer: &PlatformRenderer,
        display_id: &DisplayId,
    ) -> Option<DaemonVideoDiagnostics> {
        renderer.video_diagnostics(display_id).map(|d| DaemonVideoDiagnostics {
            engine_label: d.engine_label,
            worker_pid: d.worker_pid,
            worker_private_working_set_bytes: d.worker_private_working_set_bytes,
            worker_working_set_bytes: d.worker_working_set_bytes,
            worker_private_commit_bytes: d.worker_private_commit_bytes,
            native_size: d.native_size,
            target_size: d.target_size,
            gpu_name: d.gpu_name,
            gpu_dedicated_capacity_bytes: d.gpu_dedicated_capacity_bytes,
            gpu_local_usage_bytes: d.gpu_local_usage_bytes,
            gpu_non_local_usage_bytes: d.gpu_non_local_usage_bytes,
        })
    }

    pub fn tray_mounted_note() -> &'static str {
        "已挂载到系统托盘（如未直接显示，请点任务栏右下角 ^ 展开查看）"
    }

    pub struct PlatformTray {
        inner: WinSystemTray,
    }

    impl PlatformTray {
        pub fn new(tooltip: &str, _state: &DaemonTrayState) -> Result<Self, PlatformError> {
            Ok(Self {
                inner: WinSystemTray::new(tooltip)?,
            })
        }

        pub fn update_tooltip(&self, tooltip: &str) {
            self.inner.update_tooltip(tooltip);
        }

        pub fn sync_state(&self, _state: &DaemonTrayState) {}

        pub fn reinstall(&mut self, tooltip: &str) -> Result<(), PlatformError> {
            self.inner.reinstall(tooltip)
        }

        pub fn show_context_menu(&self, state: &DaemonTrayState) -> Option<DaemonTrayAction> {
            let status_tone = if state.is_manual_paused
                || state.status_label.contains("休眠")
                || state.status_label.contains("暂停")
            {
                TrayStatusTone::Paused
            } else if state.status_label.contains("待机") {
                TrayStatusTone::Idle
            } else {
                TrayStatusTone::Active
            };
            let win_state = TrayMenuState {
                status_label: state.status_label.clone(),
                memory_badge: state.memory_badge.clone(),
                version_label: state.version_label.clone(),
                status_tone,
                is_manual_paused: state.is_manual_paused,
                pause_on_occluded: state.pause_on_occluded,
                release_on_game: state.release_on_game,
                desktop_icons_hidden: state.desktop_icons_hidden,
                theme: state.theme,
                accent: state.accent,
            };
            self.inner.show_context_menu(&win_state).map(|a| match a {
                TrayMenuAction::OpenManager => DaemonTrayAction::OpenManager,
                TrayMenuAction::TogglePause => DaemonTrayAction::TogglePause,
                TrayMenuAction::ShowDiagnostics => DaemonTrayAction::ShowDiagnostics,
                TrayMenuAction::ToggleOcclusionPause => DaemonTrayAction::ToggleOcclusionPause,
                TrayMenuAction::ToggleGameSuspend => DaemonTrayAction::ToggleGameSuspend,
                TrayMenuAction::ToggleDesktopIcons => DaemonTrayAction::ToggleDesktopIcons,
                TrayMenuAction::ReattachDesktop => DaemonTrayAction::ReattachDesktop,
                TrayMenuAction::Quit => DaemonTrayAction::Quit,
            })
        }
    }

    pub fn run_event_loop<F>(mut handler: F) -> Result<(), PlatformError>
    where
        F: FnMut(DaemonEvent),
    {
        dozewall_platform_win::runtime::run_event_loop(|ev| {
            let mapped = match ev {
                WinDesktopEvent::ShellRestarted => DaemonEvent::ShellRestarted,
                WinDesktopEvent::DisplayLayoutChanged => DaemonEvent::DisplayLayoutChanged,
                WinDesktopEvent::EnvironmentCheckTick => DaemonEvent::EnvironmentCheckTick,
                WinDesktopEvent::MediaEngineNotification => DaemonEvent::MediaEngineNotification,
                WinDesktopEvent::IpcCommandReceived => DaemonEvent::IpcCommandReceived,
                WinDesktopEvent::DiagnosticsTimer => DaemonEvent::DiagnosticsTimer,
                WinDesktopEvent::TrayDoubleClicked => DaemonEvent::TrayDoubleClicked,
                WinDesktopEvent::TrayContextMenuRequested => DaemonEvent::TrayContextMenuRequested,
                WinDesktopEvent::DesktopBlankDoubleClicked => {
                    DaemonEvent::DesktopBlankDoubleClicked
                }
                WinDesktopEvent::SystemThemeChanged => DaemonEvent::SystemThemeChanged,
                WinDesktopEvent::HotkeyPressed(act) => DaemonEvent::HotkeyPressed(act),
            };
            handler(mapped);
        })
    }
}

pub use imp::*;
