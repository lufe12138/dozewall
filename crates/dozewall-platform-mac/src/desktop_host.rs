//! macOS 显示器硬件身份识别与桌面图标底层 `NSWindow` 挂载实现。
//!
//! - 通过 CoreGraphics `CGGetActiveDisplayList` + `CGDisplayCreateUUIDFromDisplayID` 获取稳定物理显示器 UUID；
//! - 将无边框、全 Space 固定、鼠标穿透的 `NSWindow` 置于 `kCGDesktopWindowLevel`（位于系统壁纸之上、桌面图标正下方）；
//! - 支持单屏精细销毁与全量退出恢复，卸载后立即露出 macOS 原生系统壁纸，不残留黑窗。

#[cfg(any(target_os = "macos", test))]
use dozewall_core::model::DisplayBounds;
use dozewall_core::model::{DisplayId, DisplayInfo};
use dozewall_core::traits::{DesktopLayerHost, PlatformError};

use crate::surface_registry::SharedMacSurfaceRegistry;

/// 将 CoreGraphics 左上角原点坐标矩形换算为 AppKit（`NSWindow`）左下角原点坐标系。
#[cfg(any(target_os = "macos", test))]
pub(crate) fn cg_rect_to_ns_rect(cg_bounds: DisplayBounds, primary_height: f64) -> (f64, f64, f64, f64) {
    let x = f64::from(cg_bounds.x);
    let w = f64::from(cg_bounds.width);
    let h = f64::from(cg_bounds.height);
    let y = primary_height - f64::from(cg_bounds.y) - h;
    (x, y, w, h)
}

/// macOS 桌面夹层挂载宿主。
pub struct MacDesktopLayerHost {
    surfaces: SharedMacSurfaceRegistry,
}

impl MacDesktopLayerHost {
    pub fn new(surfaces: SharedMacSurfaceRegistry) -> Self {
        Self { surfaces }
    }

    pub fn desktop_mode_label(&self) -> &'static str {
        "macOS Desktop Window (NSWindow + kCGDesktopWindowLevel)"
    }
}

impl DesktopLayerHost for MacDesktopLayerHost {
    fn list_displays(&self) -> Result<Vec<DisplayInfo>, PlatformError> {
        #[cfg(target_os = "macos")]
        {
            mac_impl::enumerate_displays()
        }

        #[cfg(not(target_os = "macos"))]
        {
            Ok(Vec::new())
        }
    }

    fn is_host_valid(&self, display_id: &DisplayId) -> bool {
        self.surfaces.contains(display_id)
    }

    fn ensure_host_ready(&mut self, display: &DisplayInfo) -> Result<(), PlatformError> {
        #[cfg(target_os = "macos")]
        {
            mac_impl::ensure_window_for_display(&self.surfaces, display)
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = display;
            Err(PlatformError::new("macOS 桌面层仅在 macOS 上可用"))
        }
    }

    fn detach_display(&mut self, display_id: &DisplayId) -> Result<(), PlatformError> {
        if let Some(surface) = self.surfaces.remove(display_id) {
            #[cfg(target_os = "macos")]
            {
                surface.window.orderOut(None);
                surface.window.close();
                objc2_quartz_core::CATransaction::flush();
            }
            #[cfg(not(target_os = "macos"))]
            let _ = surface;
        }
        Ok(())
    }

    fn detach_all(&mut self) -> Result<(), PlatformError> {
        let removed = self.surfaces.drain_all();
        #[cfg(target_os = "macos")]
        {
            for surface in removed {
                surface.window.orderOut(None);
                surface.window.close();
            }
            objc2_quartz_core::CATransaction::flush();
        }
        #[cfg(not(target_os = "macos"))]
        let _ = removed;
        Ok(())
    }
}

impl Drop for MacDesktopLayerHost {
    fn drop(&mut self) {
        let _ = self.detach_all();
    }
}

#[cfg(target_os = "macos")]
mod mac_impl {
    use std::collections::HashMap;

