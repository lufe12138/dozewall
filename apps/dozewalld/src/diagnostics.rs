//! 后台守护进程的实时资源体检采集、结构化事件流与托盘提示格式化模块。

use std::collections::VecDeque;

use dozewall_core::config::logs_dir;
use dozewall_core::coordinator::WallpaperCoordinator;
use dozewall_core::ipc::{
    DaemonDiagnostics, DaemonEventEntry, DaemonResponse, DisplayStatusSnapshot,
    DisplayVideoMetrics, UiToDaemonCommand,
};
use dozewall_core::logging::{LogLevel, append_default_log, read_component_tail_lines};
use dozewall_core::model::{RenderState, ResourceState};
use dozewall_core::traits::{DesktopLayerHost, EnvironmentProbe};

use crate::platform::{
    PlatformRenderer, is_desktop_icons_hidden, is_system_dark_mode, local_datetime_ymdhms,
    local_time_hms, query_process_memory_snapshot, renderer_video_diagnostics,
};

pub const MAX_RECENT_EVENTS: usize = 16;

pub fn bytes_to_mb(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

pub fn push_event(
    log: &mut VecDeque<DaemonEventEntry>,
    tone: &str,
    message: impl Into<String>,
    metric: impl Into<String>,
) {
    let time = local_time_hms();
    let datetime = local_datetime_ymdhms();
    let msg = message.into();
    let met = metric.into();
    let formatted_line = if met.is_empty() {
        msg.clone()
    } else {
        format!("{msg} ({met})")
    };
    println!("[{time}] {formatted_line}");

    let level = match tone {
        "red" => LogLevel::Error,
        "amber" => LogLevel::Warn,
        _ => LogLevel::Info,
    };
    append_default_log("dozewalld", level, &datetime, &formatted_line);

    if log.len() >= MAX_RECENT_EVENTS {
        log.pop_front();
    }
    log.push_back(DaemonEventEntry {
        time,
        tone: tone.to_string(),
        message: msg,
        metric: met,
    });
}

pub fn render_state_label(state: RenderState, is_manual_paused: bool) -> &'static str {
    match state {
        RenderState::Playing => "播放中",
        RenderState::PausedKeepFrame if is_manual_paused => "手动暂停保帧",
        RenderState::PausedKeepFrame => "遮挡/省电暂停保帧",
        RenderState::SuspendedZeroVram => "深度休眠（已释放显存与窗口）",
    }
}

pub fn resource_state_label(state: &ResourceState) -> String {
    match state {
        ResourceState::Released => "已释放".to_string(),
        ResourceState::Loading { request_id } => format!("异步加载中 (#{request_id})"),
        ResourceState::Ready => "已就绪".to_string(),
        ResourceState::Failed {
            error,
            retry_count,
            retries_exhausted,
        } => {
            let suffix = if *retries_exhausted {
                "已停止自动重试"
            } else {
                "待退避重试"
            };
            format!("失败({suffix}, 已重试 {retry_count} 次): {}", error.reason)
        }
    }
}

pub fn summarize_tray_state(snapshots: &[DisplayStatusSnapshot], is_manual_paused: bool) -> String {
    let configured: Vec<_> = snapshots
        .iter()
        .filter(|s| s.desired_wallpaper.is_some())
        .collect();
    if configured.is_empty() {
        return "DozeWall - 待机中（未设置壁纸）".to_string();
    }
    if is_manual_paused {
        return format!("DozeWall - 手动暂停 ({} 屏)", configured.len());
    }
    let playing = configured
        .iter()
        .filter(|s| s.target_state == RenderState::Playing)
        .count();
    let suspended = configured
        .iter()
        .filter(|s| s.target_state == RenderState::SuspendedZeroVram)
        .count();
    let paused = configured
        .iter()
        .filter(|s| s.target_state == RenderState::PausedKeepFrame)
        .count();

    if suspended == configured.len() {
        format!("DozeWall - 深度休眠已释放显存 ({} 屏)", configured.len())
    } else if playing > 0 {
        format!("DozeWall - 播放中 ({playing}/{} 屏)", configured.len())
    } else if paused > 0 {
        format!("DozeWall - 静态/省电保帧 ({paused} 屏)")
    } else {
        format!("DozeWall - 运行中 ({} 屏)", configured.len())
    }
}

