use serde::{Deserialize, Serialize};

use crate::config::DesktopIconPreferences;
use crate::model::{
    DisplayId, DisplayInfo, OperationError, PowerPolicy, RenderState, ResourceState, WallpaperAsset,
};

/// 单条本地进程间通信（IPC）JSON 帧允许的最大字节数（防止异常输入耗尽内存）。
pub const MAX_IPC_LINE_BYTES: usize = 512 * 1024;

/// Windows 命名管道与跨平台本地通信默认标识。
pub const WINDOWS_IPC_PIPE_NAME: &str = r"\\.\pipe\dozewalld-v1";

/// 按需启动的管理界面（`dozewall-ui`）发送给常驻后台（`dozewalld`）的控制指令。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum UiToDaemonCommand {
    /// 轻量连通性心跳检测，验证常驻后台是否存活。
    Ping,
    /// 查询后台当前连接的显示器列表、离线保留配置与各屏幕实际资源状态。
    QueryStatus,
    /// 查询后台实时内存、各屏幕解码子进程显存与最近运行事件流。
    QueryDiagnostics,
    /// 为指定硬件身份的显示器设置新壁纸（并由后台持久化到配置文件）。
    SetWallpaper {
        display_id: DisplayId,
        asset: WallpaperAsset,
    },
    /// 清除指定显示器上的自定义壁纸并销毁该屏承载窗口以恢复系统底图。
    ClearWallpaper {
        display_id: DisplayId,
    },
    /// 更新遮挡暂停与电池省电策略（实时生效并持久化）。
    UpdatePowerPolicy(PowerPolicy),
    /// 手动暂停或恢复动态壁纸播放（由托盘菜单或管理界面触发，不与自动遮挡检测冲突）。
    SetManualPause(bool),
    /// 手动触发桌面夹层窗口重新校准（等价于外壳恢复）。
    ReattachDesktop,
    /// 通知后台重新读取扩展配置（例如启用/停用定时轮播或修改切换周期）。
    ReloadExtensions,
    /// 更新 Windows 本机桌面图标隐藏、双击空白处切换与退出自动恢复偏好（实时生效并持久化）。
    UpdateDesktopIconPreferences(DesktopIconPreferences),
    /// 开关 Windows 本机「静态壁纸同步写入系统桌面（退出自动还原）」偏好（实时生效并持久化）。
    SetStaticSystemWallpaperSync(bool),
    /// 请求常驻后台安全退出并清理所有桌面挂载窗口。
    ShutdownDaemon,
}

/// 单块显示器的三类分离状态快照（明确区分“应该显示什么”与“现在实际显示了什么”）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayStatusSnapshot {
    pub display: DisplayInfo,
    /// 用户配置：用户希望这块屏幕显示什么。
    pub desired_wallpaper: Option<WallpaperAsset>,
    /// 实际画面：屏幕上此刻真正显示着什么（若处于休眠释放或加载失败无画面则为 `None`，若更换失败保留了旧图则为旧图）。
    pub active_wallpaper: Option<WallpaperAsset>,
    /// 目标运行状态：当前环境策略下应该怎样运行。
    pub target_state: RenderState,
    /// 实际资源状态：画面是否就绪、是否已释放、或卡在哪一步等待重试。
    pub resource_state: ResourceState,
    /// 最近一次操作或自动恢复失败的原因（一旦操作成功自动清空）。
    pub last_error: Option<OperationError>,
}

/// 单块屏幕的视频解码子进程实时资源快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayVideoMetrics {
    pub display_id: DisplayId,
    pub display_index: u32,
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

/// 面向界面展示的结构化后台事件条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonEventEntry {
    pub time: String,
    /// 语义色标：`"green"` | `"amber"` | `"blue"` | `"red"`
    pub tone: String,
    pub message: String,
    pub metric: String,
}