    use dozewall_core::model::{DisplayBounds, DisplayId, DisplayInfo};
    use dozewall_core::traits::PlatformError;
    use objc2::rc::Retained;
    use objc2::{MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{
        NSBackingStoreType, NSColor, NSScreen, NSWindow, NSWindowCollectionBehavior,
        NSWindowStyleMask,
    };
    use objc2_core_foundation::CFUUID;
    use objc2_core_graphics::{
        CGDirectDisplayID, CGDisplayBounds, CGDisplayIsMain, CGError, CGGetActiveDisplayList,
        CGMainDisplayID, CGWindowLevelForKey, CGWindowLevelKey,
    };
    use objc2_foundation::{NSNumber, NSPoint, NSRect, NSSize, NSString};

    use super::cg_rect_to_ns_rect;
    use crate::surface_registry::{MacDesktopSurface, SharedMacSurfaceRegistry};

    #[link(name = "ColorSync", kind = "framework")]
    unsafe extern "C" {
        fn CGDisplayCreateUUIDFromDisplayID(display: CGDirectDisplayID) -> *const CFUUID;
    }

    fn display_uuid_string(cg_id: CGDirectDisplayID) -> Option<String> {
        unsafe {
            let uuid_ptr = CGDisplayCreateUUIDFromDisplayID(cg_id);
            if uuid_ptr.is_null() {
                return None;
            }
            let uuid_cf = objc2_core_foundation::CFRetained::from_raw(
                std::ptr::NonNull::new_unchecked(uuid_ptr.cast_mut()),
            );
            let cf_str = CFUUID::new_string(None, Some(&uuid_cf))?;
            Some(cf_str.to_string())
        }
    }

    fn screen_localized_names(mtm: MainThreadMarker) -> HashMap<u32, String> {
        let mut map = HashMap::new();
        let screens = NSScreen::screens(mtm);
        let key = NSString::from_str("NSScreenNumber");
        for i in 0..screens.count() {
            let screen = screens.objectAtIndex(i);
            let desc = screen.deviceDescription();
            if let Some(obj) = desc.objectForKey(&key)
                && let Ok(num) = obj.downcast::<NSNumber>()
            {
                let id = num.unsignedIntValue();
                let name = screen.localizedName().to_string();
                map.insert(id, name);
            }
        }
        map
    }

    fn active_cg_displays() -> Result<Vec<CGDirectDisplayID>, PlatformError> {
        let mut ids = [0u32; 16];
        let mut count = 0u32;
        let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &raw mut count) };
        if err != CGError::Success {
            return Err(PlatformError::new(format!(
                "CoreGraphics 枚举在线显示器失败 (CGError={:?})",
                err
            )));
        }
        Ok(ids[..(count as usize).min(ids.len())].to_vec())
    }

    pub(super) fn enumerate_displays() -> Result<Vec<DisplayInfo>, PlatformError> {
        let mtm = MainThreadMarker::new()
            .ok_or_else(|| PlatformError::new("macOS 显示器枚举必须在主线程执行"))?;
        let cg_ids = active_cg_displays()?;
        let names = screen_localized_names(mtm);

        struct RawDisplay {
            cg_id: CGDirectDisplayID,
            uuid: Option<String>,
            name: String,
            bounds: DisplayBounds,
            is_primary: bool,
        }

        let mut raw_list = Vec::with_capacity(cg_ids.len());
        for cg_id in cg_ids {
            let b = CGDisplayBounds(cg_id);
            let bounds = DisplayBounds {
                x: b.origin.x.round() as i32,
                y: b.origin.y.round() as i32,
                width: b.size.width.max(1.0).round() as u32,
                height: b.size.height.max(1.0).round() as u32,
            };
            let is_primary = CGDisplayIsMain(cg_id);
            let uuid = display_uuid_string(cg_id);
            let name = names
                .get(&cg_id)
                .cloned()
                .unwrap_or_else(|| format!("Display #{cg_id}"));
            raw_list.push(RawDisplay {
                cg_id,
                uuid,
                name,
                bounds,
                is_primary,
            });
        }

        // 主屏排第一，其余按左→右、上→下稳定排序生成友好展示编号
        raw_list.sort_by(|a, b| {
            b.is_primary
                .cmp(&a.is_primary)
                .then_with(|| a.bounds.x.cmp(&b.bounds.x))
                .then_with(|| a.bounds.y.cmp(&b.bounds.y))
                .then_with(|| a.cg_id.cmp(&b.cg_id))
        });

        let mut displays = Vec::with_capacity(raw_list.len());
        for (idx, item) in raw_list.into_iter().enumerate() {
            let (id, identity_reliable) = match item.uuid {
                Some(uuid) if !uuid.is_empty() => (DisplayId::new(format!("mac-uuid:{uuid}")), true),
                _ => (DisplayId::new(format!("mac-cgid:{}", item.cg_id)), false),
            };
            displays.push(DisplayInfo {
                id,
                display_index: (idx + 1) as u32,
                name: item.name,
                bounds: item.bounds,
                is_primary: item.is_primary,
                identity_reliable,
            });
        }
        Ok(displays)
    }

    pub(super) fn ensure_window_for_display(
        surfaces: &SharedMacSurfaceRegistry,
        display: &DisplayInfo,
    ) -> Result<(), PlatformError> {
        let mtm = MainThreadMarker::new()
            .ok_or_else(|| PlatformError::new("macOS 桌面窗口挂载必须在主线程执行"))?;
        let main_id = CGMainDisplayID();
        let primary_height = CGDisplayBounds(main_id).size.height;
        let (nx, ny, nw, nh) = cg_rect_to_ns_rect(display.bounds, primary_height);
        let ns_rect = NSRect::new(NSPoint::new(nx, ny), NSSize::new(nw, nh));

        // 若该屏已有挂载窗口，直接同步位置与尺寸并置顶到桌面层，无需重建
        if let Some(()) = surfaces.with_surface_mut(&display.id, |surf| {
            surf.bounds = display.bounds;
            surf.window.setFrame_display(ns_rect, true);
            if let Some(view) = surf.window.contentView()
                && let Some(layer) = view.layer()
            {
                let view_bounds = view.bounds();
                layer.setFrame(view_bounds);
                if let Some(sublayers) = unsafe { layer.sublayers() } {
                    for i in 0..sublayers.count() {
                        sublayers.objectAtIndex(i).setFrame(view_bounds);
                    }
                }
            }
            surf.window.orderFrontRegardless();
        }) {
            return Ok(());
        }

        let window: Retained<NSWindow> = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                ns_rect,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };

        // 挂载在系统壁纸之上（DesktopWindow + 1）、严格位于桌面图标层（DesktopIconWindow = +20）之下
        let desktop_level =
            CGWindowLevelForKey(CGWindowLevelKey::DesktopWindowLevelKey) as isize + 1;
        window.setLevel(desktop_level);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        window.setIgnoresMouseEvents(true);
        window.setHasShadow(false);
        window.setOpaque(true);
        window.setBackgroundColor(Some(&NSColor::blackColor()));
        unsafe { window.setReleasedWhenClosed(false) };

        if let Some(content_view) = window.contentView() {
            content_view.setWantsLayer(true);
        }

        window.orderFrontRegardless();

        surfaces.insert(MacDesktopSurface {
            display_id: display.id.clone(),
            bounds: display.bounds,
            window,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_cg_top_left_rects_to_appkit_bottom_left_across_monitors() {
        // 主屏 1512x982 位于 (0,0)，AppKit 原点位于主屏左下角 -> y = 0
        assert_eq!(
            cg_rect_to_ns_rect(
                DisplayBounds {
                    x: 0,
                    y: 0,
                    width: 1512,
                    height: 982
                },
                982.0
            ),
            (0.0, 0.0, 1512.0, 982.0)
        );
        // 上方外接 2560x1440 屏在 CG 中 y = -1440 -> AppKit 中 y = 982 - (-1440) - 1440 = 982
        assert_eq!(
            cg_rect_to_ns_rect(
                DisplayBounds {
                    x: -500,
                    y: -1440,
                    width: 2560,
                    height: 1440
                },
                982.0
            ),
            (-500.0, 982.0, 2560.0, 1440.0)
        );
    }
}
