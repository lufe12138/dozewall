use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// 物理显示器的稳定设备身份标识（跨平台统一字符串表示，与主副屏排序及当前坐标无关）。
///
/// - Windows 优先取硬件显示器设备路径（如 `win-path:\\?\display#...`）；
/// - 若虚拟屏幕缺失唯一硬件路径，则标记为不可靠降级标识（如 `win-gdi:\\.\display1`），避免按顺序盲目猜测。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DisplayId(pub String);

impl DisplayId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DisplayId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// 显示器在桌面虚拟坐标系中的位置与物理像素尺寸。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// 显示器描述信息（严格分离“后台稳定硬件身份 `id`”与“面向用户的当前展示序号 `display_index`”）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayInfo {
    /// 后台绑定壁纸分配关系使用的稳定设备身份。
    pub id: DisplayId,
    /// 面向命令行与管理界面展示的易读编号（从 1 开始，随当前拓扑生成，不作为配置主键）。
    pub display_index: u32,
    /// 显示器友好名称（如硬件型号名称）。
    pub name: String,
    /// 当前物理像素边界。
    pub bounds: DisplayBounds,
    /// 当前是否被系统设为主显示器。
    pub is_primary: bool,
    /// 该设备的硬件身份是否稳定可靠（若缺失硬件路径或同型号冲突无法区分则为 `false`，提示用户确认）。
    pub identity_reliable: bool,
}

/// 第一阶段严格限定的轻量级壁纸资源类型（不引入重型网页内核）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WallpaperKind {
    /// 静态图片壁纸（如 PNG / JPEG / BMP / WebP）。
    StaticImage,
    /// 硬件解码动态视频壁纸（如 MP4 / H.264 / HEVC）。
    Video {
        /// 音量百分比（0 表示静音）。
        volume_percent: u8,
    },
}

/// 壁纸画面在屏幕上的填充模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ScaleMode {
    /// 等比裁剪铺满屏幕（默认）。
    #[default]
    Fill,
    /// 等比完整显示（留黑边）。
    Fit,
    /// 拉伸铺满。
    Stretch,
}

/// 单个壁纸用户配置项（回答“用户希望这块屏幕显示什么”）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WallpaperAsset {
    pub path: PathBuf,
    pub kind: WallpaperKind,
    pub scale_mode: ScaleMode,
}

/// 省电与遮挡休眠策略配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerPolicy {
    /// 当单个显示器被普通最大化窗口遮挡时，暂停解码并保留静态帧。
    pub pause_when_occluded: bool,
    /// 当检测到全屏独占游戏或系统锁屏时，深度休眠并彻底释放显存与承载窗口。
    pub release_vram_on_fullscreen_game: bool,
    /// 笔记本使用电池供电或开启系统省电模式时，自动暂停动态视频。
    pub pause_on_battery_saver: bool,
}

impl Default for PowerPolicy {
    fn default() -> Self {
        Self {
            pause_when_occluded: true,
            release_vram_on_fullscreen_game: true,
            pause_on_battery_saver: true,
        }
    }
}

/// 单块显示器上壁纸的目标运行状态（回答“当前环境下应该怎样运行”）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderState {
    /// 桌面可见，硬件解码器正常播放。
    Playing,
    /// 屏幕被普通窗口遮挡或处于电池省电（或静态图片常驻）：保留当前画面帧与承载窗口，零 CPU/GPU 消耗。
    PausedKeepFrame,
    /// 全屏游戏运行或锁屏休眠：释放媒体缓冲并卸载承载窗口以露出系统底图，绝不争抢显卡资源。
    SuspendedZeroVram,
}

/// 标记底层操作失败发生的具体环节，便于界面展示与故障定位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureStep {
    /// 采样系统或显示器环境失败。
    ProbeEnvironment,
    /// 创建或挂载桌面夹层承载窗口失败。
    EnsureHost,
    /// 解码图片或初始化媒体资源失败。
    LoadMedia,
    /// 切换运行状态（播放/暂停/休眠）失败。
    ApplyState,
    /// 释放媒体资源或销毁单屏窗口失败。
    ReleaseResource,
}

/// 记录最近一次单屏操作或自动恢复的错误详情。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationError {
    pub step: FailureStep,
    pub reason: String,
}

/// 单块屏幕壁纸资源的实际可用状态（回答“现在画面是否可用、处于什么生命周期阶段”）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ResourceState {
    /// 资源与承载窗口已释放（如尚未设置壁纸、屏幕离线、或处于深度休眠状态）。
    Released,
    /// 媒体引擎正在异步加载中（供阶段二视频异步加载关联请求编号、忽略过期回调使用）。
    Loading { request_id: u64 },
    /// 画面资源已就绪并实际显示在桌面承载窗口上。
    Ready,
    /// 当前无法建立目标画面，处于待重试或重试耗尽状态。
    Failed {
        error: OperationError,
        /// 已经执行的自动恢复重试次数。
        retry_count: u32,
        /// 是否已达到自动重试次数上限（耗尽后停止定时重试，避免空转占 CPU）。
        retries_exhausted: bool,
    },
}

/// 单块显示器的实时外部环境快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DisplayEnvironment {
    /// 该显示器是否已被普通窗口大面积遮挡（例如遮挡率 >= 95%）。
    pub is_occluded: bool,
    /// 该显示器上是否正在运行全屏独占游戏或 3D 应用。
    pub has_fullscreen_game: bool,
}

/// 系统全局电源与会话环境快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SystemEnvironment {
    /// 系统当前是否处于锁屏或显示器关闭状态。
    pub is_session_locked_or_display_off: bool,
    /// 系统当前是否处于电池省电模式。
    pub is_battery_saver_active: bool,
}
