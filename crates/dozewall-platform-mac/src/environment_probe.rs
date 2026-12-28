//! macOS 环境感知模块：免录屏权限的窗口遮挡网格计算、全屏应用/游戏探测、锁屏与低电量模式感知。
//!
//! 隐私与权限设计：
//! - `CGWindowListCopyWindowInfo` 查询窗口矩形与层级（`kCGWindowLayer == 0`）不需要“屏幕录制”权限；
//! - 锁屏通过分布式通知 `com.apple.screenIsLocked` / `com.apple.screenIsUnlocked` 事件驱动维护；
//! - 电池省电直接读取 `NSProcessInfo.processInfo.isLowPowerModeEnabled`（零轮询开销）。

#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "macos")]
use std::time::Instant;

#[cfg(target_os = "macos")]
use dozewall_core::debounce::FullscreenDebouncer;
#[cfg(any(target_os = "macos", test))]
use dozewall_core::model::DisplayBounds;
use dozewall_core::model::{DisplayEnvironment, DisplayInfo, SystemEnvironment};
use dozewall_core::traits::{EnvironmentProbe, PlatformError};

/// 全局锁屏/息屏事件状态（由 macOS 分布式通知实时更新）。
#[cfg(target_os = "macos")]
static SCREEN_LOCKED_OR_ASLEEP: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
pub(crate) fn set_screen_locked_or_asleep(locked: bool) {
    SCREEN_LOCKED_OR_ASLEEP.store(locked, Ordering::SeqCst);
}

/// 分屏 16×9 采样网格列/行数（与 Windows 端判定阈值完全一致，避免菜单栏或 Dock 误判遮挡）。
#[cfg(any(target_os = "macos", test))]
const GRID_COLS: usize = 16;
#[cfg(any(target_os = "macos", test))]
const GRID_ROWS: usize = 9;
#[cfg(any(target_os = "macos", test))]
const OCCLUSION_THRESHOLD: f32 = 0.95;

/// 参与单屏遮挡评估的普通应用窗口快照。
#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VisibleAppWindow {
    pub bounds: DisplayBounds,
    #[allow(dead_code)]
    pub owner_pid: i32,
}

/// 纯函数评估指定显示器是否被遮挡或被全屏应用/游戏独占。
#[cfg(any(target_os = "macos", test))]
pub(crate) fn evaluate_display_occlusion(
    display_bounds: DisplayBounds,
    windows: &[VisibleAppWindow],
) -> DisplayEnvironment {
    if display_bounds.width == 0 || display_bounds.height == 0 || windows.is_empty() {
        return DisplayEnvironment::default();
    }

    let d_left = display_bounds.x;
    let d_top = display_bounds.y;
    let d_right = d_left.saturating_add(display_bounds.width as i32);
    let d_bottom = d_top.saturating_add(display_bounds.height as i32);

    // 1. 若存在单个应用窗口在 macOS 全屏 Space 或无边框全屏游戏下完全覆盖当前屏幕（容差 4pt），判定为全屏独占
    for w in windows {
        let w_right = w.bounds.x.saturating_add(w.bounds.width as i32);
        let w_bottom = w.bounds.y.saturating_add(w.bounds.height as i32);
        let covers_full = w.bounds.x <= d_left + 4
            && w.bounds.y <= d_top + 4
            && w_right >= d_right - 4
            && w_bottom >= d_bottom - 4;
        if covers_full {
            return DisplayEnvironment {
                is_occluded: true,
                has_fullscreen_game: true,
            };
        }
    }

    // 2. 16×9 网格采样覆盖率：跳过顶部菜单栏（约 28pt）区域外的内容覆盖 ≥ 95% 时暂停视频解码
    let total_cells = GRID_COLS * GRID_ROWS;
    let mut covered_cells = 0usize;
    let usable_top = d_top + 28.min((display_bounds.height / 10) as i32);
    let usable_h = (d_bottom - usable_top).max(1);

    for row in 0..GRID_ROWS {
        let py = usable_top + ((row as i32 * 2 + 1) * usable_h) / (GRID_ROWS as i32 * 2);
        for col in 0..GRID_COLS {
            let px = d_left
                + ((col as i32 * 2 + 1) * display_bounds.width as i32) / (GRID_COLS as i32 * 2);
            let hit = windows.iter().any(|w| {
                let wr = w.bounds.x.saturating_add(w.bounds.width as i32);
                let wb = w.bounds.y.saturating_add(w.bounds.height as i32);
                px >= w.bounds.x && px < wr && py >= w.bounds.y && py < wb
            });
            if hit {
                covered_cells += 1;
            }
        }
    }

    let ratio = covered_cells as f32 / total_cells as f32;
    DisplayEnvironment {
        is_occluded: ratio >= OCCLUSION_THRESHOLD,
        has_fullscreen_game: false,
    }
}

