// MVP 3 正式接入右下角系统托盘菜单与安全退出入口，发布版隐藏黑框控制台；
// 若从 PowerShell/CMD 启动，通过 try_attach_parent_console() 依然能输出参数帮助与日志。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use dozewall_core::coordinator::WallpaperCoordinator;
use dozewall_core::ipc::{DaemonResponse, DisplayStatusSnapshot, UiToDaemonCommand};
use dozewall_core::model::{
    DisplayId, PowerPolicy, RenderState, ResourceState, ScaleMode, WallpaperAsset, WallpaperKind,
};
use dozewall_core::traits::RendererEventKind;
use dozewall_platform_win::create_windows_backend;
use dozewall_platform_win::desktop_host::WinDesktopInjectionMode;
use dozewall_platform_win::runtime::{
    WinDesktopEvent, WinProcessGuard, local_time_hms, query_process_memory_snapshot, request_quit,
    run_event_loop, schedule_diagnostics_snapshot_ms, try_attach_parent_console,
};
use dozewall_platform_win::tray::{
    TrayMenuAction, WinSystemTray, show_error_dialog, show_info_dialog,
};
use dozewall_platform_win::video_worker::{VIDEO_WORKER_CLI_FLAG, run_video_worker_process};

const MAX_RECENT_EVENTS: usize = 10;

fn bytes_to_mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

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
    let mut show_help = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => show_help = true,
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
        show_help,
    })
}

fn usage_text() -> &'static str {
    "DozeWall 轻量级壁纸守护程序 (MVP 3 - 零拷贝硬件视频 / 智能遮挡休眠 / 系统托盘)\n\n\
用法:\n\
  1) 直接把图片或 MP4 视频拖到 dozewalld.exe 图标上即可无黑框后台运行；\n\
  2) 或在命令行运行：\n\
     dozewalld <图片或视频路径> [--fill|--fit|--stretch] [--volume 0~100] [--display 编号]\n\n\
常用选项:\n\
  --fill                 等比居中裁剪铺满屏幕（默认）\n\
  --fit                  等比完整居中显示（边缘留纯黑边）\n\
  --stretch              拉伸铺满屏幕\n\
  --volume <0~100>       视频音量百分比（默认 0 静音，启用极简 D3D11 零拷贝直出引擎）\n\
  --display <编号>       仅应用到指定展示编号的屏幕（默认铺满全部屏幕）\n\
  --video / --image      强制按动态视频或静态图片加载\n\n\
运行后请在桌面右下角系统托盘右键 DozeWall 图标查看实时内存/休眠日志、暂停或安全退出。"
}

fn push_event_log(log: &mut VecDeque<String>, message: impl Into<String>) {
    let entry = format!("[{}] {}", local_time_hms(), message.into());
    println!("{entry}");
    if log.len() >= MAX_RECENT_EVENTS {
        log.pop_front();
    }
    log.push_back(entry);
}

fn render_state_label(state: RenderState, is_manual_paused: bool) -> &'static str {
    match state {
        RenderState::Playing => "播放中",
        RenderState::PausedKeepFrame if is_manual_paused => "手动暂停保帧",
        RenderState::PausedKeepFrame => "遮挡/省电暂停保帧",
        RenderState::SuspendedZeroVram => "深度休眠（已释放显存与窗口）",
    }
}

