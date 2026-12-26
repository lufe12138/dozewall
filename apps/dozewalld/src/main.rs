// 注：MVP 1~2 阶段保留控制台输出与 Ctrl+C 卸载信号以便真机实测诊断；
// 待阶段三（MVP 3）接入系统托盘退出菜单后，再启用 windows_subsystem = "windows" 隐藏控制台。

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use dozewall_core::coordinator::WallpaperCoordinator;
use dozewall_core::ipc::{DaemonResponse, UiToDaemonCommand};
use dozewall_core::model::{DisplayId, PowerPolicy, ScaleMode, WallpaperAsset, WallpaperKind};
use dozewall_core::traits::RendererEventKind;
use dozewall_platform_win::create_windows_backend;
use dozewall_platform_win::desktop_host::WinDesktopInjectionMode;
use dozewall_platform_win::runtime::{
    WinDesktopEvent, WinProcessGuard, query_process_memory_snapshot, run_event_loop,
    schedule_diagnostics_snapshot_ms,
};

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

fn print_usage() {
    println!("DozeWall 后台守护程序 (MVP 2 - Windows 原生硬件视频解码与双模式桌面挂载)");
    println!();
    println!("用法:");
    println!("  dozewalld                              仅探测并列出当前所有物理显示器及硬件身份");
    println!("  dozewalld <图片或视频路径> [选项]      自动识别静态图片或动态视频并挂载至桌面图标后方");
    println!();
    println!("选项:");
    println!("  --fill                                 等比居中裁剪铺满屏幕（默认）");
    println!("  --fit                                  等比完整居中显示（边缘留纯黑边）");
    println!("  --stretch                              拉伸铺满屏幕");
    println!("  --volume <0~100>                       视频壁纸音量百分比（默认 0 静音，省去音频管线开销）");
    println!("  --display <编号>                       仅应用到对应展示编号的屏幕（默认铺满全部屏幕）");
    println!("  --video / --image                      强制按动态视频或静态图片模式加载");
    println!("  -h, --help                             查看帮助说明");
}

