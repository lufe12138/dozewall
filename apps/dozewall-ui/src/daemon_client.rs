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