/// 常驻后台实时健康体检快照（供“智能休眠”页与诊断面板展示真实数据）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonDiagnostics {
    #[serde(default)]
    pub daemon_version: String,
    #[serde(default)]
    pub tray_icon_active: bool,
    #[serde(default)]
    pub tray_status_note: String,
    pub desktop_mode_label: String,
    pub daemon_private_working_set_bytes: Option<u64>,
    pub daemon_working_set_bytes: u64,
    pub daemon_private_commit_bytes: u64,
    pub manual_paused: bool,
    /// Windows 本机桌面图标当前真实隐藏状态（`None` 表示当前平台不支持或桌面尚未就绪）。
    #[serde(default)]
    pub desktop_icons_hidden: Option<bool>,
    /// 操作系统当前是否处于深色外观模式（供「日夜 / 深浅色自动切换」界面展示实时状态）。
    #[serde(default)]
    pub system_dark_mode: Option<bool>,
    /// 最近一次注册全局快捷键时遇到的冲突或失败提示（空表示全部注册成功或扩展未启用）。
    #[serde(default)]
    pub hotkey_errors: Vec<String>,
    pub policy: PowerPolicy,
    pub displays: Vec<DisplayStatusSnapshot>,
    pub video_metrics: Vec<DisplayVideoMetrics>,
    pub recent_events: Vec<DaemonEventEntry>,
}

/// 常驻后台（`dozewalld`）返回给管理界面（`dozewall-ui`）的响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonResponse {
    /// 操作成功。
    Ack,
    /// 心跳响应，附带后台版本。
    Pong {
        version: String,
    },
    /// 返回所有在线显示器的完整状态快照、当前策略以及暂时离线但保留了壁纸配置的设备身份列表。
    Status {
        displays: Vec<DisplayStatusSnapshot>,
        offline_configured_displays: Vec<DisplayId>,
        policy: PowerPolicy,
    },
    /// 返回后台实时资源占用、视频子进程显存与结构化休眠事件流。
    Diagnostics(DaemonDiagnostics),
    /// 操作失败及可读原因。
    Error {
        reason: String,
    },
}

/// 将任意 IPC 消息序列化为单行换行分隔（JSON Lines）字节流。
pub fn encode_ipc_line<T: Serialize>(value: &T) -> Result<Vec<u8>, String> {
    let mut bytes = serde_json::to_vec(value).map_err(|e| format!("序列化 IPC 消息失败: {e}"))?;
    if bytes.len() + 1 > MAX_IPC_LINE_BYTES {
        return Err(format!(
            "IPC 消息体积超限（{} > {} 字节）",
            bytes.len() + 1,
            MAX_IPC_LINE_BYTES
        ));
    }
    bytes.push(b'\n');
    Ok(bytes)
}

/// 从单行 JSON 文本反序列化 IPC 消息（自动校验最大体积并去除首尾空白）。
pub fn decode_ipc_line<T: for<'de> Deserialize<'de>>(line: &str) -> Result<T, String> {
    if line.len() > MAX_IPC_LINE_BYTES {
        return Err(format!(
            "接收到的 IPC 消息超限（{} > {} 字节）",
            line.len(),
            MAX_IPC_LINE_BYTES
        ));
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err("IPC 消息为空".to_string());
    }
    serde_json::from_str(trimmed).map_err(|e| format!("解析 IPC 消息失败: {e}"))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::model::{ScaleMode, WallpaperKind};

    #[test]
    fn roundtrips_ipc_commands_and_responses_as_json_lines() {
        let cmd = UiToDaemonCommand::SetWallpaper {
            display_id: DisplayId::new(r"win-path:\\?\display#skg2716#uid4352"),
            asset: WallpaperAsset {
                path: PathBuf::from(r"C:\Wallpapers\next.mp4"),
                kind: WallpaperKind::Video { volume_percent: 0 },
                scale_mode: ScaleMode::Fill,
            },
        };
        let encoded = encode_ipc_line(&cmd).expect("encode command");
        assert!(encoded.ends_with(b"\n"));
        let decoded: UiToDaemonCommand =
            decode_ipc_line(std::str::from_utf8(&encoded).unwrap()).expect("decode command");
        assert_eq!(decoded, cmd);

        let resp = DaemonResponse::Pong {
            version: "0.4.0".to_string(),
        };
        let resp_bytes = encode_ipc_line(&resp).expect("encode response");
        let resp_decoded: DaemonResponse =
            decode_ipc_line(std::str::from_utf8(&resp_bytes).unwrap()).expect("decode response");
        assert_eq!(resp_decoded, resp);
    }

    #[test]
    fn rejects_empty_or_oversized_ipc_line() {
        assert!(decode_ipc_line::<UiToDaemonCommand>("   \n").is_err());
        let huge = "x".repeat(MAX_IPC_LINE_BYTES + 16);
        assert!(decode_ipc_line::<UiToDaemonCommand>(&huge).is_err());
    }
}
