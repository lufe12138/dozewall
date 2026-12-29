use std::fmt;

use crate::model::{
    DisplayEnvironment, DisplayId, DisplayInfo, RenderState, SystemEnvironment, WallpaperAsset,
};

/// 平台底层统一错误描述。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformError {
    pub message: String,
}

impl PlatformError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for PlatformError {}

/// 壁纸资源加载调用的立即返回结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadOutcome {
    /// 资源已在本次同步调用中准备完成并绑定上屏（如静态图片）。
    ReadyNow,
    /// 资源已提交给媒体引擎异步初始化（如硬件视频流），稍后通过 `RendererAsyncEvent` 携带相同的 `request_id` 报告结果。
    PendingAsync { request_id: u64 },
}

/// 底层媒体引擎异步汇报的事件类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RendererEventKind {
    /// 媒体流已可播放且画面节点已就绪。
    Ready,
    /// 媒体引擎在初始化或播放期间触发了非致命提示（例如自动降级回退引擎），用于写入持久化排障日志。
    Notice { message: String },
    /// 媒体流异步加载或解码期间发生错误。
    Failed { reason: String },
}

/// 底层媒体引擎向后台主循环投递的异步状态通知（携带屏幕硬件身份与请求编号以丢弃已被替换的迟到通知）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RendererAsyncEvent {
    pub display_id: DisplayId,
    pub request_id: u64,
    pub kind: RendererEventKind,
}

/// 桌面夹层挂载宿主接口：负责识别物理显示器身份，并按单块屏幕精细管理桌面图标后方的承载窗口。
pub trait DesktopLayerHost {
    /// 获取当前所有在线物理显示器（携带稳定硬件 `DisplayId` 与当前展示序号 `display_index`）。
    fn list_displays(&self) -> Result<Vec<DisplayInfo>, PlatformError>;

    /// 检查指定显示器的桌面承载窗口当前是否仍然存活且挂载关系有效。
    fn is_host_valid(&self, display_id: &DisplayId) -> bool;

    /// 确保指定显示器的桌面夹层承载窗口已创建且坐标/尺寸对齐。
    fn ensure_host_ready(&mut self, display: &DisplayInfo) -> Result<(), PlatformError>;

    /// 销毁指定单块显示器的桌面承载窗口并露出该屏幕原本的系统桌面底图（不影响其他显示器）。
    fn detach_display(&mut self, display_id: &DisplayId) -> Result<(), PlatformError>;

    /// 卸载所有桌面夹层承载窗口并恢复系统原始桌面。
    fn detach_all(&mut self) -> Result<(), PlatformError>;
}

/// 壁纸硬件渲染接口：负责在指定显示器的承载窗口上准备媒体资源、切换播放状态或彻底释放缓存。
///
/// 实现契约：
/// 1. 当 `load_wallpaper` 同步或异步准备新资源失败时，若该显示器原本已有就绪画面，不得破坏旧画面；
/// 2. 当同一显示器发起新的 `load_wallpaper` 或 `clear_display` 时，底层应立即取消并释放前一次尚未完成的异步加载会话。
pub trait WallpaperRenderer {
    /// 为指定显示器准备新壁纸资源（同步返回 `ReadyNow`，或异步返回 `PendingAsync { request_id }`）。
    fn load_wallpaper(
        &mut self,
        display_id: &DisplayId,
        asset: &WallpaperAsset,
    ) -> Result<LoadOutcome, PlatformError>;

    /// 将指定显示器切换到目标运行状态。
    fn apply_render_state(
        &mut self,
        display_id: &DisplayId,
        state: RenderState,
    ) -> Result<(), PlatformError>;

    /// 停止并彻底释放指定显示器的媒体解码缓冲、异步会话与位图/纹理资源。
    fn clear_display(&mut self, display_id: &DisplayId) -> Result<(), PlatformError>;
}

/// 环境感知接口：负责低开销探测每块显示器的窗口遮挡状态以及系统电源/锁屏状态。
pub trait EnvironmentProbe {
    /// 采样系统全局电源与锁屏状态。
    fn sample_system_environment(&mut self) -> Result<SystemEnvironment, PlatformError>;

    /// 采样指定显示器的窗口遮挡与全屏游戏状态。
    fn sample_display_environment(
        &mut self,
        display: &DisplayInfo,
    ) -> Result<DisplayEnvironment, PlatformError>;
}
