//! 跨 `desktop_host` 与 `media_renderer` 共享的 macOS 桌面承载窗口注册表。
//!
//! AppKit 的 `NSWindow` 与 `CALayer` 均由主线程（`MainThreadMarker`）创建与销毁，
//! 本注册表通过 `Rc<RefCell<...>>` 提供零锁开销的主线程共享视图。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use dozewall_core::model::{DisplayBounds, DisplayId};

#[cfg(target_os = "macos")]
use objc2::rc::Retained;
#[cfg(target_os = "macos")]
use objc2_app_kit::NSWindow;

/// 单块物理显示器对应的桌面底层承载窗口表面。
pub struct MacDesktopSurface {
    pub display_id: DisplayId,
    /// CoreGraphics 全局坐标系下的显示器逻辑尺寸与位置。
    pub bounds: DisplayBounds,
    #[cfg(target_os = "macos")]
    pub window: Retained<NSWindow>,
}

/// 在 `MacDesktopLayerHost` 与 `MacMediaRenderer` 之间共享的窗口注册表。
#[derive(Clone, Default)]
pub struct SharedMacSurfaceRegistry {
    inner: Rc<RefCell<HashMap<DisplayId, MacDesktopSurface>>>,
}

impl SharedMacSurfaceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, surface: MacDesktopSurface) {
        self.inner
            .borrow_mut()
            .insert(surface.display_id.clone(), surface);
    }

    pub fn remove(&self, display_id: &DisplayId) -> Option<MacDesktopSurface> {
        self.inner.borrow_mut().remove(display_id)
    }

    pub fn drain_all(&self) -> Vec<MacDesktopSurface> {
        self.inner
            .borrow_mut()
            .drain()
            .map(|(_, v)| v)
            .collect()
    }

    pub fn contains(&self, display_id: &DisplayId) -> bool {
        self.inner.borrow().contains_key(display_id)
    }

    pub fn with_surface<F, R>(&self, display_id: &DisplayId, f: F) -> Option<R>
    where
        F: FnOnce(&MacDesktopSurface) -> R,
    {
        let guard = self.inner.borrow();
        guard.get(display_id).map(f)
    }

    pub fn with_surface_mut<F, R>(&self, display_id: &DisplayId, f: F) -> Option<R>
    where
        F: FnOnce(&mut MacDesktopSurface) -> R,
    {
        let mut guard = self.inner.borrow_mut();
        guard.get_mut(display_id).map(f)
    }
}
