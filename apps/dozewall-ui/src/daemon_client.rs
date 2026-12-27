//! `dozewall-ui` 与常驻后台守护进程（`dozewalld`）的本地 IPC 客户端与按需拉起封装。

use std::thread;
use std::time::Duration;

use dozewall_core::ipc::{DaemonDiagnostics, DaemonResponse, UiToDaemonCommand};
use dozewall_platform_win::ipc_pipe::send_ipc_command;
use dozewall_platform_win::runtime::spawn_sibling_executable;

const DEFAULT_IPC_TIMEOUT: Duration = Duration::from_secs(4);

/// 向正在运行的 `dozewalld` 发送单条控制指令。
pub fn send_command(cmd: &UiToDaemonCommand) -> Result<DaemonResponse, String> {
    send_ipc_command(cmd, DEFAULT_IPC_TIMEOUT).map_err(|e| e.to_string())
}

/// 尝试获取后台实时诊断与显示器快照；若后台未运行则返回 `Ok(None)`。
pub fn query_live_diagnostics() -> Option<DaemonDiagnostics> {
    match send_command(&UiToDaemonCommand::QueryDiagnostics) {
        Ok(DaemonResponse::Diagnostics(diag)) => Some(diag),
        _ => None,
    }
}

/// 若后台守护未运行，按需静默拉起同目录下的 `dozewalld --restore` 并短时等待管道就绪。
pub fn start_daemon_and_wait() -> Result<Option<DaemonDiagnostics>, String> {
    if let Some(diag) = query_live_diagnostics() {
        return Ok(Some(diag));
    }

    spawn_sibling_executable("dozewalld", &["--restore"]).map_err(|e| e.to_string())?;

    for _ in 0..25 {
        thread::sleep(Duration::from_millis(120));
        if let Some(diag) = query_live_diagnostics() {
            return Ok(Some(diag));
        }
    }

    Err("已尝试启动 dozewalld，但在 3 秒内未检测到后台管道就绪".to_string())
}

/// 打开管理中心时自动确保同版本后台守护就绪（仅 Windows 自动拉起或平滑热替换旧版后台）：
/// - 若后台尚未运行：自动静默启动同目录 `dozewalld.exe --restore`，立刻挂载系统托盘；
/// - 若检测到仍在运行的旧版本 `dozewalld.exe`：先优雅停止旧实例，再无缝拉起当前版本。
pub fn ensure_daemon_ready_for_ui() -> Option<DaemonDiagnostics> {
    let current_ver = env!("CARGO_PKG_VERSION");

    #[cfg(target_os = "windows")]
    {
        if let Some(diag) = query_live_diagnostics() {
            if diag.daemon_version == current_ver {
                return Some(diag);
            }
            // 旧版 dozewalld（例如之前测试遗留的 v0.4.0/v0.4.1）仍在运行，自动平滑替换为当前版本
            let _ = send_command(&UiToDaemonCommand::ShutdownDaemon);
            for _ in 0..15 {
                thread::sleep(Duration::from_millis(100));
                if query_live_diagnostics().is_none() {
                    break;
                }
            }
        }
        start_daemon_and_wait().ok().flatten()
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = current_ver;
        query_live_diagnostics()
    }
}
