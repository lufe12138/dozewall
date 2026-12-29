//! 跨平台软件内一键卸载与残留清理模块。
//!
//! - **Windows 安装版**：自动定位同目录标准卸载程序 `unins000.exe` 并拉起官方卸载向导；
//! - **macOS `.app` 应用包**：依次优雅停止 `dozewalld`（恢复原桌面）、移除 `LaunchAgents` 开机自启、
//!   删除钥匙串中的 WebDAV 密码、按用户选择清理 `~/Library/Application Support/DozeWall`（绝不触碰外部自定义壁纸目录），
//!   并通过原生 `NSFileManager` 将 `DozeWall.app` 安全移入废纸篓后退出；
//! - **绿色便携版**：依次优雅停止 `dozewalld`、关闭开机自启、清除凭据与可选本地数据，并打开所在目录便于直接删除。

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(target_os = "windows")]
use std::process::Command;
use std::thread;
use std::time::Duration;

use dozewall_core::config::app_data_dir;
use dozewall_core::ipc::UiToDaemonCommand;
use serde_json::{Value, json};
use tao::event_loop::EventLoopProxy;

use crate::daemon_client::{query_live_diagnostics, send_command};
use crate::library::open_folder_in_file_manager;
use crate::platform::{WEBDAV_CREDENTIAL_TARGET, delete_secret, set_autostart_enabled};
#[cfg(target_os = "macos")]
use crate::platform::move_path_to_trash;
use crate::rpc::UiHostEvent;

/// 若可执行文件位于 macOS 标准 `.app/Contents/MacOS/<bin>` 内，返回外层 `.app` 根目录。
#[cfg(any(target_os = "macos", test))]
pub fn find_macos_app_bundle_root(exe_path: &Path) -> Option<PathBuf> {
    let macos_dir = exe_path.parent()?;
    if macos_dir.file_name().and_then(|n| n.to_str()) != Some("MacOS") {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name().and_then(|n| n.to_str()) != Some("Contents") {
        return None;
    }
    let bundle_root = contents_dir.parent()?;
    if bundle_root
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
    {
        Some(bundle_root.to_path_buf())
    } else {
        None
    }
}

/// 若 Windows 安装目录下存在 Inno Setup 标准卸载程序 `unins000.exe`，返回其路径。
#[cfg(any(target_os = "windows", test))]
pub fn find_windows_uninstaller(exe_path: &Path) -> Option<PathBuf> {
    let candidate = exe_path.parent()?.join("unins000.exe");
    candidate.is_file().then_some(candidate)
}

/// 返回前端用于呈现对应文案的卸载模式标识：`"macos_app_bundle"` | `"windows_installer"` | `"portable"`。
pub fn detect_uninstall_mode() -> &'static str {
    let Ok(exe) = std::env::current_exe() else {
        return "portable";
    };
    #[cfg(target_os = "macos")]
    {
        if find_macos_app_bundle_root(&exe).is_some() {
            return "macos_app_bundle";
        }
        "portable"
    }
    #[cfg(target_os = "windows")]
    {
        if find_windows_uninstaller(&exe).is_some() {
            return "windows_installer";
        }
        "portable"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = exe;
        "portable"
    }
}

/// 优雅停止运行中的 `dozewalld` 并短时等待其卸载壁纸层、恢复桌面图标及清理托盘。
fn stop_daemon_gracefully() {
    if send_command(&UiToDaemonCommand::ShutdownDaemon).is_ok() {
        for _ in 0..15 {
            thread::sleep(Duration::from_millis(100));
            if query_live_diagnostics().is_none() {
                break;
            }
        }
    }
}

/// 安全清理默认应用数据目录（`%APPDATA%\DozeWall` 或 `~/Library/Application Support/DozeWall`），
/// 绝不触碰用户在外部自定义的壁纸存储文件夹；若个别 WebView 缓存文件仍被当前进程占用则宽容跳过，不阻断卸载。
fn remove_app_data_safely(data_dir: &Path) {
    if !data_dir.is_dir() {
        return;
    }
    // 优先清理配置、锁、套接字、缩略图缓存、更新临时目录与默认壁纸目录
    for entry in [
        "config.json",
        "config.json.tmp",
        "dozewalld.lock",
        "dozewalld.sock",
        "cache",
        "logs",
        "updates",
        "wallpapers",
    ] {
        let p = data_dir.join(entry);
        if p.is_dir() {
            let _ = fs::remove_dir_all(&p);
        } else if p.exists() {
            let _ = fs::remove_file(&p);
        }
    }
    // 其余条目（含 webview 缓存）尽力清理，最后尝试移除根目录
    if let Ok(read_dir) = fs::read_dir(data_dir) {
        for item in read_dir.flatten() {
            let p = item.path();
            if p.is_dir() {
                let _ = fs::remove_dir_all(&p);
            } else {
                let _ = fs::remove_file(&p);
            }
        }
    }
    let _ = fs::remove_dir_all(data_dir);
}