/// 采集结构化的后台实时内存、视频子进程显存与最近运行事件快照（供 `dozewall-ui` 实时渲染）。
pub fn collect_daemon_diagnostics<H, P>(
    coordinator: &mut WallpaperCoordinator<H, PlatformRenderer, P>,
    mode_label: &str,
    tray_icon_active: bool,
    tray_status_note: &str,
    hotkey_errors: &[String],
    recent_events: &VecDeque<DaemonEventEntry>,
) -> DaemonDiagnostics
where
    H: DesktopLayerHost,
    P: EnvironmentProbe,
{
    let mem = query_process_memory_snapshot().unwrap_or_default();
    let displays = match coordinator.handle_command(UiToDaemonCommand::QueryStatus) {
        DaemonResponse::Status { displays, .. } => displays,
        _ => Vec::new(),
    };

    let mut video_metrics = Vec::new();
    for snap in &displays {
        if let Some(diag) = renderer_video_diagnostics(coordinator.renderer(), &snap.display.id) {
            video_metrics.push(DisplayVideoMetrics {
                display_id: snap.display.id.clone(),
                display_index: snap.display.display_index,
                engine_label: diag.engine_label,
                worker_pid: diag.worker_pid,
                worker_private_working_set_bytes: diag.worker_private_working_set_bytes,
                worker_working_set_bytes: diag.worker_working_set_bytes,
                worker_private_commit_bytes: diag.worker_private_commit_bytes,
                native_size: diag.native_size,
                target_size: diag.target_size,
                gpu_name: diag.gpu_name,
                gpu_dedicated_capacity_bytes: diag.gpu_dedicated_capacity_bytes,
                gpu_local_usage_bytes: diag.gpu_local_usage_bytes,
                gpu_non_local_usage_bytes: diag.gpu_non_local_usage_bytes,
            });
        }
    }

    DaemonDiagnostics {
        daemon_version: env!("CARGO_PKG_VERSION").to_string(),
        tray_icon_active,
        tray_status_note: tray_status_note.to_string(),
        desktop_mode_label: mode_label.to_string(),
        daemon_private_working_set_bytes: mem.private_working_set_bytes,
        daemon_working_set_bytes: mem.working_set_bytes,
        daemon_private_commit_bytes: mem.private_commit_bytes,
        manual_paused: coordinator.is_manual_paused(),
        desktop_icons_hidden: is_desktop_icons_hidden(),
        system_dark_mode: is_system_dark_mode(),
        hotkey_errors: hotkey_errors.to_vec(),
        policy: coordinator.power_policy(),
        displays,
        video_metrics,
        recent_events: recent_events.iter().rev().cloned().collect(),
    }
}

