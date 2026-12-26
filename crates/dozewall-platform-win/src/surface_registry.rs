use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use dozewall_core::model::DisplayId;

#[cfg(target_os = "windows")]
use std::ffi::c_void;
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::HWND;
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Gdi::{DeleteObject, HBITMAP, HGDIOBJ, InvalidateRect, UpdateWindow};
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    GWLP_USERDATA, IsWindow, SW_HIDE, SW_SHOWNA, SetWindowLongPtrW, ShowWindow,
};

/// RAII 托管的 GDI 位图句柄，确保离开作用域时必定调用 `DeleteObject` 释放内存。
#[cfg(target_os = "windows")]
#[derive(Debug)]
pub struct OwnedBitmap(pub HBITMAP);

#[cfg(target_os = "windows")]
impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

/// 单块显示器在目标桌面容器（`Progman` 或顶层 `WorkerW`）中的精确挂载定位锚点。
///
/// 供静态图 GDI 子窗口与动态视频 DirectComposition 无重定向子窗口共享同一坐标与层级基准。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostMountPlacement {
    pub parent_hwnd_raw: isize,
    pub insert_after_hwnd_raw: isize,
    pub client_x: i32,
    pub client_y: i32,
    pub width: u32,
    pub height: u32,
    pub needs_layered_child: bool,
}

/// 单块显示器的底层承载窗口、挂载锚点与当前静态位图记录。
#[derive(Debug)]
pub struct DisplaySurfaceRecord {
    pub hwnd_raw: isize,
    pub placement: HostMountPlacement,
    /// 当前若有已上屏的 DirectComposition 视频子窗口，记录其句柄以便屏幕平移时同步更新坐标。
    pub active_video_hwnd_raw: Option<isize>,
    #[cfg(target_os = "windows")]
    pub bitmap: Option<OwnedBitmap>,
}

/// 在 `WinDesktopLayerHost` 与 `WinMediaRenderer` 之间共享的窗口表面注册表（按稳定硬件 `DisplayId` 索引）。
#[derive(Debug, Clone, Default)]
pub struct SharedSurfaceRegistry {
    inner: Rc<RefCell<HashMap<DisplayId, DisplaySurfaceRecord>>>,
}

