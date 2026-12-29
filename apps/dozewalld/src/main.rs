// MVP 4 正式版隐藏黑框控制台；若从 PowerShell/CMD 启动，通过 try_attach_parent_console() 仍可输出帮助与日志。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod daynight;
mod diagnostics;
mod platform;
mod playlist;

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use dozewall_core::config::{AccentColor, AppConfig, DesktopIconPreferences, ThemeMode};
use dozewall_core::coordinator::WallpaperCoordinator;
use dozewall_core::hotkeys::HotkeyAction;
use dozewall_core::ipc::{DaemonEventEntry, DaemonResponse, UiToDaemonCommand};
use dozewall_core::logging::{LogLevel, append_default_log, install_panic_log_hook};
use dozewall_core::model::{
    DisplayId, RenderState, ScaleMode, WallpaperAsset, WallpaperKind,
};
use dozewall_core::traits::{DesktopLayerHost, EnvironmentProbe, RendererEventKind};

use crate::daynight::DayNightController;
use crate::diagnostics::{
    MAX_RECENT_EVENTS, bytes_to_mb, collect_daemon_diagnostics, format_diagnostics_report,
    push_event, render_state_label, summarize_tray_state,
};
use crate::platform::{
    DaemonEvent, DaemonTrayAction, DaemonTrayState, LocalIpcServer, PlatformRenderer,
    PlatformTray, ProcessGuard, SingleInstanceGuard, SystemWallpaperSync,
    close_sibling_ui_windows, create_backend, host_mode_label, is_desktop_icons_hidden,
    is_system_dark_mode, local_minutes_of_day, maybe_run_video_worker_from_args,
    query_process_memory_snapshot, renderer_video_diagnostics, request_quit, run_event_loop,
    schedule_diagnostics_snapshot_ms, send_ipc_command, set_desktop_icons_hidden,
    set_double_click_toggle_enabled, show_error_dialog, show_info_dialog,
    shutdown_double_click_listener, spawn_sibling_executable, sync_double_click_foreground_state,
    sync_global_hotkeys, tray_mounted_note, try_attach_parent_console,
    unregister_all_global_hotkeys,
};
use crate::playlist::PlaylistController;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ForcedMediaType {
    Auto,
    Image,
    Video,
}

struct CliArgs {
    media_path: Option<PathBuf>,
    scale_mode: ScaleMode,
    volume_percent: u8,
    forced_type: ForcedMediaType,
    target_display_index: Option<u32>,
    restore_silent: bool,
    shutdown_running: bool,
    show_help: bool,
}

fn detect_wallpaper_kind(path: &Path, forced: ForcedMediaType, volume_percent: u8) -> WallpaperKind {
    match forced {
        ForcedMediaType::Image => WallpaperKind::StaticImage,
        ForcedMediaType::Video => WallpaperKind::Video { volume_percent },
        ForcedMediaType::Auto => {
            let is_video_ext = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| {
                    matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "wmv"
                    )
                });
            if is_video_ext {
                WallpaperKind::Video { volume_percent }
            } else {
                WallpaperKind::StaticImage
            }
        }
    }
}

fn parse_cli_args() -> Result<CliArgs, String> {
    let mut media_path: Option<PathBuf> = None;
    let mut scale_mode = ScaleMode::Fill;
    let mut volume_percent = 0u8;
    let mut forced_type = ForcedMediaType::Auto;
    let mut target_display_index: Option<u32> = None;
    let mut restore_silent = false;
    let mut shutdown_running = false;
    let mut show_help = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => show_help = true,
            "--restore" => restore_silent = true,
            "--shutdown" => shutdown_running = true,
            "--fill" => scale_mode = ScaleMode::Fill,
            "--fit" => scale_mode = ScaleMode::Fit,
            "--stretch" => scale_mode = ScaleMode::Stretch,
            "--video" => forced_type = ForcedMediaType::Video,
            "--image" => forced_type = ForcedMediaType::Image,
            "--volume" => {
                let raw = args
                    .next()
                    .ok_or_else(|| "--volume 参数后需要提供 0~100 的音量整数".to_string())?;
                let vol: u8 = raw
                    .parse()
                    .ok()
                    .filter(|&v| v <= 100)
                    .ok_or_else(|| format!("无效的音量百分比: {raw}（范围 0~100）"))?;
                volume_percent = vol;
            }
            "--display" => {
                let raw = args
                    .next()
                    .ok_or_else(|| "--display 参数后需要提供显示器展示编号（如 1）".to_string())?;
                let idx: u32 = raw
                    .parse()
                    .ok()
                    .filter(|&v| v > 0)
                    .ok_or_else(|| format!("无效的显示器展示编号: {raw}（编号从 1 开始）"))?;
                target_display_index = Some(idx);
            }
            other if other.starts_with('-') => {
                return Err(format!("未知的命令行选项: {other}"));
            }
            path_str => {
                if media_path.is_some() {
                    return Err("一次只能传入一个壁纸文件路径".to_string());
                }
                media_path = Some(PathBuf::from(path_str));
            }
        }
    }

    Ok(CliArgs {
        media_path,
        scale_mode,
        volume_percent,
        forced_type,
        target_display_index,
        restore_silent,
        shutdown_running,
        show_help,
    })
}

fn usage_text() -> &'static str {
    "DozeWall 轻量级壁纸守护程序 (双进程低占用 / 本地管道控制 / 零拷贝视频)\n\n\
用法:\n\
  1) 直接双击 dozewall-ui 打开管理中心（关闭窗口后管理进程自动退出，平时占用 0 MB）；\n\
  2) 或直接把图片/MP4 拖到 dozewalld 上，或在命令行执行：\n\
     dozewalld [<图片或视频路径>] [--restore] [--shutdown] [--fill|--fit|--stretch] [--volume 0~100] [--display 编号]\n\n\
常用选项:\n\
  --restore              静默恢复上次保存的各屏壁纸并驻留系统托盘（供开机自启使用）\n\
  --shutdown             优雅通知运行中的后台守护恢复原桌面与桌面图标并安全退出\n\
  --fill / --fit / --stretch   壁纸填充模式（默认铺满裁剪）\n\
  --volume <0~100>       视频音量百分比（默认 0 静音，启用极简 D3D11 零拷贝引擎）\n\
  --display <编号>       仅应用到指定屏幕编号（默认铺满全部在线屏幕）"
}

fn shutdown_running_daemon() -> ExitCode {
    if matches!(
        send_ipc_command(&UiToDaemonCommand::ShutdownDaemon, Duration::from_secs(2)),
        Ok(DaemonResponse::Ack)
    ) {
        for _ in 0..15 {
            std::thread::sleep(Duration::from_millis(100));
            if send_ipc_command(&UiToDaemonCommand::Ping, Duration::from_millis(250)).is_err() {
                break;
            }
        }
    }
    ExitCode::SUCCESS
}