/// macOS 环境探测器。
#[derive(Default)]
pub struct MacEnvironmentProbe {
    #[cfg(target_os = "macos")]
    fullscreen_debouncer: FullscreenDebouncer,
}

impl MacEnvironmentProbe {
    pub fn new() -> Self {
        Self::default()
    }
}

impl EnvironmentProbe for MacEnvironmentProbe {
    fn sample_system_environment(&mut self) -> Result<SystemEnvironment, PlatformError> {
        #[cfg(target_os = "macos")]
        {
            let is_battery_saver_active = mac_impl::is_low_power_mode_enabled();
            let is_session_locked_or_display_off = SCREEN_LOCKED_OR_ASLEEP.load(Ordering::SeqCst);
            Ok(SystemEnvironment {
                is_session_locked_or_display_off,
                is_battery_saver_active,
            })
        }

        #[cfg(not(target_os = "macos"))]
        {
            Ok(SystemEnvironment::default())
        }
    }

    fn sample_display_environment(
        &mut self,
        display: &DisplayInfo,
    ) -> Result<DisplayEnvironment, PlatformError> {
        #[cfg(target_os = "macos")]
        {
            let windows = mac_impl::enumerate_normal_layer_windows();
            let mut env = evaluate_display_occlusion(display.bounds, &windows);
            // 持续全屏达到 2 秒才上报深度休眠（期间仍保持 is_occluded = true 暂停解码，避免瞬时遮罩误拆窗）
            env.has_fullscreen_game = self.fullscreen_debouncer.observe(
                &display.id,
                env.has_fullscreen_game,
                Instant::now(),
            );
            Ok(env)
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = display;
            Ok(DisplayEnvironment::default())
        }
    }
}

#[cfg(target_os = "macos")]
mod mac_impl {
    use std::ffi::c_void;

    use dozewall_core::model::DisplayBounds;
    use objc2_core_foundation::{
        CFArray, CFDictionary, CFNumber, CFNumberType, CFRetained, CFString,
    };
    use objc2_core_graphics::{
        CGWindowListCopyWindowInfo, CGWindowListOption, kCGNullWindowID, kCGWindowAlpha,
        kCGWindowBounds, kCGWindowLayer, kCGWindowOwnerPID,
    };
    use objc2_foundation::NSProcessInfo;

    use super::VisibleAppWindow;

    pub(super) fn is_low_power_mode_enabled() -> bool {
        let info = NSProcessInfo::processInfo();
        info.isLowPowerModeEnabled()
    }

    unsafe fn dict_get_i32(dict: &CFDictionary, key: &CFString) -> Option<i32> {
        let key_ptr: *const CFString = key;
        let val_ptr = unsafe { dict.value(key_ptr.cast::<c_void>()) };
        if val_ptr.is_null() {
            return None;
        }
        let num = unsafe { &*(val_ptr.cast::<CFNumber>()) };
        let mut out = 0i32;
        let ok = unsafe { num.value(CFNumberType::SInt32Type, (&raw mut out).cast::<c_void>()) };
        ok.then_some(out)
    }

    unsafe fn dict_get_f64(dict: &CFDictionary, key: &CFString) -> Option<f64> {
        let key_ptr: *const CFString = key;
        let val_ptr = unsafe { dict.value(key_ptr.cast::<c_void>()) };
        if val_ptr.is_null() {
            return None;
        }
        let num = unsafe { &*(val_ptr.cast::<CFNumber>()) };
        let mut out = 0f64;
        let ok = unsafe { num.value(CFNumberType::Float64Type, (&raw mut out).cast::<c_void>()) };
        ok.then_some(out)
    }