fn schedule_ui_exit(proxy: &EventLoopProxy<UiHostEvent>, delay_ms: u64) {
    let proxy_clone = proxy.clone();
    let _ = thread::Builder::new()
        .name("dozewall-uninstall-exit".to_string())
        .spawn(move || {
            thread::sleep(Duration::from_millis(delay_ms));
            let _ = proxy_clone.send_event(UiHostEvent::ExitApp);
        });
}

/// 执行平台适配的一键卸载流程。
pub fn perform_uninstall(
    remove_user_data: bool,
    proxy: &EventLoopProxy<UiHostEvent>,
) -> Result<Value, String> {
    let current_exe =
        std::env::current_exe().map_err(|e| format!("无法获取当前程序路径: {e}"))?;

    // 1. Windows 标准安装版：直接拉起 Inno Setup 官方卸载向导并退出管理界面释放文件锁
    #[cfg(target_os = "windows")]
    if let Some(uninstaller) = find_windows_uninstaller(&current_exe) {
        Command::new(&uninstaller)
            .spawn()
            .map_err(|e| format!("启动 Windows 卸载向导失败: {e}"))?;
        schedule_ui_exit(proxy, 180);
        return Ok(json!({
            "mode": "windows_installer",
            "message": "已启动 Windows 标准卸载向导，管理界面即将自动关闭..."
        }));
    }

    // 2. macOS 标准应用包与双端绿色便携版：先优雅停后台、清自启、清凭据，再按需清数据
    stop_daemon_gracefully();

    let daemon_bin_name = if cfg!(windows) {
        "dozewalld.exe"
    } else {
        "dozewalld"
    };
    let daemon_path = current_exe
        .parent()
        .map(|d| d.join(daemon_bin_name))
        .unwrap_or_else(|| PathBuf::from(daemon_bin_name));
    let _ = set_autostart_enabled(false, &daemon_path);
    let _ = delete_secret(WEBDAV_CREDENTIAL_TARGET);

    if remove_user_data {
        remove_app_data_safely(&app_data_dir());
    }

    // 2a. macOS .app 应用包：通过原生 NSFileManager 将 DozeWall.app 移入废纸篓并退出
    #[cfg(target_os = "macos")]
    if let Some(bundle_root) = find_macos_app_bundle_root(&current_exe) {
        move_path_to_trash(&bundle_root).map_err(|e| {
            format!(
                "已停止后台守护并清理开机自启与凭据，但未能自动将 DozeWall.app 移入废纸篓：{e}。请手动在「应用程序」中将 DozeWall 拖入废纸篓。"
            )
        })?;
        schedule_ui_exit(proxy, 260);
        return Ok(json!({
            "mode": "macos_app_bundle",
            "message": "已恢复原桌面、清除自启与凭据，并将 DozeWall.app 移入废纸篓，程序即将退出..."
        }));
    }

    // 2b. 绿色便携版（Windows .zip / macOS 独立二进制）：打开所在文件夹方便直接删除
    if let Some(dir) = current_exe.parent() {
        let _ = open_folder_in_file_manager(dir);
    }
    schedule_ui_exit(proxy, 350);
    Ok(json!({
        "mode": "portable",
        "message": "已恢复原桌面、关闭开机自启并清理凭据；已打开程序所在目录，界面关闭后直接删除文件夹即可。"
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_windows_uninstaller_only_when_present() {
        let dir = std::env::temp_dir().join(format!("dozewall-win-unins-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let fake_ui = dir.join("dozewall-ui.exe");
        fs::write(&fake_ui, b"").unwrap();
        assert_eq!(find_windows_uninstaller(&fake_ui), None);

        let fake_unins = dir.join("unins000.exe");
        fs::write(&fake_unins, b"").unwrap();
        assert_eq!(find_windows_uninstaller(&fake_ui), Some(fake_unins));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_macos_app_bundle_root_and_rejects_standalone_paths() {
        assert_eq!(
            find_macos_app_bundle_root(Path::new(
                "/Applications/DozeWall.app/Contents/MacOS/dozewall-ui"
            )),
            Some(PathBuf::from("/Applications/DozeWall.app"))
        );
        assert_eq!(
            find_macos_app_bundle_root(Path::new("/Users/lufe/dev/target/release/dozewall-ui")),
            None
        );
        assert_eq!(
            find_macos_app_bundle_root(Path::new("/Applications/DozeWall/Contents/MacOS/dozewall-ui")),
            None
        );
    }

    #[test]
    fn safely_removes_known_app_data_entries() {
        let dir = std::env::temp_dir().join(format!("dozewall-unins-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cache")).unwrap();
        fs::create_dir_all(dir.join("wallpapers")).unwrap();
        fs::write(dir.join("config.json"), b"{}").unwrap();
        fs::write(dir.join("cache/thumb.jpg"), b"123").unwrap();
        fs::write(dir.join("wallpapers/a.jpg"), b"456").unwrap();

        remove_app_data_safely(&dir);
        assert!(!dir.exists());
    }
}
