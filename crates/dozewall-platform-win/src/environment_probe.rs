//! Windows 分屏网格窗口遮挡、单屏全屏游戏识别、锁屏与电池省电状态探测器（MVP 3 / P1-3）。
//!
//! 设计要点：
//! - 通过单次 `EnumWindows` 采集全桌面可见顶层窗口快照，同一巡检轮次内跨多块显示器共享，开销极低；
//! - 使用 `DWMWA_CLOAKED` 过滤隐藏 UWP 应用与其他虚拟桌面窗口，使用 `DWMWA_EXTENDED_FRAME_BOUNDS` 剔除 Win10/11 透明阴影边距；
//! - 自动跳过系统桌面/任务栏、工具浮窗（`WS_EX_TOOLWINDOW`）、透明鼠标穿透层以及本进程自身窗口，避免第三方透明顶栏或挂件误触发暂停；
//! - 严格按单块屏幕覆盖比例计算网格遮挡（>= 95% 触发暂停保帧）与全屏游戏归属（覆盖该屏幕 >= 98% 且满足全屏/无边框条件才让该屏深度休眠，绝不误伤可见副屏）。

#[cfg(target_os = "windows")]
use dozewall_core::debounce::FullscreenDebouncer;
use dozewall_core::model::{DisplayBounds, DisplayEnvironment, DisplayInfo, SystemEnvironment};
use dozewall_core::traits::{EnvironmentProbe, PlatformError};

#[cfg(target_os = "windows")]
use std::ffi::c_void;
#[cfg(target_os = "windows")]
use std::time::{Duration, Instant};

#[cfg(target_os = "windows")]
use crate::runtime::is_session_locked;

#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
#[cfg(target_os = "windows")]
use windows::Win32::System::Threading::GetCurrentProcessId;
#[cfg(target_os = "windows")]
use windows::Win32::UI::Shell::{
    QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
};
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetForegroundWindow,
    GetLayeredWindowAttributes, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, LWA_ALPHA, WS_CAPTION, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT,
};
#[cfg(target_os = "windows")]
use windows::core::BOOL;

/// 每块屏幕网格遮挡采样的水平与垂直格数（12 x 8 = 96 格，刚好放进两个 u64 位掩码，零堆分配）。
const GRID_COLS: u32 = 12;
const GRID_ROWS: u32 = 8;
/// 窗口遮挡面积达到或超过 95% 视为桌面被盖住，触发暂停保帧（单任务栏约占 3%，普通最大化窗口可达 96%~100%）。
const OCCLUSION_THRESHOLD: f32 = 0.95;
/// 全屏应用/游戏需覆盖目标显示器物理面积 >= 98%（连同任务栏区域一起覆盖，区别于普通最大化窗口）。
const FULLSCREEN_COVERAGE_THRESHOLD: f64 = 0.98;

/// 跨平台可测的矩形像素边界（左闭右开，上闭下开）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WindowRectPx {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// 单个有效顶层可见窗口的几何与属性摘要。
#[derive(Debug, Clone, Copy)]
pub(crate) struct VisibleWindowSnapshot {
    pub rect: WindowRectPx,
    pub has_caption: bool,
    pub is_foreground: bool,
}

/// 计算一组可见窗口对指定显示器的网格遮挡比例（`0.0..=1.0`）。
pub(crate) fn compute_grid_occlusion_ratio(
    monitor: DisplayBounds,
    windows: &[VisibleWindowSnapshot],
) -> f32 {
    if monitor.width == 0 || monitor.height == 0 || windows.is_empty() {
        return 0.0;
    }

    let total_cells = (GRID_COLS * GRID_ROWS) as usize;
    let mut covered_bits = [0u64; 2];

    for win in windows {
        let inter_left = win.rect.left.max(monitor.x);
        let inter_top = win.rect.top.max(monitor.y);
        let inter_right = win.rect.right.min(monitor.x + monitor.width as i32);
        let inter_bottom = win.rect.bottom.min(monitor.y + monitor.height as i32);
        if inter_right <= inter_left || inter_bottom <= inter_top {
            continue;
        }

        for row in 0..GRID_ROWS {
            let cy = monitor.y + (((u64::from(row) * 2 + 1) * u64::from(monitor.height)) / u64::from(GRID_ROWS * 2)) as i32;
            if cy < inter_top || cy >= inter_bottom {
                continue;
            }
            for col in 0..GRID_COLS {
                let cx = monitor.x + (((u64::from(col) * 2 + 1) * u64::from(monitor.width)) / u64::from(GRID_COLS * 2)) as i32;
                if cx >= inter_left && cx < inter_right {
                    let idx = (row * GRID_COLS + col) as usize;
                    covered_bits[idx / 64] |= 1u64 << (idx % 64);
                }
            }
        }
    }

    let covered = (covered_bits[0].count_ones() + covered_bits[1].count_ones()) as usize;
    covered as f32 / total_cells as f32
}