fn persist_daemon_state(
    display_update: Option<(&DisplayId, Option<&WallpaperAsset>)>,
    policy_update: Option<dozewall_core::model::PowerPolicy>,
) {
    let mut cfg = AppConfig::load_default_or_fallback();
    if let Some((id, asset_opt)) = display_update {
        match asset_opt {
            Some(asset) => {
                cfg.displays.insert(id.clone(), asset.clone());
            }
            None => {
                cfg.displays.remove(id);
            }
        }
    }
    if let Some(policy) = policy_update {
        cfg.power_policy = policy;
    }
    if let Err(err) = cfg.save_default() {
        eprintln!("警告: 持久化配置文件失败: {err}");
    }
}

fn persist_desktop_icon_prefs(prefs: DesktopIconPreferences) {
    let mut cfg = AppConfig::load_default_or_fallback();
    cfg.desktop_icons = prefs;
    if let Err(err) = cfg.save_default() {
        eprintln!("警告: 持久化桌面图标偏好失败: {err}");
    }
}

fn persist_static_sys_wallpaper_sync(enabled: bool) {
    let mut cfg = AppConfig::load_default_or_fallback();
    cfg.sync_static_to_system_wallpaper = enabled;
    if let Err(err) = cfg.save_default() {
        eprintln!("警告: 持久化系统静态壁纸同步偏好失败: {err}");
    }
}