fn resource_state_label(state: &ResourceState) -> String {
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

fn summarize_tray_state(snapshots: &[DisplayStatusSnapshot], is_manual_paused: bool) -> String {
    let configured: Vec<_> = snapshots
        .iter()
        .filter(|s| s.desired_wallpaper.is_some())
        .collect();
    if configured.is_empty() {
        return "DozeWall - 未绑定壁纸".to_string();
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
        format!("DozeWall - 遮挡/静帧省电 ({paused} 屏)")
    } else {
        format!("DozeWall - 运行中 ({} 屏)", configured.len())
    }
}

fn format_diagnostics_report<H, P>(
    coordinator: &mut WallpaperCoordinator<H, dozewall_platform_win::media_renderer::WinMediaRenderer, P>,
    mode_label: &str,
    recent_events: &VecDeque<String>,
) -> String
where
    H: dozewall_core::traits::DesktopLayerHost,
    P: dozewall_core::traits::EnvironmentProbe,
{
    let mut lines = Vec::new();
    lines.push(format!("桌面夹层挂载模式: {mode_label}"));

    let policy = coordinator.power_policy();
    lines.push(format!(
        "省电策略: 遮挡暂停={} | 游戏释放显存={} | 省电模式暂停={} | 手动暂停={}",
        if policy.pause_when_occluded { "开" } else { "关" },
        if policy.release_vram_on_fullscreen_game { "开" } else { "关" },
        if policy.pause_on_battery_saver { "开" } else { "关" },
        if coordinator.is_manual_paused() { "是" } else { "否" }
    ));

    if let Some(mem) = query_process_memory_snapshot() {
        let pws = mem
            .private_working_set_bytes
            .map(|b| format!("{:.1} MiB", bytes_to_mib(b)))
            .unwrap_or_else(|| "不支持(旧版系统)".to_string());
        lines.push(format!(
            "主守护进程内存 (dozewalld): 专用工作集 = {pws} | 总工作集 = {:.1} MiB | 专用提交 = {:.1} MiB",
            bytes_to_mib(mem.working_set_bytes),
            bytes_to_mib(mem.private_commit_bytes)
        ));
    }

    if let DaemonResponse::Status { displays, .. } =
        coordinator.handle_command(UiToDaemonCommand::QueryStatus)
    {
        let manual_paused = coordinator.is_manual_paused();
        for snap in &displays {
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
                render_state_label(snap.target_state, manual_paused),
                resource_state_label(&snap.resource_state)
            ));

            if let Some(diag) = coordinator.renderer().video_diagnostics(&d.id) {
                let res_str = diag
                    .native_size
                    .map(|(w, h)| format!("{w}x{h}"))
                    .unwrap_or_else(|| "未知".to_string());
                let gpu_name = diag.gpu_name.as_deref().unwrap_or("未知显卡");
                let ded_cap = diag
                    .gpu_dedicated_capacity_bytes
                    .map(|b| format!("{:.0} MiB", bytes_to_mib(b)))
                    .unwrap_or_else(|| "未知".to_string());
                let local_used = diag
                    .gpu_local_usage_bytes
                    .map(|b| format!("{:.1} MiB", bytes_to_mib(b)))
                    .unwrap_or_else(|| "未知".to_string());
                let non_local_used = diag
                    .gpu_non_local_usage_bytes
                    .map(|b| format!("{:.1} MiB", bytes_to_mib(b)))
                    .unwrap_or_else(|| "未知".to_string());
                if let Some(pid) = diag.worker_pid {
                    let wpws = diag
                        .worker_private_working_set_bytes
                        .map(|b| format!("{:.1} MiB", bytes_to_mib(b)))
                        .unwrap_or_else(|| "未知".to_string());
                    let wws = diag
                        .worker_working_set_bytes
                        .map(|b| format!("{:.1} MiB", bytes_to_mib(b)))
                        .unwrap_or_else(|| "未知".to_string());
                    let wcommit = diag
                        .worker_private_commit_bytes
                        .map(|b| format!("{:.1} MiB", bytes_to_mib(b)))
                        .unwrap_or_else(|| "未知".to_string());
                    lines.push(format!(
                        "  视频解码子进程 (PID {pid}): 专用工作集 = {wpws} | 总工作集 = {wws} | 专用提交 = {wcommit}"
                    ));
                }
                lines.push(format!("  视频播放内核: {}", diag.engine_label));
                lines.push(format!(
                    "  视频分辨率: {res_str} -> 目标屏幕: {}x{}",
                    diag.target_size.0, diag.target_size.1
                ));
                lines.push(format!(
                    "  硬件解码显卡: {gpu_name}（物理显存总量: {ded_cap}）"
                ));
                lines.push(format!(
                    "  进程显卡显存: 专用显存已用 = {local_used} | 系统共享显存已用 = {non_local_used}"
                ));
            } else if snap.target_state == RenderState::SuspendedZeroVram {
                lines.push("  视频解码子进程: 已退出（显卡驱动内存与显存已 100% 归还系统）".to_string());
            }
        }
    }

    if !recent_events.is_empty() {
        lines.push("\n--- 最近状态切换与自动休眠日志 ---".to_string());
        for item in recent_events {
            lines.push(item.clone());
        }
    }

    lines.push("\n提示：按 Ctrl + C 可一键复制本窗口全部体检内容。".to_string());
    lines.join("\n")
}

