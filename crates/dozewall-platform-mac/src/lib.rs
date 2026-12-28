//! `dozewall-platform-mac`：macOS 原生底层适配模块（Apple Silicon 优先）。
//!
//! 严格实现 `dozewall-core` 的跨平台标准接口，零浏览器内核、零第三方重型解码库：
//! - `desktop_host`：CoreGraphics 稳定硬件显示器 UUID 身份与 `NSWindow` 桌面图标底层挂载（全 Space 固定、鼠标穿透、退出无痕恢复）；
//! - `media_renderer`：静态图片 `NSImage`/`CALayer` 与视频 `AVQueuePlayer + AVPlayerLooper + AVPlayerLayer` 苹果硬件 VideoToolbox 零拷贝循环直出；
//! - `environment_probe`：免录屏权限 `CGWindowListCopyWindowInfo` 分屏网格遮挡探测、全屏应用/锁屏休眠与低电量模式感知；
//! - `tray`：原生 `NSStatusBar` + `NSMenu` 顶部菜单栏状态图标与即时菜单；
//! - `ipc_sock`：Unix 域套接字本地通信 + `dispatch_async` 零轮询唤醒主循环；
//! - `credentials` / `autostart`：macOS 钥匙串与用户级 `LaunchAgents` 静默自启。

pub mod autostart;
pub mod credentials;
pub mod desktop_host;
pub mod environment_probe;
pub mod hotkeys;
pub mod ipc_sock;
pub mod media_renderer;
pub mod runtime;
pub mod surface_registry;
pub mod tray;

use desktop_host::MacDesktopLayerHost;
use environment_probe::MacEnvironmentProbe;
use media_renderer::MacMediaRenderer;
use surface_registry::SharedMacSurfaceRegistry;

/// 创建共享同一桌面窗口注册表的 macOS 平台三件套实例。
pub fn create_macos_backend() -> (MacDesktopLayerHost, MacMediaRenderer, MacEnvironmentProbe) {
    let surfaces = SharedMacSurfaceRegistry::new();
    (
        MacDesktopLayerHost::new(surfaces.clone()),
        MacMediaRenderer::new(surfaces),
        MacEnvironmentProbe::new(),
    )
}