    unsafe fn dict_get_bounds(dict: &CFDictionary) -> Option<DisplayBounds> {
        let key_ptr: *const CFString = unsafe { kCGWindowBounds };
        let val_ptr = unsafe { dict.value(key_ptr.cast::<c_void>()) };
        if val_ptr.is_null() {
            return None;
        }
        let bounds_dict = unsafe { &*(val_ptr.cast::<CFDictionary>()) };
        let k_x = CFString::from_static_str("X");
        let k_y = CFString::from_static_str("Y");
        let k_w = CFString::from_static_str("Width");
        let k_h = CFString::from_static_str("Height");
        let x = unsafe { dict_get_f64(bounds_dict, &k_x)? };
        let y = unsafe { dict_get_f64(bounds_dict, &k_y)? };
        let w = unsafe { dict_get_f64(bounds_dict, &k_w)? };
        let h = unsafe { dict_get_f64(bounds_dict, &k_h)? };
        if w <= 1.0 || h <= 1.0 {
            return None;
        }
        Some(DisplayBounds {
            x: x.round() as i32,
            y: y.round() as i32,
            width: w.round() as u32,
            height: h.round() as u32,
        })
    }

    /// 枚举当前桌面层级（`layer == 0`）上所有非透明应用窗口矩形，跳过本进程窗口。
    pub(super) fn enumerate_normal_layer_windows() -> Vec<VisibleAppWindow> {
        let self_pid = std::process::id() as i32;
        let options = CGWindowListOption::OptionOnScreenOnly
            | CGWindowListOption::ExcludeDesktopElements;
        let Some(raw_arr): Option<CFRetained<CFArray>> =
            CGWindowListCopyWindowInfo(options, kCGNullWindowID)
        else {
            return Vec::new();
        };

        let count = raw_arr.count();
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let ptr = unsafe { raw_arr.value_at_index(i) };
            if ptr.is_null() {
                continue;
            }
            let dict = unsafe { &*(ptr.cast::<CFDictionary>()) };
            let layer = unsafe { dict_get_i32(dict, kCGWindowLayer) }.unwrap_or(-1);
            if layer != 0 {
                continue;
            }
            let owner_pid = unsafe { dict_get_i32(dict, kCGWindowOwnerPID) }.unwrap_or(0);
            if owner_pid == self_pid || owner_pid <= 0 {
                continue;
            }
            let alpha = unsafe { dict_get_f64(dict, kCGWindowAlpha) }.unwrap_or(1.0);
            if alpha <= 0.05 {
                continue;
            }
            if let Some(bounds) = unsafe { dict_get_bounds(dict) } {
                // 跳过细窄顶部栏或极小悬浮控件
                if bounds.height <= 40 || bounds.width <= 40 {
                    continue;
                }
                out.push(VisibleAppWindow { bounds, owner_pid });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_window_triggers_zero_vram_suspend_without_affecting_sibling() {
        let primary = DisplayBounds {
            x: 0,
            y: 0,
            width: 1512,
            height: 982,
        };
        let secondary = DisplayBounds {
            x: 1512,
            y: 0,
            width: 2560,
            height: 1440,
        };
        let windows = [VisibleAppWindow {
            bounds: primary,
            owner_pid: 4242,
        }];

        let p_env = evaluate_display_occlusion(primary, &windows);
        assert!(p_env.is_occluded);
        assert!(p_env.has_fullscreen_game);

        let s_env = evaluate_display_occlusion(secondary, &windows);
        assert!(!s_env.is_occluded);
        assert!(!s_env.has_fullscreen_game);
    }

    #[test]
    fn maximized_window_below_menubar_triggers_occlusion_pause_not_fullscreen() {
        let screen = DisplayBounds {
            x: 0,
            y: 0,
            width: 1512,
            height: 982,
        };
        let windows = [VisibleAppWindow {
            bounds: DisplayBounds {
                x: 0,
                y: 28,
                width: 1512,
                height: 954,
            },
            owner_pid: 1001,
        }];
        let env = evaluate_display_occlusion(screen, &windows);
        assert!(env.is_occluded);
        assert!(!env.has_fullscreen_game);
    }

    #[test]
    fn small_floating_window_never_pauses_wallpaper() {
        let screen = DisplayBounds {
            x: 0,
            y: 0,
            width: 1512,
            height: 982,
        };
        let windows = [VisibleAppWindow {
            bounds: DisplayBounds {
                x: 120,
                y: 120,
                width: 600,
                height: 400,
            },
            owner_pid: 1002,
        }];
        let env = evaluate_display_occlusion(screen, &windows);
        assert!(!env.is_occluded);
        assert!(!env.has_fullscreen_game);
    }
}