fn sync_state_transitions<H, P>(
    coord: &mut WallpaperCoordinator<H, dozewall_platform_win::media_renderer::WinMediaRenderer, P>,
    tray_opt: &mut Option<WinSystemTray>,
    logs: &mut VecDeque<String>,
    last_states: &mut HashMap<DisplayId, RenderState>,
    last_tray_tip: &mut String,
) where
    H: dozewall_core::traits::DesktopLayerHost,
    P: dozewall_core::traits::EnvironmentProbe,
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
                let mem_hint = if next_state == RenderState::SuspendedZeroVram {
                    query_process_memory_snapshot()
                        .and_then(|m| m.private_working_set_bytes)
                        .map(|b| {
                            format!(
                                "，主进程内存 {:.1} MiB（视频子进程已退出，显存归零）",
                                bytes_to_mib(b)
                            )
                        })
                        .unwrap_or_else(|| "（视频子进程已退出，显存归零）".to_string())
                } else {
                    String::new()
                };
                let desc = match prev_state {
                    Some(prev) => format!(
                        "屏幕 #{}: {} -> {}{}",
                        snap.display.display_index,
                        render_state_label(prev, manual_paused),
                        render_state_label(next_state, manual_paused),
                        mem_hint
                    ),
                    None => format!(
                        "屏幕 #{}: 初始状态 = {}{}",
                        snap.display.display_index,
                        render_state_label(next_state, manual_paused),
                        mem_hint
                    ),
                };
                push_event_log(logs, desc);
            }
        }

        let new_tip = summarize_tray_state(&displays, manual_paused);
        if new_tip != *last_tray_tip {
            if let Some(t) = tray_opt.as_ref() {
                t.update_tooltip(&new_tip);
            }
            *last_tray_tip = new_tip;
        }
    }
}