/// 按当前调度器中的各屏静态壁纸配置，幂等同步或还原 Windows 系统原生桌面壁纸。
fn reconcile_system_wallpapers<H, P>(
    coordinator: &mut WallpaperCoordinator<H, PlatformRenderer, P>,
    sys_wp_sync: &mut SystemWallpaperSync,
    enabled: bool,
    recent_events: &mut VecDeque<DaemonEventEntry>,
) -> Result<(), String>
where
    H: DesktopLayerHost,
    P: EnvironmentProbe,
{
    if !enabled {
        return match sys_wp_sync.restore_all() {
            Ok(true) => {
                push_event(recent_events, "blue", "已还原 Windows 系统原生桌面壁纸", "");
                Ok(())
            }
            Ok(false) => Ok(()),
            Err(err) => {
                push_event(
                    recent_events,
                    "amber",
                    format!("还原 Windows 系统原生壁纸未完成: {err}"),
                    "",
                );
                Err(err.to_string())
            }
        };
    }

    let DaemonResponse::Status { displays, .. } =
        coordinator.handle_command(UiToDaemonCommand::QueryStatus)
    else {
        return Ok(());
    };

    let mut first_err: Option<String> = None;
    for snap in displays {
        match &snap.desired_wallpaper {
            Some(asset) if matches!(asset.kind, WallpaperKind::StaticImage) => {
                match sys_wp_sync.sync_static_wallpaper(&snap.display, &asset.path, asset.scale_mode)
                {
                    Ok(true) => {
                        push_event(
                            recent_events,
                            "blue",
                            format!(
                                "已同步静态壁纸至 Windows 系统桌面（屏幕 #{}）",
                                snap.display.display_index
                            ),
                            "退出自动还原",
                        );
                    }
                    Ok(false) => {}
                    Err(err) => {
                        push_event(
                            recent_events,
                            "amber",
                            format!("同步静态壁纸至系统桌面未生效: {err}"),
                            "",
                        );
                        if first_err.is_none() {
                            first_err = Some(err.to_string());
                        }
                    }
                }
            }
            _ => {
                if sys_wp_sync.is_display_synced(&snap.display.id)
                    && let Err(err) = sys_wp_sync.restore_display(&snap.display.id)
                {
                    push_event(
                        recent_events,
                        "amber",
                        format!(
                            "还原屏幕 #{} 系统原生壁纸失败: {err}",
                            snap.display.display_index
                        ),
                        "",
                    );
                }
            }
        }
    }

    match first_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

fn toggle_desktop_icons(
    source_label: &str,
    prefs: &mut DesktopIconPreferences,
    hidden_by_dozewall: &mut bool,
    recent_events: &mut VecDeque<DaemonEventEntry>,
) {
    let currently_hidden = is_desktop_icons_hidden().unwrap_or(prefs.hide_desktop_icons);
    let next_hidden = !currently_hidden;
    match set_desktop_icons_hidden(next_hidden) {
        Ok(changed) => {
            if next_hidden {
                if changed {
                    *hidden_by_dozewall = true;
                }
            } else {
                *hidden_by_dozewall = false;
            }
            prefs.hide_desktop_icons = next_hidden;
            persist_desktop_icon_prefs(*prefs);
            push_event(
                recent_events,
                "blue",
                format!(
                    "已通过{source_label}{}",
                    if next_hidden {
                        "隐藏桌面图标"
                    } else {
                        "恢复显示桌面图标"
                    }
                ),
                "",
            );
        }
        Err(err) => {
            push_event(
                recent_events,
                "red",
                format!("通过{source_label}切换桌面图标失败: {err}"),
                "",
            );
        }
    }
}

fn build_tray_state<H, P>(
    coord: &WallpaperCoordinator<H, PlatformRenderer, P>,
    last_tray_tip: &str,
    ui_theme: ThemeMode,
    ui_accent: AccentColor,
    fallback_icons_hidden: bool,
) -> DaemonTrayState
where
    H: DesktopLayerHost,
    P: EnvironmentProbe,
{
    let status_header = if last_tray_tip.is_empty() {
        "运行中".to_string()
    } else {
        last_tray_tip
            .strip_prefix("DozeWall - ")
            .unwrap_or(last_tray_tip)
            .to_string()
    };
    let policy = coord.power_policy();
    let memory_badge = query_process_memory_snapshot()
        .and_then(|m| m.private_working_set_bytes)
        .map(|b| format!("{:.1} MB", bytes_to_mb(b)))
        .unwrap_or_default();
    DaemonTrayState {
        status_label: status_header,
        memory_badge,
        version_label: format!("v{}", env!("CARGO_PKG_VERSION")),
        is_manual_paused: coord.is_manual_paused(),
        pause_on_occluded: policy.pause_when_occluded,
        release_on_game: policy.release_vram_on_fullscreen_game,
        desktop_icons_hidden: is_desktop_icons_hidden().unwrap_or(fallback_icons_hidden),
        theme: ui_theme,
        accent: ui_accent,
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_state_transitions<H, P>(
    coord: &mut WallpaperCoordinator<H, PlatformRenderer, P>,
    tray_opt: &mut Option<PlatformTray>,
    logs: &mut VecDeque<DaemonEventEntry>,
    last_states: &mut HashMap<DisplayId, RenderState>,
    last_tray_tip: &mut String,
    ui_theme: ThemeMode,
    ui_accent: AccentColor,
    desktop_icons_hidden_pref: bool,
) where
    H: DesktopLayerHost,
    P: EnvironmentProbe,
{
    let manual_paused = coord.is_manual_paused();
    if let DaemonResponse::Status { displays, .. } =
        coord.handle_command(UiToDaemonCommand::QueryStatus)
    {
        for snap in &displays {
            if snap.desired_wallpaper.is_none() {
                continue;
            }
            let id = snap.display.id.clone();
            let next_state = snap.target_state;
            let prev_state = last_states.insert(id, next_state);
            if prev_state != Some(next_state) {
                let (tone, metric) = match next_state {
                    RenderState::Playing => ("green", "硬解播放中".to_string()),
                    RenderState::PausedKeepFrame => ("amber", "解码 0%".to_string()),
                    RenderState::SuspendedZeroVram => {
                        let pws = query_process_memory_snapshot()
                            .and_then(|m| m.private_working_set_bytes)
                            .map(|b| format!("主进程 {:.1} MB · 显存 0.0 MB", bytes_to_mb(b)))
                            .unwrap_or_else(|| "显存 0.0 MB".to_string());
                        ("blue", pws)
                    }
                };
                let desc = match prev_state {
                    Some(prev) => format!(
                        "屏幕 #{} ({}): {} -> {}",
                        snap.display.display_index,
                        snap.display.name,
                        render_state_label(prev, manual_paused),
                        render_state_label(next_state, manual_paused),
                    ),
                    None => format!(
                        "屏幕 #{} ({}): {}",
                        snap.display.display_index,
                        snap.display.name,
                        render_state_label(next_state, manual_paused),
                    ),
                };
                push_event(logs, tone, desc, metric);
            }
        }

        let new_tip = summarize_tray_state(&displays, manual_paused);
        if new_tip != *last_tray_tip {
            if let Some(t) = tray_opt.as_ref() {
                t.update_tooltip(&new_tip);
            }
            *last_tray_tip = new_tip;
        }
        if let Some(t) = tray_opt.as_ref() {
            let menu_state = build_tray_state(
                coord,
                last_tray_tip,
                ui_theme,
                ui_accent,
                desktop_icons_hidden_pref,
            );
            t.sync_state(&menu_state);
        }
    }
}

/// 当已有 `dozewalld` 常驻后台时，把命令行参数通过本地管道转发给运行中的守护实例。
fn forward_to_running_daemon(cli: &CliArgs) -> ExitCode {
    if let Some(media_path) = &cli.media_path {
        let kind = detect_wallpaper_kind(media_path, cli.forced_type, cli.volume_percent);
        let asset = WallpaperAsset {
            path: media_path.clone(),
            kind,
            scale_mode: cli.scale_mode,
        };
        let status = match send_ipc_command(&UiToDaemonCommand::QueryStatus, Duration::from_secs(3))
        {
            Ok(DaemonResponse::Status { displays, .. }) => displays,
            Ok(DaemonResponse::Error { reason }) => {
                eprintln!("查询已运行后台显示器失败: {reason}");
                return ExitCode::FAILURE;
            }
            Err(err) => {
                eprintln!("连接已运行后台守护失败: {err}");
                return ExitCode::FAILURE;
            }
            _ => Vec::new(),
        };

        let targets: Vec<DisplayId> = if let Some(idx) = cli.target_display_index {
            status
                .into_iter()
                .filter(|d| d.display.display_index == idx)
                .map(|d| d.display.id)
                .collect()
        } else {
            status.into_iter().map(|d| d.display.id).collect()
        };

        let mut ok_count = 0usize;
        for id in targets {
            if matches!(
                send_ipc_command(
                    &UiToDaemonCommand::SetWallpaper {
                        display_id: id,
                        asset: asset.clone(),
                    },
                    Duration::from_secs(5),
                ),
                Ok(DaemonResponse::Ack)
            ) {
                ok_count += 1;
            }
        }
        return if ok_count > 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    if !cli.restore_silent {
        let _ = spawn_sibling_executable("dozewall-ui", &[]);
    }
    ExitCode::SUCCESS
}

fn open_manager_ui(logs: &mut VecDeque<DaemonEventEntry>) {
    match spawn_sibling_executable("dozewall-ui", &[]) {
        Ok(()) => push_event(logs, "blue", "已按需拉起管理中心 (dozewall-ui)", ""),
        Err(err) => {
            push_event(logs, "red", format!("启动管理中心失败: {err}"), "");
            show_error_dialog(
                "未找到 DozeWall 管理中心",
                &format!("无法启动配套的 dozewall-ui：{err}\n请确认它与 dozewalld 位于同一目录。"),
            );
        }
    }
}

fn apply_daynight_if_needed<H, P>(
    coordinator: &mut WallpaperCoordinator<H, PlatformRenderer, P>,
    daynight_ctrl: &mut DayNightController,
    sys_wp_sync: &mut SystemWallpaperSync,
    sync_static_sys_wp: bool,
    recent_events: &mut VecDeque<DaemonEventEntry>,
) -> bool
where
    H: DesktopLayerHost,
    P: EnvironmentProbe,
{
    let DaemonResponse::Status { displays, .. } =
        coordinator.handle_command(UiToDaemonCommand::QueryStatus)
    else {
        return false;
    };
    let Some(target) = displays
        .iter()
        .find(|d| d.display.is_primary && d.target_state != RenderState::SuspendedZeroVram)
        .or_else(|| {
            displays
                .iter()
                .find(|d| d.target_state != RenderState::SuspendedZeroVram)
        })
    else {
        return false;
    };

    let Some((phase, title, next_asset)) = daynight_ctrl.poll_switch(
        is_system_dark_mode(),
        local_minutes_of_day(),
        target.desired_wallpaper.as_ref(),
    ) else {
        return false;
    };

    let target_id = target.display.id.clone();
    if matches!(next_asset.kind, WallpaperKind::Video { .. })
        && sys_wp_sync.is_display_synced(&target_id)
    {
        let _ = sys_wp_sync.restore_display(&target_id);
    }
    if matches!(
        coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: target_id.clone(),
            asset: next_asset.clone(),
        }),
        DaemonResponse::Ack
    ) {
        persist_daemon_state(Some((&target_id, Some(&next_asset))), None);
        push_event(
            recent_events,
            "blue",
            format!("日夜切换（{}）-> {title}", phase.label()),
            format!("屏幕 #{}", target.display.display_index),
        );
        let _ = reconcile_system_wallpapers(
            coordinator,
            sys_wp_sync,
            sync_static_sys_wp,
            recent_events,
        );
        return true;
    }
    false
}

fn trigger_next_wallpaper_now<H, P>(
    source_label: &str,
    coordinator: &mut WallpaperCoordinator<H, PlatformRenderer, P>,
    playlist_ctrl: &mut PlaylistController,
    sys_wp_sync: &mut SystemWallpaperSync,
    sync_static_sys_wp: bool,
    recent_events: &mut VecDeque<DaemonEventEntry>,
) where
    H: DesktopLayerHost,
    P: EnvironmentProbe,
{
    let DaemonResponse::Status { displays, .. } =
        coordinator.handle_command(UiToDaemonCommand::QueryStatus)
    else {
        return;
    };
    let Some(target) = displays
        .iter()
        .find(|d| d.display.is_primary)
        .or_else(|| displays.first())
    else {
        return;
    };

    let cur_path = target.desired_wallpaper.as_ref().map(|w| &w.path);
    let Some((title, next_asset)) = playlist_ctrl.pick_next_now(cur_path) else {
        push_event(
            recent_events,
            "amber",
            format!("{source_label}切换下一张失败：本地壁纸库为空"),
            "",
        );
        return;
    };

    let target_id = target.display.id.clone();
    if matches!(next_asset.kind, WallpaperKind::Video { .. })
        && sys_wp_sync.is_display_synced(&target_id)
    {
        let _ = sys_wp_sync.restore_display(&target_id);
    }
    if matches!(
        coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: target_id.clone(),
            asset: next_asset.clone(),
        }),
        DaemonResponse::Ack
    ) {
        persist_daemon_state(Some((&target_id, Some(&next_asset))), None);
        push_event(
            recent_events,
            "blue",
            format!("已通过{source_label}切换壁纸 -> {title}"),
            format!("屏幕 #{}", target.display.display_index),
        );
        let _ = reconcile_system_wallpapers(
            coordinator,
            sys_wp_sync,
            sync_static_sys_wp,
            recent_events,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_tray_action<H, P>(
    action: DaemonTrayAction,
    coordinator: &mut WallpaperCoordinator<H, PlatformRenderer, P>,
    tray: &mut Option<PlatformTray>,
    recent_events: &mut VecDeque<DaemonEventEntry>,
    last_states: &mut HashMap<DisplayId, RenderState>,
    last_tray_tip: &mut String,
    mode_label: &str,
    tray_status_note: &str,
    hotkey_errors: &[String],
    ui_theme: ThemeMode,
    ui_accent: AccentColor,
    desktop_icon_prefs: &mut DesktopIconPreferences,
    hidden_by_dozewall: &mut bool,
) where
    H: DesktopLayerHost,
    P: EnvironmentProbe,
{
    match action {
        DaemonTrayAction::OpenManager => {
            open_manager_ui(recent_events);
        }
        DaemonTrayAction::TogglePause => {
            let next_pause = !coordinator.is_manual_paused();
            let _ = coordinator.handle_command(UiToDaemonCommand::SetManualPause(next_pause));
            push_event(
                recent_events,
                if next_pause { "amber" } else { "green" },
                if next_pause {
                    "已通过托盘菜单手动暂停壁纸"
                } else {
                    "已通过托盘菜单恢复壁纸播放"
                },
                if next_pause { "解码 0%" } else { "" },
            );
            sync_state_transitions(
                coordinator,
                tray,
                recent_events,
                last_states,
                last_tray_tip,
                ui_theme,
                ui_accent,
                desktop_icon_prefs.hide_desktop_icons,
            );
        }
        DaemonTrayAction::ShowDiagnostics => {
            let diag = collect_daemon_diagnostics(
                coordinator,
                mode_label,
                tray.is_some(),
                tray_status_note,
                hotkey_errors,
                recent_events,
            );
            let report = format_diagnostics_report(&diag);
            show_info_dialog("DozeWall 诊断与运行日志", &report);
        }
        DaemonTrayAction::ToggleOcclusionPause => {
            let mut next_policy = coordinator.power_policy();
            next_policy.pause_when_occluded = !next_policy.pause_when_occluded;
            let _ = coordinator.handle_command(UiToDaemonCommand::UpdatePowerPolicy(next_policy));
            persist_daemon_state(None, Some(next_policy));
            sync_state_transitions(
                coordinator,
                tray,
                recent_events,
                last_states,
                last_tray_tip,
                ui_theme,
                ui_accent,
                desktop_icon_prefs.hide_desktop_icons,
            );
        }
        DaemonTrayAction::ToggleGameSuspend => {
            let mut next_policy = coordinator.power_policy();
            next_policy.release_vram_on_fullscreen_game =
                !next_policy.release_vram_on_fullscreen_game;
            let _ = coordinator.handle_command(UiToDaemonCommand::UpdatePowerPolicy(next_policy));
            persist_daemon_state(None, Some(next_policy));
            sync_state_transitions(
                coordinator,
                tray,
                recent_events,
                last_states,
                last_tray_tip,
                ui_theme,
                ui_accent,
                desktop_icon_prefs.hide_desktop_icons,
            );
        }
        DaemonTrayAction::ToggleDesktopIcons => {
            toggle_desktop_icons(
                "托盘菜单",
                desktop_icon_prefs,
                hidden_by_dozewall,
                recent_events,
            );
            sync_state_transitions(
                coordinator,
                tray,
                recent_events,
                last_states,
                last_tray_tip,
                ui_theme,
                ui_accent,
                desktop_icon_prefs.hide_desktop_icons,
            );
        }
        DaemonTrayAction::ReattachDesktop => {
            push_event(recent_events, "blue", "手动触发重新校准桌面壁纸层", "");
            let _ = coordinator.on_shell_restarted();
            sync_state_transitions(
                coordinator,
                tray,
                recent_events,
                last_states,
                last_tray_tip,
                ui_theme,
                ui_accent,
                desktop_icon_prefs.hide_desktop_icons,
            );
        }
        DaemonTrayAction::Quit => {
            close_sibling_ui_windows();
            request_quit();
        }
    }
}

fn main() -> ExitCode {
    install_panic_log_hook("dozewalld");

    // 内部独立视频解码工作子进程入口（Windows 退出即 100% 归还显卡驱动内存与显存）
    if let Some(code) = maybe_run_video_worker_from_args() {
        return code;
    }

    try_attach_parent_console();

    let cli = match parse_cli_args() {
        Ok(cli) => cli,
        Err(err) => {
            let msg = format!("参数错误: {err}\n\n{}", usage_text());
            eprintln!("{msg}");
            show_error_dialog("DozeWall 参数错误", &msg);
            return ExitCode::FAILURE;
        }
    };

    if cli.show_help {
        println!("{}", usage_text());
        return ExitCode::SUCCESS;
    }

    if cli.shutdown_running {
        return shutdown_running_daemon();
    }

    // 单实例检查：若后台守护已运行，直接转发指令或唤起管理窗口，绝不重复驻留
    let _single_instance = match SingleInstanceGuard::try_acquire() {
        Ok(Some(guard)) => guard,
        Ok(None) => return forward_to_running_daemon(&cli),
        Err(err) => {
            eprintln!("警告: 单实例检查异常，继续启动: {err}");
            return ExitCode::FAILURE;
        }
    };

    let _process_guard = match ProcessGuard::init() {
        Ok(guard) => guard,
        Err(err) => {
            let msg = format!("初始化系统环境失败: {err}");
            eprintln!("{msg}");
            show_error_dialog("DozeWall 初始化失败", &msg);
            return ExitCode::FAILURE;
        }
    };

    let initial_config = AppConfig::load_default_or_fallback();
    let (host, renderer, probe) = create_backend();
    let mut coordinator =
        WallpaperCoordinator::new(host, renderer, probe, initial_config.power_policy);
    let mut playlist_ctrl = PlaylistController::from_config(&initial_config);
    let mut daynight_ctrl = DayNightController::from_config(&initial_config);

    let displays = match coordinator.handle_command(UiToDaemonCommand::QueryStatus) {
        DaemonResponse::Status { displays, .. } => displays,
        DaemonResponse::Error { reason } => {
            let msg = format!("查询显示器状态失败: {reason}");
            eprintln!("{msg}");
            show_error_dialog("DozeWall 显示器检测失败", &msg);
            return ExitCode::FAILURE;
        }
        _ => Vec::new(),
    };

    let mut recent_events: VecDeque<DaemonEventEntry> = VecDeque::with_capacity(MAX_RECENT_EVENTS);
    let mut applied_any = false;

    if let Some(media_path) = cli.media_path {
        let target_ids: Vec<(u32, DisplayId)> = if let Some(only_idx) = cli.target_display_index {
            let Some(matched) = displays
                .iter()
                .find(|s| s.display.display_index == only_idx)
            else {
                let msg = format!("未找到展示编号为 #{only_idx} 的在线显示器");
                eprintln!("{msg}");
                show_error_dialog("DozeWall 屏幕编号无效", &msg);
                return ExitCode::FAILURE;
            };
            vec![(only_idx, matched.display.id.clone())]
        } else {
            displays
                .iter()
                .map(|s| (s.display.display_index, s.display.id.clone()))
                .collect()
        };

        let kind = detect_wallpaper_kind(&media_path, cli.forced_type, cli.volume_percent);
        let asset = WallpaperAsset {
            path: media_path,
            kind,
            scale_mode: cli.scale_mode,
        };

        let mut last_err: Option<String> = None;
        for (idx, id) in target_ids {
            match coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
                display_id: id.clone(),
                asset: asset.clone(),
            }) {
                DaemonResponse::Ack => {
                    applied_any = true;
                    persist_daemon_state(Some((&id, Some(&asset))), None);
                }
                DaemonResponse::Error { reason } => {
                    last_err = Some(format!("屏幕 #{idx} ({id}) 提交壁纸失败: {reason}"));
                }
                _ => {}
            }
        }

        if !applied_any {
            let msg = last_err.unwrap_or_else(|| "壁纸加载失败，已取消启动。".to_string());
            eprintln!("{msg}");
            let _ = coordinator.handle_command(UiToDaemonCommand::ShutdownDaemon);
            show_error_dialog("DozeWall 壁纸加载失败", &msg);
            return ExitCode::FAILURE;
        }
    } else {
        // 恢复上次配置文件中保存的各物理屏幕壁纸（文件已被删除时静默跳过，不阻塞后台待命）
        for snap in &displays {
            if let Some(saved_asset) = initial_config.displays.get(&snap.display.id)
                && saved_asset.path.exists()
                && matches!(
                    coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
                        display_id: snap.display.id.clone(),
                        asset: saved_asset.clone(),
                    }),
                    DaemonResponse::Ack
                )
            {
                applied_any = true;
            }
        }
    }

    let mode_label = host_mode_label(coordinator.host());

    let ipc_server = match LocalIpcServer::start_default() {
        Ok(srv) => Some(srv),
        Err(err) => {
            eprintln!("警告: 启动本地进程通信服务失败（管理界面将无法热连接）: {err}");
            None
        }
    };

    let pws_label = query_process_memory_snapshot()
        .and_then(|m| m.private_working_set_bytes)
        .map(|b| format!("主进程 {:.1} MB", bytes_to_mb(b)))
        .unwrap_or_default();
    push_event(
        &mut recent_events,
        "green",
        format!(
            "后台守护已就绪（{mode_label}，{}）",
            if applied_any {
                "已恢复壁纸"
            } else {
                "待命等待管理界面分配"
            }
        ),
        pws_label,
    );

    let mut ui_theme = initial_config.ui.theme;
    let mut ui_accent = initial_config.ui.accent;
    let mut desktop_icon_prefs = initial_config.desktop_icons;
    let mut sync_static_sys_wp = initial_config.sync_static_to_system_wallpaper;
    let mut sys_wp_sync = SystemWallpaperSync::new();
    let mut hidden_by_dozewall = false;
    let mut hotkey_errors = sync_global_hotkeys(&initial_config.extensions);
    if initial_config.extensions.hotkeys_enabled {
        if hotkey_errors.is_empty() {
            push_event(
                &mut recent_events,
                "blue",
                "已注册系统托管全局快捷键（零钩子、免隐私权限）",
                "0% CPU",
            );
        } else {
            push_event(
                &mut recent_events,
                "amber",
                format!("部分全局快捷键存在冲突：{}", hotkey_errors.join("；")),
                "",
            );
        }
    }
    if apply_daynight_if_needed(
        &mut coordinator,
        &mut daynight_ctrl,
        &mut sys_wp_sync,
        sync_static_sys_wp,
        &mut recent_events,
    ) {
        applied_any = true;
    }
    if sync_static_sys_wp {
        let _ = reconcile_system_wallpapers(
            &mut coordinator,
            &mut sys_wp_sync,
            sync_static_sys_wp,
            &mut recent_events,
        );
    }

    // 启动时按 Windows 本机偏好应用桌面图标显隐与按需双击检测（macOS 下为无副作用空操作）
    if desktop_icon_prefs.hide_desktop_icons {
        match set_desktop_icons_hidden(true) {
            Ok(changed) => {
                if changed {
                    hidden_by_dozewall = true;
                    push_event(&mut recent_events, "blue", "已按本机偏好隐藏桌面图标", "");
                }
            }
            Err(err) => {
                push_event(
                    &mut recent_events,
                    "amber",
                    format!("启动时隐藏桌面图标未生效: {err}"),
                    "",
                );
            }
        }
    }
    if desktop_icon_prefs.double_click_toggle {
        match set_double_click_toggle_enabled(true) {
            Ok(()) => push_event(
                &mut recent_events,
                "blue",
                "已启用双击桌面空白处切换图标（仅桌面激活时监听）",
                "非桌面 0%",
            ),
            Err(err) => push_event(
                &mut recent_events,
                "amber",
                format!("启用双击桌面切换失败: {err}"),
                "",
            ),
        }
    }

    let initial_tray_state = build_tray_state(
        &coordinator,
        "",
        ui_theme,
        ui_accent,
        desktop_icon_prefs.hide_desktop_icons,
    );
    let (mut tray, mut tray_status_note) = if initial_config.ui.show_tray_icon {
        match PlatformTray::new("DozeWall - 正在运行", &initial_tray_state) {
            Ok(t) => (Some(t), tray_mounted_note().to_string()),
            Err(err) => {
                eprintln!("警告: 注册系统托盘/菜单栏图标失败: {err}");
                push_event(&mut recent_events, "red", format!("系统托盘图标注册失败: {err}"), "");
                (None, err.to_string())
            }
        }
    } else {
        (None, "已在设置中隐藏系统托盘图标".to_string())
    };

    // 非静默自启且当前尚未配置任何壁纸时，自动弹出按需管理界面引导用户挑选壁纸
    if !cli.restore_silent && !applied_any {
        let _ = spawn_sibling_executable("dozewall-ui", &[]);
    }

    let mut last_states: HashMap<DisplayId, RenderState> = HashMap::new();
    let mut last_tray_tip = String::new();
    sync_state_transitions(
        &mut coordinator,
        &mut tray,
        &mut recent_events,
        &mut last_states,
        &mut last_tray_tip,
        ui_theme,
        ui_accent,
        desktop_icon_prefs.hide_desktop_icons,
    );

    let loop_res = run_event_loop(|event| match event {
        DaemonEvent::ShellRestarted => {
            push_event(&mut recent_events, "amber", "检测到桌面环境重启，正在恢复壁纸层与托盘", "");
            if let Err(err) = coordinator.on_shell_restarted() {
                push_event(&mut recent_events, "red", format!("桌面恢复部分失败: {err}"), "");
            }
            if desktop_icon_prefs.hide_desktop_icons && hidden_by_dozewall {
                let _ = set_desktop_icons_hidden(true);
            }
            if desktop_icon_prefs.double_click_toggle {
                sync_double_click_foreground_state();
            }
            if let Some(t) = tray.as_mut() {
                let tip = if last_tray_tip.is_empty() {
                    "DozeWall - 运行中"
                } else {
                    &last_tray_tip
                };
                let _ = t.reinstall(tip);
            }
            sync_state_transitions(
                &mut coordinator,
                &mut tray,
                &mut recent_events,
                &mut last_states,
                &mut last_tray_tip,
                ui_theme,
                ui_accent,
                desktop_icon_prefs.hide_desktop_icons,
            );
        }
        DaemonEvent::DisplayLayoutChanged => {
            push_event(&mut recent_events, "blue", "检测到显示器布局或分辨率变化，重新对齐", "");
            if let Err(err) = coordinator.on_display_layout_changed() {
                push_event(&mut recent_events, "red", format!("布局对齐部分失败: {err}"), "");
            }
            let _ = reconcile_system_wallpapers(
                &mut coordinator,
                &mut sys_wp_sync,
                sync_static_sys_wp,
                &mut recent_events,
            );
            sync_state_transitions(
                &mut coordinator,
                &mut tray,
                &mut recent_events,
                &mut last_states,
                &mut last_tray_tip,
                ui_theme,
                ui_accent,
                desktop_icon_prefs.hide_desktop_icons,
            );
        }
        DaemonEvent::EnvironmentCheckTick => {
            let _ = coordinator.refresh_environment_states();

            // 按需启用的「日夜 / 深浅色自动切换」扩展（处理定时时段跨越或游戏/锁屏唤醒对齐）
            let _ = apply_daynight_if_needed(
                &mut coordinator,
                &mut daynight_ctrl,
                &mut sys_wp_sync,
                sync_static_sys_wp,
                &mut recent_events,
            );

            // 按需启用的「定时轮播」扩展：仅在桌面未休眠且未暂停时按周期轮换
            if !coordinator.is_manual_paused()
                && let DaemonResponse::Status { displays, .. } =
                    coordinator.handle_command(UiToDaemonCommand::QueryStatus)
                && let Some(primary) = displays.iter().find(|d| {
                    d.target_state != RenderState::SuspendedZeroVram
                        && d.desired_wallpaper.is_some()
                })
            {
                let cur_path = primary.desired_wallpaper.as_ref().map(|w| &w.path);
                if let Some((title, next_asset)) = playlist_ctrl.poll_next(cur_path) {
                    let target_id = primary.display.id.clone();
                    if matches!(next_asset.kind, WallpaperKind::Video { .. })
                        && sys_wp_sync.is_display_synced(&target_id)
                    {
                        let _ = sys_wp_sync.restore_display(&target_id);
                    }
                    if matches!(
                        coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
                            display_id: target_id.clone(),
                            asset: next_asset.clone(),
                        }),
                        DaemonResponse::Ack
                    ) {
                        persist_daemon_state(Some((&target_id, Some(&next_asset))), None);
                        push_event(
                            &mut recent_events,
                            "blue",
                            format!("定时轮播切换 -> {title}"),
                            format!("屏幕 #{}", primary.display.display_index),
                        );
                        let _ = reconcile_system_wallpapers(
                            &mut coordinator,
                            &mut sys_wp_sync,
                            sync_static_sys_wp,
                            &mut recent_events,
                        );
                    }
                }
            }

            sync_state_transitions(
                &mut coordinator,
                &mut tray,
                &mut recent_events,
                &mut last_states,
                &mut last_tray_tip,
                ui_theme,
                ui_accent,
                desktop_icon_prefs.hide_desktop_icons,
            );
        }
        DaemonEvent::MediaEngineNotification => {
            let events = coordinator.renderer_mut().drain_async_events();
            for ev in events {
                match &ev.kind {
                    RendererEventKind::Ready => {
                        let engine_badge =
                            renderer_video_diagnostics(coordinator.renderer(), &ev.display_id)
                                .map(|d| summarize_engine_badge(&d.engine_label))
                                .unwrap_or_else(|| "硬件解码".to_string());
                        push_event(
                            &mut recent_events,
                            "green",
                            format!("视频引擎就绪并上屏 [{}]", ev.display_id),
                            engine_badge,
                        );
                        schedule_diagnostics_snapshot_ms(3000);
                    }
                    RendererEventKind::Notice { message } => {
                        push_event(
                            &mut recent_events,
                            "amber",
                            format!("视频引擎回退提示 [{}]: {message}", ev.display_id),
                            "自动回退",
                        );
                    }
                    RendererEventKind::Failed { reason } => {
                        push_event(
                            &mut recent_events,
                            "red",
                            format!("视频加载或播放失败: {reason}"),
                            "",
                        );
                    }
                }
                coordinator.handle_renderer_event(ev);
            }
            sync_state_transitions(
                &mut coordinator,
                &mut tray,
                &mut recent_events,
                &mut last_states,
                &mut last_tray_tip,
                ui_theme,
                ui_accent,
                desktop_icon_prefs.hide_desktop_icons,
            );
        }
        DaemonEvent::IpcCommandReceived => {
            let pending = ipc_server
                .as_ref()
                .map(LocalIpcServer::drain_pending)
                .unwrap_or_default();
            for req in pending {
                match &req.command {
                    UiToDaemonCommand::QueryDiagnostics => {
                        let diag = collect_daemon_diagnostics(
                            &mut coordinator,
                            mode_label,
                            tray.is_some(),
                            &tray_status_note,
                            &hotkey_errors,
                            &recent_events,
                        );
                        req.respond(DaemonResponse::Diagnostics(diag));
                    }
                    UiToDaemonCommand::SetWallpaper { display_id, asset } => {
                        let id_clone = display_id.clone();
                        let asset_clone = asset.clone();
                        if matches!(asset_clone.kind, WallpaperKind::Video { .. })
                            && sys_wp_sync.is_display_synced(&id_clone)
                        {
                            let _ = sys_wp_sync.restore_display(&id_clone);
                        }
                        let resp = coordinator.handle_command(req.command.clone());
                        if resp == DaemonResponse::Ack {
                            persist_daemon_state(Some((&id_clone, Some(&asset_clone))), None);
                            let name = asset_clone
                                .path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("新壁纸");
                            push_event(
                                &mut recent_events,
                                "blue",
                                format!("热切换壁纸 -> {name}"),
                                "",
                            );
                            let _ = reconcile_system_wallpapers(
                                &mut coordinator,
                                &mut sys_wp_sync,
                                sync_static_sys_wp,
                                &mut recent_events,
                            );
                        }
                        req.respond(resp);
                    }
                    UiToDaemonCommand::ClearWallpaper { display_id } => {
                        let id_clone = display_id.clone();
                        let resp = coordinator.handle_command(req.command.clone());
                        if resp == DaemonResponse::Ack {
                            persist_daemon_state(Some((&id_clone, None)), None);
                            last_states.remove(&id_clone);
                            let _ = sys_wp_sync.restore_display(&id_clone);
                            push_event(&mut recent_events, "amber", "已恢复该屏系统默认壁纸", "已释放");
                        }
                        req.respond(resp);
                    }
                    UiToDaemonCommand::UpdatePowerPolicy(new_policy) => {
                        let policy_copy = *new_policy;
                        let resp = coordinator.handle_command(req.command.clone());
                        if resp == DaemonResponse::Ack {
                            persist_daemon_state(None, Some(policy_copy));
                            push_event(&mut recent_events, "blue", "省电与游戏规则已实时更新", "");
                        }
                        req.respond(resp);
                    }
                    UiToDaemonCommand::UpdateDesktopIconPreferences(new_prefs) => {
                        let next_prefs = *new_prefs;
                        let prev_prefs = desktop_icon_prefs;
                        match set_desktop_icons_hidden(next_prefs.hide_desktop_icons) {
                            Ok(changed) => {
                                if next_prefs.hide_desktop_icons {
                                    if changed {
                                        hidden_by_dozewall = true;
                                    }
                                } else {
                                    hidden_by_dozewall = false;
                                }
                            }
                            Err(err) => {
                                req.respond(DaemonResponse::Error {
                                    reason: err.to_string(),
                                });
                                continue;
                            }
                        }

                        if let Err(err) =
                            set_double_click_toggle_enabled(next_prefs.double_click_toggle)
                        {
                            req.respond(DaemonResponse::Error {
                                reason: err.to_string(),
                            });
                            continue;
                        }

                        desktop_icon_prefs = next_prefs;
                        persist_desktop_icon_prefs(next_prefs);

                        if prev_prefs.hide_desktop_icons != next_prefs.hide_desktop_icons {
                            push_event(
                                &mut recent_events,
                                "blue",
                                if next_prefs.hide_desktop_icons {
                                    "已隐藏 Windows 桌面图标"
                                } else {
                                    "已恢复显示 Windows 桌面图标"
                                },
                                "",
                            );
                        }
                        if prev_prefs.double_click_toggle != next_prefs.double_click_toggle {
                            push_event(
                                &mut recent_events,
                                "blue",
                                if next_prefs.double_click_toggle {
                                    "已开启双击桌面空白处切换图标"
                                } else {
                                    "已关闭双击桌面空白处切换图标"
                                },
                                if next_prefs.double_click_toggle {
                                    "非桌面 0%"
                                } else {
                                    "监听已卸载"
                                },
                            );
                        }
                        req.respond(DaemonResponse::Ack);
                    }
                    UiToDaemonCommand::SetStaticSystemWallpaperSync(next_enabled) => {
                        let next = *next_enabled;
                        sync_static_sys_wp = next;
                        persist_static_sys_wallpaper_sync(next);
                        match reconcile_system_wallpapers(
                            &mut coordinator,
                            &mut sys_wp_sync,
                            sync_static_sys_wp,
                            &mut recent_events,
                        ) {
                            Ok(()) => {
                                push_event(
                                    &mut recent_events,
                                    "blue",
                                    if next {
                                        "已开启静态壁纸同步写入 Windows 系统桌面"
                                    } else {
                                        "已关闭静态壁纸同步写入系统桌面"
                                    },
                                    "",
                                );
                                req.respond(DaemonResponse::Ack);
                            }
                            Err(reason) => {
                                req.respond(DaemonResponse::Error { reason });
                            }
                        }
                    }
                    UiToDaemonCommand::ReloadExtensions => {
                        let cfg = AppConfig::load_default_or_fallback();
                        ui_theme = cfg.ui.theme;
                        ui_accent = cfg.ui.accent;
                        sync_static_sys_wp = cfg.sync_static_to_system_wallpaper;
                        playlist_ctrl.reload(&cfg);
                        daynight_ctrl.reload(&cfg);
                        hotkey_errors = sync_global_hotkeys(&cfg.extensions);
                        let _ = apply_daynight_if_needed(
                            &mut coordinator,
                            &mut daynight_ctrl,
                            &mut sys_wp_sync,
                            sync_static_sys_wp,
                            &mut recent_events,
                        );
                        let _ = reconcile_system_wallpapers(
                            &mut coordinator,
                            &mut sys_wp_sync,
                            sync_static_sys_wp,
                            &mut recent_events,
                        );
                        if cfg.extensions.hotkeys_enabled && !hotkey_errors.is_empty() {
                            push_event(
                                &mut recent_events,
                                "amber",
                                format!("全局快捷键存在冲突：{}", hotkey_errors.join("；")),
                                "",
                            );
                        }
                        if cfg.ui.show_tray_icon && tray.is_none() {
                            let cur_state = build_tray_state(
                                &coordinator,
                                &last_tray_tip,
                                ui_theme,
                                ui_accent,
                                desktop_icon_prefs.hide_desktop_icons,
                            );
                            match PlatformTray::new("DozeWall - 运行中", &cur_state) {
                                Ok(t) => {
                                    tray_status_note = tray_mounted_note().to_string();
                                    tray = Some(t);
                                }
                                Err(err) => {
                                    tray_status_note = err.to_string();
                                    push_event(
                                        &mut recent_events,
                                        "red",
                                        format!("恢复系统托盘图标失败: {err}"),
                                        "",
                                    );
                                }
                            }
                        } else if !cfg.ui.show_tray_icon && tray.is_some() {
                            tray = None;
                            tray_status_note = "已在设置中隐藏系统托盘图标".to_string();
                        }
                        push_event(&mut recent_events, "blue", "已同步扩展与托盘偏好配置", "");
                        req.respond(DaemonResponse::Ack);
                    }
                    UiToDaemonCommand::ShutdownDaemon => {
                        req.respond(DaemonResponse::Ack);
                        request_quit();
                    }
                    _ => {
                        let resp = coordinator.handle_command(req.command.clone());
                        req.respond(resp);
                    }
                }
            }
            sync_state_transitions(
                &mut coordinator,
                &mut tray,
                &mut recent_events,
                &mut last_states,
                &mut last_tray_tip,
                ui_theme,
                ui_accent,
                desktop_icon_prefs.hide_desktop_icons,
            );
        }
        DaemonEvent::DiagnosticsTimer => {
            let diag = collect_daemon_diagnostics(
                &mut coordinator,
                mode_label,
                tray.is_some(),
                &tray_status_note,
                &hotkey_errors,
                &recent_events,
            );
            let report = format_diagnostics_report(&diag);
            println!("\n--- 运行稳态诊断报告（起播 3 秒后实测）---\n{report}\n------------------------------------------\n");
        }
        DaemonEvent::TrayDoubleClicked => {
            open_manager_ui(&mut recent_events);
        }
        DaemonEvent::TrayContextMenuRequested => {
            let menu_state = build_tray_state(
                &coordinator,
                &last_tray_tip,
                ui_theme,
                ui_accent,
                desktop_icon_prefs.hide_desktop_icons,
            );
            if let Some(action) = tray.as_ref().and_then(|t| t.show_context_menu(&menu_state)) {
                execute_tray_action(
                    action,
                    &mut coordinator,
                    &mut tray,
                    &mut recent_events,
                    &mut last_states,
                    &mut last_tray_tip,
                    mode_label,
                    &tray_status_note,
                    &hotkey_errors,
                    ui_theme,
                    ui_accent,
                    &mut desktop_icon_prefs,
                    &mut hidden_by_dozewall,
                );
            }
        }
        DaemonEvent::DesktopBlankDoubleClicked => {
            toggle_desktop_icons(
                "双击桌面空白处",
                &mut desktop_icon_prefs,
                &mut hidden_by_dozewall,
                &mut recent_events,
            );
            sync_state_transitions(
                &mut coordinator,
                &mut tray,
                &mut recent_events,
                &mut last_states,
                &mut last_tray_tip,
                ui_theme,
                ui_accent,
                desktop_icon_prefs.hide_desktop_icons,
            );
        }
        DaemonEvent::SystemThemeChanged => {
            if apply_daynight_if_needed(
                &mut coordinator,
                &mut daynight_ctrl,
                &mut sys_wp_sync,
                sync_static_sys_wp,
                &mut recent_events,
            ) {
                sync_state_transitions(
                    &mut coordinator,
                    &mut tray,
                    &mut recent_events,
                    &mut last_states,
                    &mut last_tray_tip,
                    ui_theme,
                    ui_accent,
                    desktop_icon_prefs.hide_desktop_icons,
                );
            }
        }
        DaemonEvent::HotkeyPressed(hotkey_action) => {
            match hotkey_action {
                HotkeyAction::TogglePause => {
                    let next_pause = !coordinator.is_manual_paused();
                    let _ = coordinator.handle_command(UiToDaemonCommand::SetManualPause(next_pause));
                    push_event(
                        &mut recent_events,
                        if next_pause { "amber" } else { "green" },
                        if next_pause {
                            "已通过全局快捷键手动暂停壁纸"
                        } else {
                            "已通过全局快捷键恢复壁纸播放"
                        },
                        if next_pause { "解码 0%" } else { "" },
                    );
                }
                HotkeyAction::NextWallpaper => {
                    trigger_next_wallpaper_now(
                        "全局快捷键",
                        &mut coordinator,
                        &mut playlist_ctrl,
                        &mut sys_wp_sync,
                        sync_static_sys_wp,
                        &mut recent_events,
                    );
                }
                HotkeyAction::ToggleDesktopIcons => {
                    toggle_desktop_icons(
                        "全局快捷键",
                        &mut desktop_icon_prefs,
                        &mut hidden_by_dozewall,
                        &mut recent_events,
                    );
                }
            }
            sync_state_transitions(
                &mut coordinator,
                &mut tray,
                &mut recent_events,
                &mut last_states,
                &mut last_tray_tip,
                ui_theme,
                ui_accent,
                desktop_icon_prefs.hide_desktop_icons,
            );
        }
        DaemonEvent::TrayAction(action) => {
            execute_tray_action(
                action,
                &mut coordinator,
                &mut tray,
                &mut recent_events,
                &mut last_states,
                &mut last_tray_tip,
                mode_label,
                &tray_status_note,
                &hotkey_errors,
                ui_theme,
                ui_accent,
                &mut desktop_icon_prefs,
                &mut hidden_by_dozewall,
            );
        }
    });

    unregister_all_global_hotkeys();
    shutdown_double_click_listener();
    if desktop_icon_prefs.restore_on_exit && hidden_by_dozewall {
        let _ = set_desktop_icons_hidden(false);
    }
    drop(ipc_server);
    drop(tray);
    let _ = coordinator.handle_command(UiToDaemonCommand::ShutdownDaemon);
    let _ = sys_wp_sync.restore_all();

    if let Err(err) = loop_res {
        let msg = format!("事件循环异常退出: {err}");
        eprintln!("{msg}");
        append_default_log(
            "dozewalld",
            LogLevel::Error,
            &crate::platform::local_datetime_ymdhms(),
            &msg,
        );
        show_error_dialog("DozeWall 异常退出", &msg);
        return ExitCode::FAILURE;
    }

    append_default_log(
        "dozewalld",
        LogLevel::Info,
        &crate::platform::local_datetime_ymdhms(),
        "后台守护已安全退出并恢复系统默认桌面",
    );
    println!("已卸载壁纸并恢复系统默认桌面。");
    ExitCode::SUCCESS
}

