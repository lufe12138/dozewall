// 注：MVP 1~2 阶段保留控制台输出与 Ctrl+C 卸载信号以便真机实测诊断；
// 待阶段三（MVP 3）接入系统托盘退出菜单后，再启用 windows_subsystem = "windows" 隐藏控制台。

use std::path::PathBuf;
use std::process::ExitCode;

use dozewall_core::coordinator::WallpaperCoordinator;
use dozewall_core::ipc::{DaemonResponse, UiToDaemonCommand};
use dozewall_core::model::{DisplayId, PowerPolicy, ScaleMode, WallpaperAsset, WallpaperKind};
use dozewall_platform_win::create_windows_backend;
use dozewall_platform_win::desktop_host::WinDesktopInjectionMode;
use dozewall_platform_win::runtime::{WinDesktopEvent, WinProcessGuard, run_event_loop};

struct CliArgs {
    image_path: Option<PathBuf>,
    scale_mode: ScaleMode,
    target_display_index: Option<u32>,
    show_help: bool,
}

fn parse_cli_args() -> Result<CliArgs, String> {
    let mut image_path: Option<PathBuf> = None;
    let mut scale_mode = ScaleMode::Fill;
    let mut target_display_index: Option<u32> = None;
    let mut show_help = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => show_help = true,
            "--fill" => scale_mode = ScaleMode::Fill,
            "--fit" => scale_mode = ScaleMode::Fit,
            "--stretch" => scale_mode = ScaleMode::Stretch,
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
                if image_path.is_some() {
                    return Err("一次只能传入一个壁纸文件路径".to_string());
                }
                image_path = Some(PathBuf::from(path_str));
            }
        }
    }

    Ok(CliArgs {
        image_path,
        scale_mode,
        target_display_index,
        show_help,
    })
}

fn print_usage() {
    println!("DozeWall 后台守护程序 (MVP 1.1 - Windows 硬件屏幕绑定与双模式桌面挂载)");
    println!();
    println!("用法:");
    println!("  dozewalld                           仅探测并列出当前所有物理显示器及硬件身份");
    println!("  dozewalld <图片路径> [选项]          将图片按硬件设备身份绑定到桌面图标后方");
    println!();
    println!("选项:");
    println!("  --fill                              等比居中裁剪铺满屏幕（默认）");
    println!("  --fit                               等比完整居中显示（边缘留纯黑边）");
    println!("  --stretch                           拉伸铺满屏幕");
    println!("  --display <编号>                    仅应用到对应展示编号的屏幕（默认铺满全部屏幕）");
    println!("  -h, --help                          查看帮助说明");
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

    let Some(image_path) = cli.image_path else {
        println!("\n未传入图片路径。提示：传入本地图片路径即可测试桌面夹层挂载（详见 --help）。");
        return ExitCode::SUCCESS;
    };

    // 将面向人类易读的展示序号解析为稳定的硬件设备身份 DisplayId，且单屏失败不中断其他屏幕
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

    let asset = WallpaperAsset {
        path: image_path,
        kind: WallpaperKind::StaticImage,
        scale_mode: cli.scale_mode,
    };

    let mut mounted_count = 0usize;
    for (idx, id) in target_ids {
        match coordinator.handle_command(UiToDaemonCommand::SetWallpaper {
            display_id: id.clone(),
            asset: asset.clone(),
        }) {
            DaemonResponse::Ack => {
                mounted_count += 1;
            }
            DaemonResponse::Error { reason } => {
                eprintln!("屏幕 #{idx} ({id}) 挂载壁纸失败: {reason}");
            }
            DaemonResponse::Status { .. } => {}
        }
    }

    if mounted_count == 0 {
        eprintln!("所有目标屏幕均挂载失败，已取消后台驻留。");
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
    println!(
        "壁纸已绑定到 {mounted_count} 块屏幕（缩放模式: {:?}）。按 Ctrl + C 可卸载并恢复原系统桌面。",
        cli.scale_mode
    );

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
    });

    let _ = coordinator.handle_command(UiToDaemonCommand::ShutdownDaemon);

    if let Err(err) = loop_res {
        eprintln!("事件循环异常退出: {err}");
        return ExitCode::FAILURE;
    }

    println!("已卸载壁纸并恢复系统默认桌面。");
    ExitCode::SUCCESS
}