fn main() -> ExitCode {
    // 内部独立视频解码工作子进程入口（不附着终端、不注册系统托盘、退出即 100% 释放驱动内存与显存）
    if std::env::args().nth(1).as_deref() == Some(VIDEO_WORKER_CLI_FLAG) {
        return match run_video_worker_process() {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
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

    let _process_guard = match WinProcessGuard::init() {
        Ok(guard) => guard,
        Err(err) => {
            let msg = format!("初始化系统环境失败: {err}");
            eprintln!("{msg}");
            show_error_dialog("DozeWall 初始化失败", &msg);
            return ExitCode::FAILURE;
        }
    };

    let (host, renderer, probe) = create_windows_backend();
    let mut coordinator =
        WallpaperCoordinator::new(host, renderer, probe, PowerPolicy::default());

    let displays = match coordinator.handle_command(UiToDaemonCommand::QueryStatus) {
        DaemonResponse::Status { displays, .. } => displays,
        DaemonResponse::Error { reason } => {
            let msg = format!("查询显示器状态失败: {reason}");
            eprintln!("{msg}");
            show_error_dialog("DozeWall 显示器检测失败", &msg);
            return ExitCode::FAILURE;
        }
        DaemonResponse::Ack => Vec::new(),
    };

    let mut display_summary = format!("检测到 {} 块物理显示器:\n", displays.len());
    for snap in &displays {
        let d = &snap.display;
        let primary_tag = if d.is_primary { " [主屏]" } else { "" };
        let identity_tag = if d.identity_reliable {
            ""
        } else {
            " [提示: 缺少唯一硬件路径，换接口后需重新选择]"
        };
        display_summary.push_str(&format!(
            "  - 屏幕 #{}: {}{} ({}x{} @ {},{}) | 硬件身份: {}{}\n",
            d.display_index,
            d.name,
            primary_tag,
            d.bounds.width,
            d.bounds.height,
            d.bounds.x,
            d.bounds.y,
            d.id,
            identity_tag
        ));
    }
    print!("{display_summary}");

    let Some(media_path) = cli.media_path else {
        let info = format!("{display_summary}\n{}", usage_text());
        println!("\n未传入壁纸路径。可直接把图片或 MP4 拖放到 dozewalld.exe 上启动，或详见 --help。");
        show_info_dialog("DozeWall 使用说明", &info);
        return ExitCode::SUCCESS;
    };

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
    let is_video = matches!(kind, WallpaperKind::Video { .. });
    let asset = WallpaperAsset {
        path: media_path,
        kind,
        scale_mode: cli.scale_mode,
    };

    let mut accepted_count = 0usize;
    let mut last_submit_err: Option<String> = None;
    for (idx, id) in target_ids {
        match coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: id.clone(),
            asset: asset.clone(),
        }) {
            DaemonResponse::Ack => {
                accepted_count += 1;
            }
            DaemonResponse::Error { reason } => {
                let err_line = format!("屏幕 #{idx} ({id}) 提交壁纸失败: {reason}");
                eprintln!("{err_line}");
                last_submit_err = Some(err_line);
            }
            DaemonResponse::Status { .. } => {}
        }
    }

    if accepted_count == 0 {
        let msg = last_submit_err.unwrap_or_else(|| "所有目标屏幕均加载失败，已取消后台驻留。".to_string());
        eprintln!("{msg}");
        let _ = coordinator.handle_command(UiToDaemonCommand::ShutdownDaemon);
        show_error_dialog("DozeWall 壁纸加载失败", &msg);
        return ExitCode::FAILURE;
    }

    let mode_label = match coordinator.host().detected_mode() {
        Some(WinDesktopInjectionMode::Win1124H2ProgmanChild) => {
            "Windows 11 24H2+ 分层子窗口模式 (Progman Child)"
        }
        Some(WinDesktopInjectionMode::LegacyTopLevelWorkerW) => {
            "传统顶层 WorkerW 模式 (Windows 10 / Windows 11 23H2)"
        }
        None => "未知模式",
    };

    let mut recent_events: VecDeque<String> = VecDeque::with_capacity(MAX_RECENT_EVENTS);
    push_event_log(
        &mut recent_events,
        format!(
            "已启动后台守护（{}，目标屏幕: {accepted_count} 块，类型: {}）",
            mode_label,
            if is_video { "动态视频" } else { "静态图片" }
        ),
    );

    let mut tray = match WinSystemTray::new("DozeWall - 正在运行") {
        Ok(t) => Some(t),
        Err(err) => {
            eprintln!("警告: 注册系统托盘图标失败（不影响壁纸运行）: {err}");
            None
        }
    };

    let mut last_states: HashMap<DisplayId, RenderState> = HashMap::new();
    let mut last_tray_tip = String::new();
    sync_state_transitions(
        &mut coordinator,
        &mut tray,
        &mut recent_events,
        &mut last_states,
        &mut last_tray_tip,
    );

    let loop_res = run_event_loop(|event| match event {
        WinDesktopEvent::ShellRestarted => {
            push_event_log(&mut recent_events, "检测到桌面资源管理器重启，正在恢复壁纸层与托盘");
            if let Err(err) = coordinator.on_shell_restarted() {
                push_event_log(&mut recent_events, format!("桌面恢复部分失败: {err}"));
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
            );
        }
        WinDesktopEvent::DisplayLayoutChanged => {
            push_event_log(&mut recent_events, "检测到显示器布局或分辨率变化，重新对齐");
            if let Err(err) = coordinator.on_display_layout_changed() {
                push_event_log(&mut recent_events, format!("布局对齐部分失败: {err}"));
            }
            sync_state_transitions(
                &mut coordinator,
                &mut tray,
                &mut recent_events,
                &mut last_states,
                &mut last_tray_tip,
            );
        }
        WinDesktopEvent::EnvironmentCheckTick => {
            let _ = coordinator.refresh_environment_states();
            sync_state_transitions(
                &mut coordinator,
                &mut tray,
                &mut recent_events,
                &mut last_states,
                &mut last_tray_tip,
            );
        }
        WinDesktopEvent::MediaEngineNotification => {
            let events = coordinator.renderer_mut().drain_async_events();
            for ev in events {
                match &ev.kind {
                    RendererEventKind::Ready => {
                        push_event_log(
                            &mut recent_events,
                            format!("视频引擎已就绪并上屏 [屏幕: {}]", ev.display_id),
                        );
                        schedule_diagnostics_snapshot_ms(3000);
                    }
                    RendererEventKind::Failed { reason } => {
                        push_event_log(
                            &mut recent_events,
                            format!("视频加载或播放失败 [屏幕: {}]: {reason}", ev.display_id),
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
            );
        }
        WinDesktopEvent::DiagnosticsTimer => {
            let report = format_diagnostics_report(&mut coordinator, mode_label, &recent_events);
            println!("\n--- 运行稳态诊断报告（起播 3 秒后实测）---\n{report}\n------------------------------------------\n");
        }
        WinDesktopEvent::TrayDoubleClicked => {
            let report = format_diagnostics_report(&mut coordinator, mode_label, &recent_events);
            show_info_dialog("DozeWall 运行状态与内存体检", &report);
        }
        WinDesktopEvent::TrayContextMenuRequested => {
            let status_header = if last_tray_tip.is_empty() {
                "DozeWall - 运行中".to_string()
            } else {
                last_tray_tip.clone()
            };
            let policy = coordinator.power_policy();
            let manual_paused = coordinator.is_manual_paused();

            let action = tray.as_ref().and_then(|t| {
                t.show_context_menu(
                    &status_header,
                    manual_paused,
                    policy.pause_when_occluded,
                    policy.release_vram_on_fullscreen_game,
                )
            });

            if let Some(action) = action {
                match action {
                    TrayMenuAction::TogglePause => {
                        let next_pause = !coordinator.is_manual_paused();
                        let _ = coordinator
                            .handle_command(UiToDaemonCommand::SetManualPause(next_pause));
                        push_event_log(
                            &mut recent_events,
                            if next_pause {
                                "用户通过托盘菜单手动暂停壁纸"
                            } else {
                                "用户通过托盘菜单恢复壁纸播放"
                            },
                        );
                        sync_state_transitions(
                            &mut coordinator,
                            &mut tray,
                            &mut recent_events,
                            &mut last_states,
                            &mut last_tray_tip,
                        );
                    }
                    TrayMenuAction::ShowDiagnostics => {
                        let report =
                            format_diagnostics_report(&mut coordinator, mode_label, &recent_events);
                        show_info_dialog("DozeWall 运行状态与内存体检", &report);
                    }
                    TrayMenuAction::ToggleOcclusionPause => {
                        let mut next_policy = coordinator.power_policy();
                        next_policy.pause_when_occluded = !next_policy.pause_when_occluded;
                        let _ = coordinator
                            .handle_command(UiToDaemonCommand::UpdatePowerPolicy(next_policy));
                        push_event_log(
                            &mut recent_events,
                            format!(
                                "窗口遮挡自动暂停已切换为: {}",
                                if next_policy.pause_when_occluded { "开启" } else { "关闭" }
                            ),
                        );
                        sync_state_transitions(
                            &mut coordinator,
                            &mut tray,
                            &mut recent_events,
                            &mut last_states,
                            &mut last_tray_tip,
                        );
                    }
                    TrayMenuAction::ToggleGameSuspend => {
                        let mut next_policy = coordinator.power_policy();
                        next_policy.release_vram_on_fullscreen_game =
                            !next_policy.release_vram_on_fullscreen_game;
                        let _ = coordinator
                            .handle_command(UiToDaemonCommand::UpdatePowerPolicy(next_policy));
                        push_event_log(
                            &mut recent_events,
                            format!(
                                "全屏游戏释放显存已切换为: {}",
                                if next_policy.release_vram_on_fullscreen_game {
                                    "开启"
                                } else {
                                    "关闭"
                                }
                            ),
                        );
                        sync_state_transitions(
                            &mut coordinator,
                            &mut tray,
                            &mut recent_events,
                            &mut last_states,
                            &mut last_tray_tip,
                        );
                    }
                    TrayMenuAction::ReattachDesktop => {
                        push_event_log(&mut recent_events, "用户触发重新校准桌面壁纸层");
                        let _ = coordinator.on_shell_restarted();
                        sync_state_transitions(
                            &mut coordinator,
                            &mut tray,
                            &mut recent_events,
                            &mut last_states,
                            &mut last_tray_tip,
                        );
                    }
                    TrayMenuAction::Quit => {
                        request_quit();
                    }
                }
            }
        }
    });

    drop(tray);
    let _ = coordinator.handle_command(UiToDaemonCommand::ShutdownDaemon);

    if let Err(err) = loop_res {
        let msg = format!("事件循环异常退出: {err}");
        eprintln!("{msg}");
        show_error_dialog("DozeWall 异常退出", &msg);
        return ExitCode::FAILURE;
    }

    println!("已卸载壁纸并恢复系统默认桌面。");
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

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