fn summarize_engine_badge(engine_label: &str) -> String {
    if engine_label.contains("D3D11") {
        "D3D11 零拷贝".to_string()
    } else if engine_label.contains("MediaEngine") {
        "MediaEngine 全能引擎".to_string()
    } else if engine_label.contains("AVFoundation") {
        "AVFoundation 硬解".to_string()
    } else if engine_label.trim().is_empty() {
        "硬件解码".to_string()
    } else {
        engine_label.trim().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarize_engine_badge_reports_truthful_backend_name() {
        assert_eq!(
            summarize_engine_badge("D3D11 零拷贝直出 (IMFSourceReader + VideoProcessorBlt)"),
            "D3D11 零拷贝"
        );
        assert_eq!(
            summarize_engine_badge("MediaEngine 全能引擎 (IMFMediaEngine)"),
            "MediaEngine 全能引擎"
        );
        assert_eq!(
            summarize_engine_badge("AVFoundation 硬件解码 (AVQueuePlayer)"),
            "AVFoundation 硬解"
        );
        assert_eq!(summarize_engine_badge(""), "硬件解码");
    }

    #[test]
    fn auto_detects_video_and_image_extensions() {
        assert_eq!(
            detect_wallpaper_kind(Path::new("cyberpunk.MP4"), ForcedMediaType::Auto, 0),
            WallpaperKind::Video { volume_percent: 0 }
        );
        assert_eq!(
            detect_wallpaper_kind(Path::new("ocean.webm"), ForcedMediaType::Auto, 35),
            WallpaperKind::Video { volume_percent: 35 }
        );
        assert_eq!(
            detect_wallpaper_kind(Path::new("forest.jpg"), ForcedMediaType::Auto, 50),
            WallpaperKind::StaticImage
        );
    }
}
