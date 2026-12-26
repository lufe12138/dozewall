use crate::model::{
    DisplayId, DisplayInfo, OperationError, PowerPolicy, RenderState, ResourceState, WallpaperAsset,
};

/// 按需启动的管理界面（`dozewall-ui`）发送给常驻后台（`dozewalld`）的控制指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiToDaemonCommand {
    /// 查询后台当前连接的显示器列表、离线保留配置与各屏幕实际资源状态。
    QueryStatus,
    /// 为指定硬件身份的显示器设置新壁纸。
    SetWallpaper {
        display_id: DisplayId,
        asset: WallpaperAsset,
    },
    /// 清除指定显示器上的自定义壁纸并销毁该屏承载窗口以恢复系统底图。
    ClearWallpaper {
        display_id: DisplayId,
    },
    /// 更新遮挡暂停与电池省电策略。
    UpdatePowerPolicy(PowerPolicy),
    /// 手动暂停或恢复动态壁纸播放（由托盘菜单或管理界面触发，不与自动遮挡检测冲突）。
    SetManualPause(bool),
    /// 请求常驻后台安全退出并清理所有桌面挂载窗口。
    ShutdownDaemon,
}

/// 单块显示器的三类分离状态快照（明确区分“应该显示什么”与“现在实际显示了什么”）。
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// 常驻后台（`dozewalld`）返回给管理界面（`dozewall-ui`）的响应。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonResponse {
    /// 操作成功。
    Ack,
    /// 返回所有在线显示器的完整状态快照、当前策略以及暂时离线但保留了壁纸配置的设备身份列表。
    Status {
        displays: Vec<DisplayStatusSnapshot>,
        offline_configured_displays: Vec<DisplayId>,
        policy: PowerPolicy,
    },
    /// 操作失败及可读原因。
    Error {
        reason: String,
    },
}