/// 判断给定窗口列表里是否存在归属于该显示器的全屏游戏或全屏独占应用（对应 P1-3 分屏判定规则）。
pub(crate) fn detect_fullscreen_game_on_monitor(
    monitor: DisplayBounds,
    windows: &[VisibleWindowSnapshot],
    quns_fullscreen_hint: bool,
) -> bool {
    let monitor_area = u64::from(monitor.width) * u64::from(monitor.height);
    if monitor_area == 0 {
        return false;
    }

    for win in windows {
        if !win.is_foreground {
            continue;
        }

        let inter_left = win.rect.left.max(monitor.x);
        let inter_top = win.rect.top.max(monitor.y);
        let inter_right = win.rect.right.min(monitor.x + monitor.width as i32);
        let inter_bottom = win.rect.bottom.min(monitor.y + monitor.height as i32);
        if inter_right <= inter_left || inter_bottom <= inter_top {
            continue;
        }

        let inter_area = (inter_right - inter_left) as u64 * (inter_bottom - inter_top) as u64;
        let coverage = inter_area as f64 / monitor_area as f64;
        if coverage < FULLSCREEN_COVERAGE_THRESHOLD {
            continue;
        }

        // 1. Windows 通知状态明确报告全屏 D3D/忙碌，且前台窗口确实铺满了这块物理屏幕；
        // 2. 或前台窗口为无标题栏（无 WS_CAPTION）的无边框全屏模式且完整覆盖整块屏幕（含任务栏）。
        if quns_fullscreen_hint || !win.has_caption {
            return true;
        }
    }

    false
}

/// 综合计算单块显示器的环境快照（纯函数，便于离线单元测试与跨平台复用）。
pub(crate) fn evaluate_display_environment(
    monitor: DisplayBounds,
    windows: &[VisibleWindowSnapshot],
    quns_fullscreen_hint: bool,
) -> DisplayEnvironment {
    let has_fullscreen_game =
        detect_fullscreen_game_on_monitor(monitor, windows, quns_fullscreen_hint);
    let is_occluded = if has_fullscreen_game {
        true
    } else {
        compute_grid_occlusion_ratio(monitor, windows) >= OCCLUSION_THRESHOLD
    };

    DisplayEnvironment {
        is_occluded,
        has_fullscreen_game,
    }
}

/// Windows 屏幕遮挡、全屏游戏与系统电源/锁屏环境探测器。
#[derive(Debug, Default)]
pub struct WinEnvironmentProbe {
    #[cfg(target_os = "windows")]
    cached_windows: Vec<VisibleWindowSnapshot>,
    #[cfg(target_os = "windows")]
    cached_quns_fullscreen: bool,
    #[cfg(target_os = "windows")]
    last_window_scan: Option<Instant>,
    #[cfg(target_os = "windows")]
    fullscreen_debouncer: FullscreenDebouncer,
}

impl WinEnvironmentProbe {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(target_os = "windows")]
    fn refresh_window_snapshot(&mut self) {
        self.cached_windows.clear();
        self.cached_quns_fullscreen = query_quns_fullscreen_hint();
        collect_visible_windows(&mut self.cached_windows);
        self.last_window_scan = Some(Instant::now());
    }

    #[cfg(target_os = "windows")]
    fn ensure_fresh_window_snapshot(&mut self) {
        let stale = self
            .last_window_scan
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(120));
        if stale {
            self.refresh_window_snapshot();
        }
    }
}

