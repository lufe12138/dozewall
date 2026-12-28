//! `dozewall-platform-win`：Windows 平台底层适配模块。
//!
//! 严格按职责拆分，实现 `dozewall-core` 的跨平台标准接口：
//! - `desktop_host`：CCD 硬件屏幕身份识别与桌面图标后方夹层窗口挂载（兼容传统 `WorkerW` 与 Windows 11 24H2+ `Progman` 分层子窗口）。
//! - `media_renderer`：基于 Windows 内置 WIC 高质量图片缩放渲染与 `IMFMediaEngine` + `DirectComposition` 零拷贝硬件视频解码。
//! - `environment_probe`：分屏网格窗口遮挡检测、全屏游戏识别与电池省电状态采样（阶段三）。
//! - `runtime`：高分屏物理像素感知、COM / Media Foundation 守卫、零轮询系统消息循环与异步媒体通知唤醒。

pub mod autostart;
pub mod credentials;
mod d3d_video;
pub mod desktop_host;
pub mod desktop_icons;
pub mod environment_probe;
pub mod hotkeys;
pub mod ipc_pipe;
pub mod media_renderer;
mod mf_video;
pub mod runtime;
pub mod surface_registry;
pub mod system_wallpaper;
pub mod tray;
pub mod tray_menu;
pub mod video_worker;
mod wic_image;

use desktop_host::WinDesktopLayerHost;
use environment_probe::WinEnvironmentProbe;
use media_renderer::WinMediaRenderer;
use surface_registry::SharedSurfaceRegistry;

/// 创建共享同一窗口表面注册表的 Windows 平台三件套实例。
pub fn create_windows_backend() -> (WinDesktopLayerHost, WinMediaRenderer, WinEnvironmentProbe) {
    let surfaces = SharedSurfaceRegistry::new();
    (
        WinDesktopLayerHost::new(surfaces.clone()),
        WinMediaRenderer::new(surfaces),
        WinEnvironmentProbe::new(),
    )
}