fn main() -> ExitCode {
    let cli = match parse_cli_args() {
        Ok(cli) => cli,
        Err(err) => {
            eprintln!("参数错误: {err}\n");
            print_usage();
            return ExitCode::FAILURE;
        }
    };

    if cli.show_help {
        print_usage();
        return ExitCode::SUCCESS;
    }

    let _process_guard = match WinProcessGuard::init() {
        Ok(guard) => guard,
        Err(err) => {
            eprintln!("初始化系统环境失败: {err}");
            return ExitCode::FAILURE;
        }
    };

    let (host, renderer, probe) = create_windows_backend();
    let mut coordinator =
        WallpaperCoordinator::new(host, renderer, probe, PowerPolicy::default());

    let displays = match coordinator.handle_command(UiToDaemonCommand::QueryStatus) {
        DaemonResponse::Status { displays, .. } => displays,
        DaemonResponse::Error { reason } => {
            eprintln!("查询显示器状态失败: {reason}");
            return ExitCode::FAILURE;
        }
        DaemonResponse::Ack => Vec::new(),
    };

    println!("检测到 {} 块物理显示器:", displays.len());
    for snap in &displays {
        let d = &snap.display;
        let primary_tag = if d.is_primary { " [主屏]" } else { "" };
        let identity_tag = if d.identity_reliable {
            ""
        } else {
            " [提示: 缺少唯一硬件路径，换接口后需重新选择]"
        };
        println!(
            "  - 屏幕 #{}: {}{} ({}x{} @ {},{}) | 硬件身份: {}{}",
            d.display_index,
            d.name,
            primary_tag,
            d.bounds.width,
            d.bounds.height,
            d.bounds.x,
            d.bounds.y,
            d.id,
            identity_tag
        );
    }

    let Some(media_path) = cli.media_path else {
        println!("\n未传入壁纸路径。提示：传入本地图片或 MP4 视频路径即可测试桌面挂载（详见 --help）。");
        return ExitCode::SUCCESS;
    };

    let target_ids: Vec<(u32, DisplayId)> = if let Some(only_idx) = cli.target_display_index {
        let Some(matched) = displays
            .iter()
            .find(|s| s.display.display_index == only_idx)
        else {
            eprintln!("未找到展示编号为 #{only_idx} 的在线显示器");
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
    for (idx, id) in target_ids {
        match coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: id.clone(),
            asset: asset.clone(),
        }) {
            DaemonResponse::Ack => {
                accepted_count += 1;
            }
            DaemonResponse::Error { reason } => {
                eprintln!("屏幕 #{idx} ({id}) 提交壁纸失败: {reason}");
            }
            DaemonResponse::Status { .. } => {}
        }
    }

    if accepted_count == 0 {
        eprintln!("所有目标屏幕均加载失败，已取消后台驻留。");
        let _ = coordinator.handle_command(UiToDaemonCommand::ShutdownDaemon);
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

    println!("桌面夹层挂载模式: {mode_label}");
    if is_video {
        println!(
            "正在异步初始化显卡硬件视频引擎（目标屏幕: {accepted_count} 块，缩放: {:?}，音量: {}%）...",
            cli.scale_mode, cli.volume_percent
        );
    } else {
        println!(
            "静态高清壁纸已绑定到 {accepted_count} 块屏幕（缩放模式: {:?}）。按 Ctrl + C 可卸载并恢复原系统桌面。",
            cli.scale_mode
        );
    }

    let mut ready_video_displays: Vec<DisplayId> = Vec::new();
    let loop_res = run_event_loop(|event| match event {
        WinDesktopEvent::ShellRestarted => {
            if let Err(err) = coordinator.on_shell_restarted() {
                eprintln!("桌面资源管理器重启后部分屏幕恢复失败: {err}");
            }
        }
        WinDesktopEvent::DisplayLayoutChanged => {
            if let Err(err) = coordinator.on_display_layout_changed() {
                eprintln!("屏幕布局变化后部分屏幕调整失败: {err}");
            }
        }
        WinDesktopEvent::MediaEngineNotification => {
            let events = coordinator.renderer_mut().drain_async_events();
            for ev in events {
                match &ev.kind {
                    RendererEventKind::Ready => {
                        println!(
                            "硬件视频壁纸已就绪并开始循环播放 [屏幕: {}]（按 Ctrl + C 可卸载恢复原桌面）",
                            ev.display_id
                        );
                        if !ready_video_displays.contains(&ev.display_id) {
                            ready_video_displays.push(ev.display_id.clone());
                        }
                        schedule_diagnostics_snapshot_ms(3000);
                    }
                    RendererEventKind::Failed { reason } => {
                        eprintln!("硬件视频壁纸加载或播放失败 [屏幕: {}]: {reason}", ev.display_id);
                    }
                }
                coordinator.handle_renderer_event(ev);
            }
        }
        WinDesktopEvent::DiagnosticsTimer => {
            println!("\n--- 运行稳态诊断报告（起播 3 秒后实测）---");
            if let Some(mem) = query_process_memory_snapshot() {
                let pws = mem
                    .private_working_set_bytes
                    .map(|b| format!("{:.1} MiB", bytes_to_mib(b)))
                    .unwrap_or_else(|| "不支持(旧版系统)".to_string());
                println!(
                    "进程系统内存: 专用工作集(任务管理器口径) = {pws} | 总工作集 = {:.1} MiB | 专用提交 = {:.1} MiB",
                    bytes_to_mib(mem.working_set_bytes),
                    bytes_to_mib(mem.private_commit_bytes)
                );
            }
            for id in &ready_video_displays {
                if let Some(diag) = coordinator.renderer().video_diagnostics(id) {
                    let res_str = diag
                        .native_size
                        .map(|(w, h)| format!("{w}x{h}"))
                        .unwrap_or_else(|| "未知".to_string());
                    let gpu_name = diag.gpu_name.as_deref().unwrap_or("未知显卡");
                    let ded_cap = diag
                        .gpu_dedicated_capacity_bytes
                        .map(|b| format!("{:.0} MiB", bytes_to_mib(b)))
                        .unwrap_or_else(|| "未知".to_string());
                    let shared_cap = diag
                        .gpu_shared_capacity_bytes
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
                    println!("视频播放内核: {}", diag.engine_label);
                    println!(
                        "视频与屏幕: 视频原生分辨率 = {res_str} -> 目标屏幕 = {}x{}",
                        diag.target_size.0, diag.target_size.1
                    );
                    println!(
                        "硬件解码显卡: {gpu_name}（物理专用显存总量: {ded_cap}，共享显存上限: {shared_cap}）"
                    );
                    println!(
                        "进程显卡显存: 专用显存已用 = {local_used} | 系统共享显存已用 = {non_local_used}"
                    );
                }
            }
            println!("------------------------------------------\n");
        }
    });

    let _ = coordinator.handle_command(UiToDaemonCommand::ShutdownDaemon);

    if let Err(err) = loop_res {
        eprintln!("事件循环异常退出: {err}");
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