impl EnvironmentProbe for WinEnvironmentProbe {
    fn sample_system_environment(&mut self) -> Result<SystemEnvironment, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            // 每轮调度器巡检都先采样系统环境，顺手刷新一次全桌面可见窗口快照，供后续多块屏幕共享复用
            self.refresh_window_snapshot();

            let is_session_locked_or_display_off = is_session_locked();
            let mut power = SYSTEM_POWER_STATUS::default();
            let is_battery_saver_active = unsafe {
                GetSystemPowerStatus(&raw mut power).is_ok() && power.SystemStatusFlag == 1
            };

            Ok(SystemEnvironment {
                is_session_locked_or_display_off,
                is_battery_saver_active,
            })
        }

        #[cfg(not(target_os = "windows"))]
        {
            Ok(SystemEnvironment::default())
        }
    }

    fn sample_display_environment(
        &mut self,
        display: &DisplayInfo,
    ) -> Result<DisplayEnvironment, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            self.ensure_fresh_window_snapshot();
            let mut env = evaluate_display_environment(
                display.bounds,
                &self.cached_windows,
                self.cached_quns_fullscreen,
            );
            // 持续全屏达到 2 秒才上报深度休眠（期间仍保持 is_occluded = true 暂停解码，避免瞬时遮罩误拆窗）
            env.has_fullscreen_game = self.fullscreen_debouncer.observe(
                &display.id,
                env.has_fullscreen_game,
                Instant::now(),
            );
            Ok(env)
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = (
                display,
                evaluate_display_environment(
                    DisplayBounds {
                        x: 0,
                        y: 0,
                        width: 0,
                        height: 0,
                    },
                    &[],
                    false,
                ),
            );
            Ok(DisplayEnvironment::default())
        }
    }
}

#[cfg(target_os = "windows")]
fn query_quns_fullscreen_hint() -> bool {
    unsafe {
        matches!(
            SHQueryUserNotificationState(),
            Ok(QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_BUSY)
        )
    }
}

#[cfg(target_os = "windows")]
struct WindowEnumContext<'a> {
    out: &'a mut Vec<VisibleWindowSnapshot>,
    current_pid: u32,
    foreground_hwnd: HWND,
}

#[cfg(target_os = "windows")]
fn collect_visible_windows(out: &mut Vec<VisibleWindowSnapshot>) {
    let mut ctx = WindowEnumContext {
        out,
        current_pid: unsafe { GetCurrentProcessId() },
        foreground_hwnd: unsafe { GetForegroundWindow() },
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_visible_window_proc),
            LPARAM((&raw mut ctx) as isize),
        );
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn enum_visible_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut WindowEnumContext<'_>) };

    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }

        // 跳过本进程自身窗口（托盘监听窗、壁纸承载窗、弹窗）
        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(hwnd, Some(&raw mut pid));
        if pid == ctx.current_pid {
            return BOOL(1);
        }

        // 跳过被 DWM 隐藏的窗口（包括后台挂起的 UWP 应用与其他虚拟桌面上的窗口）
        let mut cloaked: u32 = 0;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return BOOL(1);
        }

        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        // 跳过工具浮窗与鼠标穿透透明层（如状态栏挂件、FPS 浮层、桌面小部件）
        if (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0)) != 0 {
            return BOOL(1);
        }

        // 跳过高透明度分层窗口
        if (ex_style & WS_EX_LAYERED.0) != 0 {
            let mut alpha = 255u8;
            let mut flags = Default::default();
            if GetLayeredWindowAttributes(hwnd, None, Some(&raw mut alpha), Some(&raw mut flags))
                .is_ok()
                && (flags.0 & LWA_ALPHA.0) != 0
                && alpha < 220
            {
                return BOOL(1);
            }
        }

        // 跳过 Windows 桌面、任务栏与系统壳层窗口
        let mut class_buf = [0u16; 128];
        let class_len = GetClassNameW(hwnd, &mut class_buf);
        if class_len > 0 {
            let class_name = String::from_utf16_lossy(&class_buf[..class_len as usize]);
            if is_ignored_shell_class(&class_name) {
                return BOOL(1);
            }
        }

        // 优先取 DWM 真实视觉边界（去掉 Win10/11 不可见阴影边框），失败时回退 GetWindowRect
        let mut rect = RECT::default();
        let got_dwm_rect = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut rect).cast::<c_void>(),
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok();
        if !got_dwm_rect && GetWindowRect(hwnd, &raw mut rect).is_err() {
            return BOOL(1);
        }

        if rect.right <= rect.left || rect.bottom <= rect.top {
            return BOOL(1);
        }

        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let has_caption = (style & WS_CAPTION.0) == WS_CAPTION.0;

        ctx.out.push(VisibleWindowSnapshot {
            rect: WindowRectPx {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            },
            has_caption,
            is_foreground: hwnd == ctx.foreground_hwnd,
        });
    }

    BOOL(1)
}