impl SharedSurfaceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前是否没有任何已挂载的承载窗口。
    pub fn is_empty(&self) -> bool {
        self.inner.borrow().is_empty()
    }

    /// 注册或更新某块显示器的桌面承载窗口句柄及挂载定位锚点。
    pub fn register_window(&self, display_id: DisplayId, hwnd_raw: isize, placement: HostMountPlacement) {
        let mut map = self.inner.borrow_mut();
        if let Some(existing) = map.get_mut(&display_id) {
            #[cfg(target_os = "windows")]
            if existing.hwnd_raw != hwnd_raw {
                detach_userdata_from_hwnd(existing.hwnd_raw);
                if let Some(bmp) = &existing.bitmap {
                    attach_userdata_to_hwnd(hwnd_raw, bmp.0.0 as isize);
                }
            }
            existing.hwnd_raw = hwnd_raw;
            existing.placement = placement;
        } else {
            map.insert(
                display_id,
                DisplaySurfaceRecord {
                    hwnd_raw,
                    placement,
                    active_video_hwnd_raw: None,
                    #[cfg(target_os = "windows")]
                    bitmap: None,
                },
            );
        }
    }

    /// 查询指定显示器当前的桌面挂载锚点信息。
    pub fn mount_placement(&self, display_id: &DisplayId) -> Option<HostMountPlacement> {
        self.inner.borrow().get(display_id).map(|rec| rec.placement)
    }

    /// 查询指定显示器的承载窗口尺寸与句柄。
    pub fn window_dimensions(&self, display_id: &DisplayId) -> Option<(isize, u32, u32)> {
        let map = self.inner.borrow();
        map.get(display_id)
            .map(|rec| (rec.hwnd_raw, rec.placement.width, rec.placement.height))
    }

    /// 查询指定显示器当前记录的 GDI 承载窗口句柄与可选的活动视频子窗口句柄。
    pub fn window_handles_raw(&self, display_id: &DisplayId) -> Option<(isize, Option<isize>)> {
        self.inner
            .borrow()
            .get(display_id)
            .map(|rec| (rec.hwnd_raw, rec.active_video_hwnd_raw))
    }

    /// 查询指定显示器当前记录的 GDI 承载窗口句柄。
    pub fn window_handle_raw(&self, display_id: &DisplayId) -> Option<isize> {
        self.inner.borrow().get(display_id).map(|rec| rec.hwnd_raw)
    }

    /// 记录或清除当前已上台显示的 DirectComposition 视频子窗口句柄。
    pub fn set_active_video_hwnd(&self, display_id: &DisplayId, video_hwnd_raw: Option<isize>) {
        if let Some(rec) = self.inner.borrow_mut().get_mut(display_id) {
            rec.active_video_hwnd_raw = video_hwnd_raw;
        }
    }

    /// 为指定显示器的 GDI 承载窗口绑定新静态位图、确保其可见并立即触发重绘，旧位图自动安全释放。
    #[cfg(target_os = "windows")]
    pub fn set_bitmap(&self, display_id: &DisplayId, new_bitmap: OwnedBitmap) -> bool {
        let mut map = self.inner.borrow_mut();
        let Some(rec) = map.get_mut(display_id) else {
            return false;
        };

        rec.active_video_hwnd_raw = None;
        let raw_bmp = new_bitmap.0.0 as isize;
        attach_userdata_to_hwnd(rec.hwnd_raw, raw_bmp);
        rec.bitmap = Some(new_bitmap);
        show_and_repaint_window(rec.hwnd_raw);
        true
    }

    /// 当视频窗口成功上屏后，隐藏底层静态图 GDI 窗口并释放静态位图内存（节省 14~32 MiB 像素缓冲）。
    #[cfg(target_os = "windows")]
    pub fn hide_gdi_and_release_bitmap(&self, display_id: &DisplayId) {
        let mut map = self.inner.borrow_mut();
        if let Some(rec) = map.get_mut(display_id) {
            detach_userdata_from_hwnd(rec.hwnd_raw);
            rec.bitmap = None;
            let hwnd = HWND(rec.hwnd_raw as *mut c_void);
            unsafe {
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
        }
    }

    /// 卸载并释放指定显示器的静态位图缓存。
    #[cfg(target_os = "windows")]
    pub fn clear_bitmap(&self, display_id: &DisplayId) {
        let mut map = self.inner.borrow_mut();
        if let Some(rec) = map.get_mut(display_id) {
            detach_userdata_from_hwnd(rec.hwnd_raw);
            rec.bitmap = None;
        }
    }

    /// 移除指定单块显示器的窗口记录与位图，返回其原生窗口句柄供宿主销毁。
    pub fn remove_window(&self, display_id: &DisplayId) -> Option<isize> {
        let mut map = self.inner.borrow_mut();
        let mut rec = map.remove(display_id)?;
        #[cfg(target_os = "windows")]
        {
            detach_userdata_from_hwnd(rec.hwnd_raw);
            rec.bitmap = None;
        }
        #[cfg(not(target_os = "windows"))]
        let _ = &mut rec;
        Some(rec.hwnd_raw)
    }

    /// 取出所有已注册的窗口句柄并清空所有位图缓存（由宿主统一销毁窗口）。
    pub fn drain_all_windows(&self) -> Vec<isize> {
        let mut map = self.inner.borrow_mut();
        let mut handles = Vec::with_capacity(map.len());
        for (_, mut rec) in map.drain() {
            #[cfg(target_os = "windows")]
            {
                detach_userdata_from_hwnd(rec.hwnd_raw);
                rec.bitmap = None;
            }
            #[cfg(not(target_os = "windows"))]
            let _ = &mut rec;
            handles.push(rec.hwnd_raw);
        }
        handles
    }
}

#[cfg(target_os = "windows")]
fn attach_userdata_to_hwnd(hwnd_raw: isize, data: isize) {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, data);
        }
    }
}

#[cfg(target_os = "windows")]
fn detach_userdata_from_hwnd(hwnd_raw: isize) {
    attach_userdata_to_hwnd(hwnd_raw, 0);
}

#[cfg(target_os = "windows")]
fn show_and_repaint_window(hwnd_raw: isize) {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOWNA);
            let _ = InvalidateRect(Some(hwnd), None, false);
            let _ = UpdateWindow(hwnd);
        }
    }
}
