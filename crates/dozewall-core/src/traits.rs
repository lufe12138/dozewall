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
/// 实现契约：当 `load_wallpaper` 准备新资源失败时，若该显示器原本已有就绪画面，不得破坏旧画面。
pub trait WallpaperRenderer {
    /// 为指定显示器准备并绑定新壁纸资源。
    fn load_wallpaper(
        &mut self,
        display_id: &DisplayId,
        asset: &WallpaperAsset,
    ) -> Result<(), PlatformError>;

    /// 将指定显示器切换到目标运行状态。
    fn apply_render_state(
        &mut self,
        display_id: &DisplayId,
        state: RenderState,
    ) -> Result<(), PlatformError>;

    /// 停止并彻底释放指定显示器的媒体解码缓冲与位图/纹理资源。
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