#[cfg(target_os = "windows")]
fn is_ignored_shell_class(class_name: &str) -> bool {
    matches!(
        class_name,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "ApplicationManager_ImmersiveShellWindow"
            | "ForegroundStaging"
            | "EdgeUiInputTopWndClass"
            | "NativeHWNDHost"
            | "Windows.UI.Core.CoreWindow"
            | "DozeWallHostCanvas"
            | "DozeWallVideoCanvas"
            | "DozeWallShellWatcher"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor_2k_primary() -> DisplayBounds {
        DisplayBounds {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
        }
    }

    fn monitor_1080p_right() -> DisplayBounds {
        DisplayBounds {
            x: 2560,
            y: 0,
            width: 1920,
            height: 1080,
        }
    }

    #[test]
    fn maximized_app_above_taskbar_triggers_occlusion_not_fullscreen_game() {
        let mon = monitor_2k_primary();
        // 普通最大化窗口：覆盖 2560x1392（底部留出 48px 任务栏），带标准标题栏
        let win = VisibleWindowSnapshot {
            rect: WindowRectPx {
                left: 0,
                top: 0,
                right: 2560,
                bottom: 1392,
            },
            has_caption: true,
            is_foreground: true,
        };

        let env = evaluate_display_environment(mon, &[win], false);
        assert!(env.is_occluded);
        assert!(!env.has_fullscreen_game);
    }

    #[test]
    fn two_side_by_side_tiled_windows_trigger_occlusion_pause() {
        let mon = monitor_2k_primary();
        let left_half = VisibleWindowSnapshot {
            rect: WindowRectPx {
                left: 0,
                top: 0,
                right: 1280,
                bottom: 1392,
            },
            has_caption: true,
            is_foreground: true,
        };
        let right_half = VisibleWindowSnapshot {
            rect: WindowRectPx {
                left: 1280,
                top: 0,
                right: 2560,
                bottom: 1392,
            },
            has_caption: true,
            is_foreground: false,
        };

        let env = evaluate_display_environment(mon, &[left_half, right_half], false);
        assert!(env.is_occluded);
        assert!(!env.has_fullscreen_game);
    }

    #[test]
    fn thin_top_bar_never_triggers_occlusion() {
        let mon = monitor_2k_primary();
        let top_bar = VisibleWindowSnapshot {
            rect: WindowRectPx {
                left: 0,
                top: 0,
                right: 2560,
                bottom: 40,
            },
            has_caption: false,
            is_foreground: false,
        };

        let env = evaluate_display_environment(mon, &[top_bar], false);
        assert!(!env.is_occluded);
        assert!(!env.has_fullscreen_game);
    }

    #[test]
    fn p1_3_fullscreen_game_only_suspends_target_monitor_preserving_sibling() {
        let primary = monitor_2k_primary();
        let secondary = monitor_1080p_right();

        // 无边框或独占全屏游戏仅运行在主屏上（覆盖 2560x1440 全部像素含任务栏）
        let game_on_primary = VisibleWindowSnapshot {
            rect: WindowRectPx {
                left: 0,
                top: 0,
                right: 2560,
                bottom: 1440,
            },
            has_caption: false,
            is_foreground: true,
        };

        let env_primary = evaluate_display_environment(primary, &[game_on_primary], true);
        let env_secondary = evaluate_display_environment(secondary, &[game_on_primary], true);

        assert!(env_primary.has_fullscreen_game);
        assert!(env_primary.is_occluded);
        // 即使全局 QUNS 提示有全屏游戏，未覆盖的副屏绝不能被误判休眠
        assert!(!env_secondary.has_fullscreen_game);
        assert!(!env_secondary.is_occluded);
    }
}