/// 将结构化诊断状态与持久化滚动日志格式化为可读文本（供原生托盘弹窗与命令行排障输出）。
pub fn format_diagnostics_report(diag: &DaemonDiagnostics) -> String {
    let mut lines = Vec::new();
    let log_dir = logs_dir();
    lines.push(format!(
        "DozeWall 版本: v{} ({}/{})",
        diag.daemon_version,
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    lines.push(format!("桌面夹层挂载模式: {}", diag.desktop_mode_label));
    lines.push(format!("日志存储目录: {}", log_dir.display()));
    lines.push(format!(
        "省电策略: 遮挡暂停={} | 游戏释放显存={} | 省电模式暂停={} | 手动暂停={}",
        if diag.policy.pause_when_occluded { "开" } else { "关" },
        if diag.policy.release_vram_on_fullscreen_game { "开" } else { "关" },
        if diag.policy.pause_on_battery_saver { "开" } else { "关" },
        if diag.manual_paused { "是" } else { "否" }
    ));
    if let Some(icons_hidden) = diag.desktop_icons_hidden {
        lines.push(format!(
            "Windows 桌面图标: {}",
            if icons_hidden { "已隐藏" } else { "显示中" }
        ));
    }
    if !diag.hotkey_errors.is_empty() {
        lines.push(format!(
            "全局快捷键冲突: {}",
            diag.hotkey_errors.join("；")
        ));
    }

    let pws = diag
        .daemon_private_working_set_bytes
        .map(|b| format!("{:.1} MB", bytes_to_mb(b)))
        .unwrap_or_else(|| "不支持".to_string());
    lines.push(format!(
        "主守护进程内存 (dozewalld): 专用工作集 = {pws} | 总工作集 = {:.1} MB | 专用提交 = {:.1} MB",
        bytes_to_mb(diag.daemon_working_set_bytes),
        bytes_to_mb(diag.daemon_private_commit_bytes)
    ));

    for snap in &diag.displays {
        if snap.desired_wallpaper.is_none() {
            continue;
        }
        let d = &snap.display;
        lines.push(format!(
            "\n[屏幕 #{}] {} ({}x{}) | 目标状态: {} | 资源状态: {}",
            d.display_index,
            d.name,
            d.bounds.width,
            d.bounds.height,
            render_state_label(snap.target_state, diag.manual_paused),
            resource_state_label(&snap.resource_state)
        ));

        if let Some(vm) = diag.video_metrics.iter().find(|m| m.display_id == d.id) {
            let res_str = vm
                .native_size
                .map(|(w, h)| format!("{w}x{h}"))
                .unwrap_or_else(|| "未知".to_string());
            let gpu_name = vm.gpu_name.as_deref().unwrap_or("未知显卡");
            let ded_cap = vm
                .gpu_dedicated_capacity_bytes
                .map(|b| format!("{:.0} MB", bytes_to_mb(b)))
                .unwrap_or_else(|| "未知".to_string());
            let local_used = vm
                .gpu_local_usage_bytes
                .map(|b| format!("{:.1} MB", bytes_to_mb(b)))
                .unwrap_or_else(|| "未知".to_string());
            let non_local_used = vm
                .gpu_non_local_usage_bytes
                .map(|b| format!("{:.1} MB", bytes_to_mb(b)))
                .unwrap_or_else(|| "未知".to_string());
            if let Some(pid) = vm.worker_pid {
                let wpws = vm
                    .worker_private_working_set_bytes
                    .map(|b| format!("{:.1} MB", bytes_to_mb(b)))
                    .unwrap_or_else(|| "未知".to_string());
                lines.push(format!("  视频解码子进程 (PID {pid}): 专用工作集 = {wpws}"));
            }
            lines.push(format!("  视频播放内核: {}", vm.engine_label));
            lines.push(format!(
                "  视频分辨率: {res_str} -> 目标屏幕: {}x{}",
                vm.target_size.0, vm.target_size.1
            ));
            lines.push(format!("  硬件解码显卡: {gpu_name}（物理显存总量: {ded_cap}）"));
            lines.push(format!(
                "  进程显卡显存: 专用显存已用 = {local_used} | 系统共享显存已用 = {non_local_used}"
            ));
        } else if snap.target_state == RenderState::SuspendedZeroVram {
            lines.push("  视频解码子进程: 已退出（显卡驱动内存与显存已 100% 归还系统）".to_string());
        }
    }

    let persistent_tail = read_component_tail_lines(&log_dir, "dozewalld", 20);
    if !persistent_tail.is_empty() {
        lines.push("\n--- 最近持久化运行日志（最新 20 条）---".to_string());
        lines.extend(persistent_tail);
    } else if !diag.recent_events.is_empty() {
        lines.push("\n--- 最近运行日志 ---".to_string());
        for ev in diag.recent_events.iter().rev() {
            if ev.metric.is_empty() {
                lines.push(format!("[{}] {}", ev.time, ev.message));
            } else {
                lines.push(format!("[{}] {} ({})", ev.time, ev.message, ev.metric));
            }
        }
    }

    let copy_hint = if cfg!(target_os = "macos") {
        "提示：可在管理中心「智能休眠 → 诊断与运行日志」一键复制或导出完整排障日志。"
    } else {
        "提示：按 Ctrl + C 可直接复制本弹窗全部诊断日志，或在管理中心一键导出。"
    };
    lines.push(format!("\n{copy_hint}"));
    lines.join("\n")
}
