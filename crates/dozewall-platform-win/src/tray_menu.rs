//! 原生 Win32 高分屏自定义托盘浮窗菜单（零 WebView、零 GPU 驱动加载、关闭即销毁 0 MB 常驻）。
//!
//! 视觉与交互设计严格对齐 DozeWall 管理中心：
//! - 实时同步软件「明亮纯白 / 沉静深色 / 跟随系统」主题与 6 套强调色；
//! - Windows 11 原生 DWM 圆角与柔和投影（`DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND`），Windows 10 自动回退 `CS_DROPSHADOW`；
//! - 采用解析式有向距离场（SDF）抗锯齿绘制圆角悬停胶囊、苹果风格切换开关与矢量图标 + 原生 ClearType 微软雅黑排版。

use dozewall_core::config::{AccentColor, ThemeMode};

use crate::tray::TrayMenuAction;

/// 托盘浮窗顶部状态卡片的运行状态色标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayStatusTone {
    Active,
    Paused,
    Idle,
}

/// 渲染托盘浮窗菜单所需的即时运行态快照。
#[derive(Debug, Clone)]
pub struct TrayMenuState {
    pub status_label: String,
    pub memory_badge: String,
    pub version_label: String,
    pub status_tone: TrayStatusTone,
    pub is_manual_paused: bool,
    pub pause_on_occluded: bool,
    pub release_on_game: bool,
    pub desktop_icons_hidden: bool,
    pub theme: ThemeMode,
    pub accent: AccentColor,
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Debug, Clone, Copy)]
enum MenuRowKind {
    PrimaryAction {
        action: TrayMenuAction,
        icon: MenuIcon,
        label: &'static str,
    },
    Action {
        action: TrayMenuAction,
        icon: MenuIcon,
        label: &'static str,
        danger: bool,
    },
    Toggle {
        action: TrayMenuAction,
        label: &'static str,
        checked: bool,
    },
    Divider,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuIcon {
    Manager,
    Pause,
    Play,
    Diagnostics,
    Refresh,
    Quit,
}

#[derive(Debug, Clone, Copy)]
struct MenuRowLayout {
    kind: MenuRowKind,
    top: i32,
    height: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rgb(u8, u8, u8);

impl Rgb {
    #[cfg(target_os = "windows")]
    fn to_colorref(self) -> u32 {
        (self.0 as u32) | ((self.1 as u32) << 8) | ((self.2 as u32) << 16)
    }
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Debug, Clone, Copy)]
struct MenuPalette {
    is_dark: bool,
    bg: Rgb,
    border: Rgb,
    header_bg: Rgb,
    header_border: Rgb,
    hover_bg: Rgb,
    danger_hover_bg: Rgb,
    divider: Rgb,
    text_primary: Rgb,
    text_secondary: Rgb,
    text_tertiary: Rgb,
    accent: Rgb,
    accent_soft_bg: Rgb,
    danger: Rgb,
    status_green: Rgb,
    status_amber: Rgb,
    status_slate: Rgb,
    switch_off_bg: Rgb,
    switch_knob: Rgb,
    badge_bg: Rgb,
}

fn resolve_palette(is_dark: bool, accent: AccentColor) -> MenuPalette {
    let (accent_rgb, accent_soft_bg) = if is_dark {
        match accent {
            AccentColor::Blue => (Rgb(64, 156, 255), Rgb(28, 45, 70)),
            AccentColor::Purple => (Rgb(167, 139, 250), Rgb(44, 34, 68)),
            AccentColor::Pink => (Rgb(244, 114, 182), Rgb(58, 30, 48)),
            AccentColor::Green => (Rgb(52, 211, 153), Rgb(22, 50, 42)),
            AccentColor::Amber => (Rgb(251, 191, 36), Rgb(56, 44, 24)),
            AccentColor::Slate => (Rgb(148, 163, 184), Rgb(36, 43, 56)),
        }
    } else {
        match accent {
            AccentColor::Blue => (Rgb(0, 107, 230), Rgb(232, 242, 255)),
            AccentColor::Purple => (Rgb(124, 58, 237), Rgb(243, 237, 255)),
            AccentColor::Pink => (Rgb(214, 47, 106), Rgb(253, 236, 242)),
            AccentColor::Green => (Rgb(24, 134, 82), Rgb(232, 247, 239)),
            AccentColor::Amber => (Rgb(192, 101, 0), Rgb(254, 243, 230)),
            AccentColor::Slate => (Rgb(71, 85, 105), Rgb(241, 245, 249)),
        }
    };

    if is_dark {
        MenuPalette {
            is_dark: true,
            bg: Rgb(21, 24, 33),
            border: Rgb(46, 53, 68),
            header_bg: Rgb(28, 33, 45),
            header_border: Rgb(43, 50, 66),
            hover_bg: Rgb(36, 42, 57),
            danger_hover_bg: Rgb(52, 25, 33),
            divider: Rgb(39, 45, 60),
            text_primary: Rgb(243, 244, 246),
            text_secondary: Rgb(156, 163, 175),
            text_tertiary: Rgb(107, 114, 128),
            accent: accent_rgb,
            accent_soft_bg,
            danger: Rgb(248, 113, 113),
            status_green: Rgb(52, 211, 153),
            status_amber: Rgb(251, 191, 36),
            status_slate: Rgb(148, 163, 184),
            switch_off_bg: Rgb(58, 66, 84),
            switch_knob: Rgb(248, 250, 252),
            badge_bg: Rgb(38, 45, 62),
        }
    } else {
        MenuPalette {
            is_dark: false,
            bg: Rgb(255, 255, 255),
            border: Rgb(226, 232, 240),
            header_bg: Rgb(247, 249, 252),
            header_border: Rgb(234, 238, 245),
            hover_bg: Rgb(241, 245, 249),
            danger_hover_bg: Rgb(254, 242, 242),
            divider: Rgb(238, 242, 246),
            text_primary: Rgb(17, 24, 39),
            text_secondary: Rgb(100, 116, 139),
            text_tertiary: Rgb(148, 163, 184),
            accent: accent_rgb,
            accent_soft_bg,
            danger: Rgb(220, 38, 38),
            status_green: Rgb(22, 163, 74),
            status_amber: Rgb(217, 119, 6),
            status_slate: Rgb(100, 116, 139),
            switch_off_bg: Rgb(203, 213, 225),
            switch_knob: Rgb(255, 255, 255),
            badge_bg: Rgb(235, 240, 247),
        }
    }
}

const LOGICAL_WIDTH: i32 = 276;
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const LOGICAL_PAD_X: i32 = 10;
const LOGICAL_PAD_TOP: i32 = 10;
const LOGICAL_PAD_BOTTOM: i32 = 8;
const LOGICAL_HEADER_HEIGHT: i32 = 58;
const LOGICAL_HEADER_GAP: i32 = 8;

fn build_menu_layout(state: &TrayMenuState, dpi: u32) -> (i32, i32, Vec<MenuRowLayout>) {
    let s = |v: i32| scale_px(v, dpi);
    let width = s(LOGICAL_WIDTH);
    let mut y = s(LOGICAL_PAD_TOP) + s(LOGICAL_HEADER_HEIGHT) + s(LOGICAL_HEADER_GAP);

    let pause_label = if state.is_manual_paused {
        "恢复壁纸播放"
    } else {
        "暂停壁纸播放"
    };
    let pause_icon = if state.is_manual_paused {
        MenuIcon::Play
    } else {
        MenuIcon::Pause
    };

    let defs: [(MenuRowKind, i32); 11] = [
        (
            MenuRowKind::PrimaryAction {
                action: TrayMenuAction::OpenManager,
                icon: MenuIcon::Manager,
                label: "打开管理中心",
            },
            38,
        ),
        (MenuRowKind::Divider, 11),
        (
            MenuRowKind::Action {
                action: TrayMenuAction::TogglePause,
                icon: pause_icon,
                label: pause_label,
                danger: false,
            },
            35,
        ),
        (
            MenuRowKind::Action {
                action: TrayMenuAction::ShowDiagnostics,
                icon: MenuIcon::Diagnostics,
                label: "运行状态与内存体检...",
                danger: false,
            },
            35,
        ),
        (
            MenuRowKind::Action {
                action: TrayMenuAction::ReattachDesktop,
                icon: MenuIcon::Refresh,
                label: "重新校准桌面壁纸层",
                danger: false,
            },
            35,
        ),
        (MenuRowKind::Divider, 11),
        (
            MenuRowKind::Toggle {
                action: TrayMenuAction::ToggleDesktopIcons,
                label: "隐藏桌面图标",
                checked: state.desktop_icons_hidden,
            },
            35,
        ),
        (
            MenuRowKind::Toggle {
                action: TrayMenuAction::ToggleOcclusionPause,
                label: "窗口遮挡自动暂停",
                checked: state.pause_on_occluded,
            },
            35,
        ),
        (
            MenuRowKind::Toggle {
                action: TrayMenuAction::ToggleGameSuspend,
                label: "全屏游戏释放显存",
                checked: state.release_on_game,
            },
            35,
        ),
        (MenuRowKind::Divider, 11),
        (
            MenuRowKind::Action {
                action: TrayMenuAction::Quit,
                icon: MenuIcon::Quit,
                label: "退出并恢复原桌面",
                danger: true,
            },
            35,
        ),
    ];

    let mut rows = Vec::with_capacity(defs.len());
    for (kind, logical_h) in defs {
        let h = s(logical_h);
        rows.push(MenuRowLayout {
            kind,
            top: y,
            height: h,
        });
        y += h;
    }

    let total_height = y + s(LOGICAL_PAD_BOTTOM);
    (width, total_height, rows)
}

fn scale_px(logical: i32, dpi: u32) -> i32 {
    let clamped_dpi = dpi.clamp(96, 384) as i32;
    (logical * clamped_dpi + 48) / 96
}

fn is_interactive_row(kind: MenuRowKind) -> bool {
    !matches!(kind, MenuRowKind::Divider)
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn action_of_row(kind: MenuRowKind) -> Option<TrayMenuAction> {
    match kind {
        MenuRowKind::PrimaryAction { action, .. }
        | MenuRowKind::Action { action, .. }
        | MenuRowKind::Toggle { action, .. } => Some(action),
        MenuRowKind::Divider => None,
    }
}

fn hit_test_row(rows: &[MenuRowLayout], x: i32, y: i32, width: i32, pad_x: i32) -> Option<usize> {
    if x < pad_x || x > width - pad_x {
        return None;
    }
    rows.iter().enumerate().find_map(|(idx, row)| {
        if is_interactive_row(row.kind) && y >= row.top && y < row.top + row.height {
            Some(idx)
        } else {
            None
        }
    })
}

#[allow(dead_code)]
fn next_interactive_row(rows: &[MenuRowLayout], current: Option<usize>, step: i32) -> Option<usize> {
    let interactive: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter_map(|(i, r)| is_interactive_row(r.kind).then_some(i))
        .collect();
    if interactive.is_empty() {
        return None;
    }
    let Some(cur) = current else {
        return if step >= 0 {
            interactive.first().copied()
        } else {
            interactive.last().copied()
        };
    };
    let pos = interactive.iter().position(|&i| i == cur).unwrap_or(0);
    let len = interactive.len() as i32;
    let next_pos = (pos as i32 + step).rem_euclid(len) as usize;
    interactive.get(next_pos).copied()
}

/// 计算托盘浮窗弹出坐标，确保紧贴鼠标/任务栏且绝不被屏幕边缘或任务栏裁切。
/// `work_rect` 为 `[left, top, right, bottom]`。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn compute_popup_origin(
    cursor: (i32, i32),
    popup_size: (i32, i32),
    work_rect: [i32; 4],
    margin: i32,
) -> (i32, i32) {
    let (cursor_x, cursor_y) = cursor;
    let (popup_w, popup_h) = popup_size;
    let [work_left, work_top, work_right, work_bottom] = work_rect;
    let mut x = cursor_x - popup_w + margin * 2;
    if x < work_left + margin {
        x = cursor_x;
    }
    let max_x = (work_right - popup_w - margin).max(work_left + margin);
    x = x.clamp(work_left + margin, max_x);

    let mut y = if cursor_y >= work_bottom - margin {
        work_bottom - popup_h - margin
    } else if cursor_y - popup_h - margin >= work_top + margin {
        cursor_y - popup_h - margin
    } else {
        cursor_y + margin
    };
    let max_y = (work_bottom - popup_h - margin).max(work_top + margin);
    y = y.clamp(work_top + margin, max_y);

    (x, y)
}

/// 弹出 DozeWall 原生高分屏自定义托盘浮窗菜单，返回用户选择的动作。
pub fn show_custom_tray_menu(state: &TrayMenuState) -> Option<TrayMenuAction> {
    #[cfg(target_os = "windows")]
    {
        win_impl::show_custom_tray_menu_win(state)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (state, build_menu_layout, hit_test_row, resolve_palette);
        None
    }
}

#[cfg(target_os = "windows")]
mod win_impl {
    use std::ffi::c_void;
    use std::sync::Once;
    use std::sync::atomic::{AtomicBool, Ordering};

    use dozewall_core::config::ThemeMode;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CLEARTYPE_QUALITY,
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
        DIB_RGB_COLORS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteDC,
        DeleteObject, DrawTextW, EndPaint, FF_SWISS, FW_NORMAL, FW_SEMIBOLD, GdiFlush,
        GetMonitorInfoW, HGDIOBJ, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO,
        MonitorFromPoint, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY, SelectObject, SetBkMode,
        SetTextColor, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_DWORD, RegCloseKey, RegGetValueW,
        RegOpenKeyExW,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_SPACE,
        VK_UP,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CS_DROPSHADOW, CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyIcon, DestroyWindow,
        DispatchMessageW, DrawIconEx, GWLP_USERDATA, GetCursorPos, GetMessageW, GetWindowLongPtrW,
        HICON, IDC_ARROW, LoadCursorW, MSG, PostMessageW, RegisterClassW, SW_SHOW,
        SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TranslateMessage, WA_INACTIVE,
        WM_ACTIVATE, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
        WM_NULL, WM_PAINT, WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };
    use windows::core::{BOOL, w};

    const WM_MOUSELEAVE: u32 = 0x02A3;

    use super::*;
    use crate::tray::{TrayMenuAction, load_tray_icon_sized};

    static MENU_ACTIVE: AtomicBool = AtomicBool::new(false);
    static REGISTER_CLASS_ONCE: Once = Once::new();

    struct PopupRuntime<'a> {
        state: &'a TrayMenuState,
        palette: MenuPalette,
        dpi: u32,
        width: i32,
        height: i32,
        rows: Vec<MenuRowLayout>,
        hovered_row: Option<usize>,
        tracking_leave: bool,
        selected_action: Option<TrayMenuAction>,
        closed: AtomicBool,
        header_icon: Option<HICON>,
    }

    impl Drop for PopupRuntime<'_> {
        fn drop(&mut self) {
            if let Some(hicon) = self.header_icon.take() {
                unsafe {
                    let _ = DestroyIcon(hicon);
                }
            }
        }
    }

    pub(super) fn show_custom_tray_menu_win(state: &TrayMenuState) -> Option<TrayMenuAction> {
        if MENU_ACTIVE
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return None;
        }
        struct ActiveGuard;
        impl Drop for ActiveGuard {
            fn drop(&mut self) {
                MENU_ACTIVE.store(false, Ordering::SeqCst);
            }
        }
        let _active_guard = ActiveGuard;

        unsafe {
            let Ok(hinstance) = GetModuleHandleW(None) else {
                return None;
            };

            REGISTER_CLASS_ONCE.call_once(|| {
                let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
                let wc = WNDCLASSW {
                    style: CS_DROPSHADOW,
                    lpfnWndProc: Some(tray_menu_wnd_proc),
                    hInstance: hinstance.into(),
                    hCursor: cursor,
                    lpszClassName: w!("DozeWallTrayMenuPopup"),
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);
            });

            let mut pt = POINT::default();
            let _ = GetCursorPos(&raw mut pt);
            let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut dpi_x = 96u32;
            let mut dpi_y = 96u32;
            let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &raw mut dpi_x, &raw mut dpi_y);
            let dpi = dpi_x.clamp(96, 384);

            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let work = if GetMonitorInfoW(hmon, &raw mut mi).as_bool() {
                mi.rcWork
            } else {
                RECT {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1040,
                }
            };

            let is_dark = match state.theme {
                ThemeMode::Dark => true,
                ThemeMode::Light => false,
                ThemeMode::System => query_windows_apps_dark_mode(),
            };
            let palette = resolve_palette(is_dark, state.accent);
            let (width, height, rows) = build_menu_layout(state, dpi);
            let margin = scale_px(10, dpi);
            let (x, y) = compute_popup_origin(
                (pt.x, pt.y),
                (width, height),
                [work.left, work.top, work.right, work.bottom],
                margin,
            );

            let icon_px = scale_px(28, dpi);
            let header_icon = load_tray_icon_sized(icon_px).ok();

            let runtime_ptr = Box::into_raw(Box::new(PopupRuntime {
                state,
                palette,
                dpi,
                width,
                height,
                rows,
                hovered_row: None,
                tracking_leave: false,
                selected_action: None,
                closed: AtomicBool::new(false),
                header_icon,
            }));

            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                w!("DozeWallTrayMenuPopup"),
                w!("DozeWall Menu"),
                WS_POPUP,
                x,
                y,
                width,
                height,
                None,
                None,
                Some(hinstance.into()),
                None,
            ) else {
                drop(Box::from_raw(runtime_ptr));
                return None;
            };

            SetWindowLongPtrW(hwnd, GWLP_USERDATA, runtime_ptr.cast::<c_void>() as isize);

            // Windows 11 原生圆角 + 阴影 + 深浅色边框同步（Windows 10 上返回错误自动静默忽略）
            let corner_pref: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const corner_pref).cast::<c_void>(),
                std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
            let dark_flag = BOOL::from(palette.is_dark);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const dark_flag).cast::<c_void>(),
                std::mem::size_of::<BOOL>() as u32,
            );
            let border_col = palette.border.to_colorref();
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                (&raw const border_col).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            );

            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, false);

            let mut msg = MSG::default();
            loop {
                if (*runtime_ptr).closed.load(Ordering::SeqCst) {
                    break;
                }
                let ret = GetMessageW(&raw mut msg, None, 0, 0);
                if ret.0 <= 0 {
                    break;
                }
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }

            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
            let runtime = Box::from_raw(runtime_ptr);
            runtime.selected_action
        }
    }

    unsafe fn query_windows_apps_dark_mode() -> bool {
        let mut hkey = HKEY::default();
        let opened = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
                None,
                KEY_READ,
                &raw mut hkey,
            )
        };
        if opened.0 != 0 {
            return false;
        }
        let mut val: u32 = 1;
        let mut cb = std::mem::size_of::<u32>() as u32;
        let status = unsafe {
            RegGetValueW(
                hkey,
                None,
                w!("AppsUseLightTheme"),
                RRF_RT_REG_DWORD,
                None,
                Some((&raw mut val).cast::<c_void>()),
                Some(&raw mut cb),
            )
        };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        status.0 == 0 && val == 0
    }

    fn close_popup(hwnd: HWND, rt: &PopupRuntime<'_>) {
        rt.closed.store(true, Ordering::SeqCst);
        unsafe {
            // 立刻投递 WM_NULL 唤醒正在阻塞等待的 GetMessageW，确保点击外部时 0 延迟消失
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        }
    }

    unsafe extern "system" fn tray_menu_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut PopupRuntime<'_>;
        if ptr.is_null() {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        let rt = unsafe { &mut *ptr };

        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                unsafe { paint_popup(hwnd, rt) };
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let mx = (lparam.0 & 0xFFFF) as i16 as i32;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let pad_x = scale_px(LOGICAL_PAD_X, rt.dpi);
                let next_hover = hit_test_row(&rt.rows, mx, my, rt.width, pad_x);
                if next_hover != rt.hovered_row {
                    rt.hovered_row = next_hover;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                if !rt.tracking_leave {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        if TrackMouseEvent(&raw mut tme).is_ok() {
                            rt.tracking_leave = true;
                        }
                    }
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                rt.tracking_leave = false;
                if rt.hovered_row.take().is_some() {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP | WM_RBUTTONUP => {
                let mx = (lparam.0 & 0xFFFF) as i16 as i32;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let pad_x = scale_px(LOGICAL_PAD_X, rt.dpi);
                if let Some(idx) = hit_test_row(&rt.rows, mx, my, rt.width, pad_x)
                    && let Some(action) = action_of_row(rt.rows[idx].kind)
                {
                    rt.selected_action = Some(action);
                    close_popup(hwnd, rt);
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                if vk == VK_ESCAPE.0 {
                    close_popup(hwnd, rt);
                } else if vk == VK_DOWN.0 {
                    rt.hovered_row = next_interactive_row(&rt.rows, rt.hovered_row, 1);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                } else if vk == VK_UP.0 {
                    rt.hovered_row = next_interactive_row(&rt.rows, rt.hovered_row, -1);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                } else if (vk == VK_RETURN.0 || vk == VK_SPACE.0)
                    && let Some(idx) = rt.hovered_row
                    && let Some(action) = action_of_row(rt.rows[idx].kind)
                {
                    rt.selected_action = Some(action);
                    close_popup(hwnd, rt);
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                let active_state = (wparam.0 & 0xFFFF) as u32;
                if active_state == WA_INACTIVE {
                    close_popup(hwnd, rt);
                }
                LRESULT(0)
            }
            WM_CLOSE | WM_DESTROY => {
                close_popup(hwnd, rt);
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    #[derive(Clone, Copy)]
    struct RectF {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    }

    /// 32-bit BGRA 内存画布（带解析式 SDF 抗锯齿基元，画完后由 GDI ClearType 叠字并单次 `BitBlt` 上屏）。
    struct Canvas<'a> {
        pixels: &'a mut [u8],
        w: i32,
        h: i32,
    }

    impl Canvas<'_> {
        fn clear(&mut self, c: Rgb) {
            for px in self.pixels.as_chunks_mut::<4>().0 {
                px[0] = c.2;
                px[1] = c.1;
                px[2] = c.0;
                px[3] = 255;
            }
        }

        #[inline]
        fn blend_pixel(&mut self, x: i32, y: i32, c: Rgb, alpha: f32) {
            if x < 0 || y < 0 || x >= self.w || y >= self.h || alpha <= 0.001 {
                return;
            }
            let a = alpha.clamp(0.0, 1.0);
            let idx = ((y * self.w + x) * 4) as usize;
            let inv = 1.0 - a;
            self.pixels[idx] = (self.pixels[idx] as f32 * inv + c.2 as f32 * a).round() as u8;
            self.pixels[idx + 1] =
                (self.pixels[idx + 1] as f32 * inv + c.1 as f32 * a).round() as u8;
            self.pixels[idx + 2] =
                (self.pixels[idx + 2] as f32 * inv + c.0 as f32 * a).round() as u8;
            self.pixels[idx + 3] = 255;
        }

        /// 抗锯齿填充圆角矩形。
        fn fill_round_rect(&mut self, rect: RectF, r: f32, c: Rgb, opacity: f32) {
            let x0 = (rect.x.floor() as i32 - 1).max(0);
            let y0 = (rect.y.floor() as i32 - 1).max(0);
            let x1 = ((rect.x + rect.w).ceil() as i32 + 1).min(self.w - 1);
            let y1 = ((rect.y + rect.h).ceil() as i32 + 1).min(self.h - 1);
            let cx = rect.x + rect.w * 0.5;
            let cy = rect.y + rect.h * 0.5;
            let hx = (rect.w * 0.5 - r).max(0.0);
            let hy = (rect.h * 0.5 - r).max(0.0);

            for py in y0..=y1 {
                for px in x0..=x1 {
                    let dx = (px as f32 + 0.5 - cx).abs() - hx;
                    let dy = (py as f32 + 0.5 - cy).abs() - hy;
                    let dist = (dx.max(0.0).hypot(dy.max(0.0))) + dx.max(dy).min(0.0) - r;
                    let cov = (0.5 - dist).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend_pixel(px, py, c, cov * opacity);
                    }
                }
            }
        }

        /// 抗锯齿描边圆角矩形（1px 细边）。
        fn stroke_round_rect(&mut self, rect: RectF, r: f32, thickness: f32, c: Rgb) {
            let x0 = (rect.x.floor() as i32 - 2).max(0);
            let y0 = (rect.y.floor() as i32 - 2).max(0);
            let x1 = ((rect.x + rect.w).ceil() as i32 + 2).min(self.w - 1);
            let y1 = ((rect.y + rect.h).ceil() as i32 + 2).min(self.h - 1);
            let cx = rect.x + rect.w * 0.5;
            let cy = rect.y + rect.h * 0.5;
            let hx = (rect.w * 0.5 - r).max(0.0);
            let hy = (rect.h * 0.5 - r).max(0.0);
            let half_t = thickness * 0.5;

            for py in y0..=y1 {
                for px in x0..=x1 {
                    let dx = (px as f32 + 0.5 - cx).abs() - hx;
                    let dy = (py as f32 + 0.5 - cy).abs() - hy;
                    let dist = (dx.max(0.0).hypot(dy.max(0.0))) + dx.max(dy).min(0.0) - r;
                    let cov = (0.5 - (dist.abs() - half_t)).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend_pixel(px, py, c, cov);
                    }
                }
            }
        }

        /// 抗锯齿实心圆。
        fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, c: Rgb, opacity: f32) {
            let x0 = ((cx - r).floor() as i32 - 1).max(0);
            let y0 = ((cy - r).floor() as i32 - 1).max(0);
            let x1 = ((cx + r).ceil() as i32 + 1).min(self.w - 1);
            let y1 = ((cy + r).ceil() as i32 + 1).min(self.h - 1);
            for py in y0..=y1 {
                for px in x0..=x1 {
                    let dist = (px as f32 + 0.5 - cx).hypot(py as f32 + 0.5 - cy) - r;
                    let cov = (0.5 - dist).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend_pixel(px, py, c, cov * opacity);
                    }
                }
            }
        }

        /// 抗锯齿线段（圆头）。
        fn stroke_line(&mut self, start: (f32, f32), end: (f32, f32), thickness: f32, c: Rgb) {
            let (x0, y0) = start;
            let (x1, y1) = end;
            let half_t = thickness * 0.5;
            let min_x = (x0.min(x1) - half_t - 2.0).floor().max(0.0) as i32;
            let max_x = (x0.max(x1) + half_t + 2.0).ceil().min((self.w - 1) as f32) as i32;
            let min_y = (y0.min(y1) - half_t - 2.0).floor().max(0.0) as i32;
            let max_y = (y0.max(y1) + half_t + 2.0).ceil().min((self.h - 1) as f32) as i32;
            let vx = x1 - x0;
            let vy = y1 - y0;
            let len_sq = vx * vx + vy * vy;

            for py in min_y..=max_y {
                for px in min_x..=max_x {
                    let wx = px as f32 + 0.5 - x0;
                    let wy = py as f32 + 0.5 - y0;
                    let t = if len_sq > 1e-4 {
                        ((wx * vx + wy * vy) / len_sq).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let dist = (wx - t * vx).hypot(wy - t * vy) - half_t;
                    let cov = (0.5 - dist).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend_pixel(px, py, c, cov);
                    }
                }
            }
        }

        /// 抗锯齿圆环弧（用于刷新箭头与电源图标）。
        fn stroke_ring_arc(
            &mut self,
            center: (f32, f32),
            r: f32,
            thickness: f32,
            gap_rad: (f32, f32),
            c: Rgb,
        ) {
            let (cx, cy) = center;
            let (gap_angle_rad, gap_half_width) = gap_rad;
            let half_t = thickness * 0.5;
            let x0 = ((cx - r - half_t - 2.0).floor() as i32).max(0);
            let y0 = ((cy - r - half_t - 2.0).floor() as i32).max(0);
            let x1 = ((cx + r + half_t + 2.0).ceil() as i32).min(self.w - 1);
            let y1 = ((cy + r + half_t + 2.0).ceil() as i32).min(self.h - 1);

            for py in y0..=y1 {
                for px in x0..=x1 {
                    let dx = px as f32 + 0.5 - cx;
                    let dy = py as f32 + 0.5 - cy;
                    let angle = dy.atan2(dx);
                    let mut diff = (angle - gap_angle_rad).abs();
                    if diff > std::f32::consts::PI {
                        diff = 2.0 * std::f32::consts::PI - diff;
                    }
                    if diff < gap_half_width {
                        continue;
                    }
                    let dist = (dx.hypot(dy) - r).abs() - half_t;
                    let cov = (0.5 - dist).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend_pixel(px, py, c, cov);
                    }
                }
            }
        }

        /// 绘制水平细分割线。
        fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgb) {
            let x0 = x.max(0);
            let y0 = y.max(0);
            let x1 = (x + w).min(self.w);
            let y1 = (y + h).min(self.h);
            for py in y0..y1 {
                for px in x0..x1 {
                    self.blend_pixel(px, py, c, 1.0);
                }
            }
        }

        fn draw_menu_icon(&mut self, icon: MenuIcon, cx: f32, cy: f32, dpi: u32, color: Rgb) {
            let u = dpi as f32 / 96.0;
            let sw = (1.5 * u).max(1.25);
            match icon {
                MenuIcon::Manager => {
                    let b = 4.6 * u;
                    let g = 1.6 * u;
                    let r = 1.4 * u;
                    self.fill_round_rect(
                        RectF { x: cx - b - g * 0.5, y: cy - b - g * 0.5, w: b, h: b },
                        r,
                        color,
                        1.0,
                    );
                    self.fill_round_rect(
                        RectF { x: cx + g * 0.5, y: cy - b - g * 0.5, w: b, h: b },
                        r,
                        color,
                        0.55,
                    );
                    self.fill_round_rect(
                        RectF { x: cx - b - g * 0.5, y: cy + g * 0.5, w: b, h: b },
                        r,
                        color,
                        0.55,
                    );
                    self.fill_round_rect(
                        RectF { x: cx + g * 0.5, y: cy + g * 0.5, w: b, h: b },
                        r,
                        color,
                        1.0,
                    );
                }
                MenuIcon::Pause => {
                    let bw = 2.6 * u;
                    let bh = 10.2 * u;
                    let gap = 2.2 * u;
                    let r = 1.1 * u;
                    self.fill_round_rect(
                        RectF { x: cx - gap * 0.5 - bw, y: cy - bh * 0.5, w: bw, h: bh },
                        r,
                        color,
                        1.0,
                    );
                    self.fill_round_rect(
                        RectF { x: cx + gap * 0.5, y: cy - bh * 0.5, w: bw, h: bh },
                        r,
                        color,
                        1.0,
                    );
                }
                MenuIcon::Play => {
                    let x_left = cx - 3.6 * u;
                    let x_right = cx + 5.2 * u;
                    let half_h = 5.4 * u;
                    self.stroke_line((x_left, cy - half_h), (x_left, cy + half_h), sw, color);
                    self.stroke_line((x_left, cy - half_h), (x_right, cy), sw, color);
                    self.stroke_line((x_left, cy + half_h), (x_right, cy), sw, color);
                }
                MenuIcon::Diagnostics => {
                    self.stroke_line((cx - 6.4 * u, cy), (cx - 3.2 * u, cy), sw, color);
                    self.stroke_line((cx - 3.2 * u, cy), (cx - 1.2 * u, cy - 4.8 * u), sw, color);
                    self.stroke_line(
                        (cx - 1.2 * u, cy - 4.8 * u),
                        (cx + 1.4 * u, cy + 4.4 * u),
                        sw,
                        color,
                    );
                    self.stroke_line((cx + 1.4 * u, cy + 4.4 * u), (cx + 3.4 * u, cy), sw, color);
                    self.stroke_line((cx + 3.4 * u, cy), (cx + 6.4 * u, cy), sw, color);
                }
                MenuIcon::Refresh => {
                    let r = 5.2 * u;
                    self.stroke_ring_arc((cx, cy), r, sw, (-0.55, 0.55), color);
                    let ax = cx + r * 0.72;
                    let ay = cy - r * 0.72;
                    self.stroke_line((ax - 3.2 * u, ay - 0.2 * u), (ax + 0.5 * u, ay + 0.4 * u), sw, color);
                    self.stroke_line((ax + 0.4 * u, ay - 3.2 * u), (ax + 0.5 * u, ay + 0.4 * u), sw, color);
                }
                MenuIcon::Quit => {
                    let r = 5.2 * u;
                    self.stroke_ring_arc(
                        (cx, cy + 0.6 * u),
                        r,
                        sw,
                        (-std::f32::consts::FRAC_PI_2, 0.58),
                        color,
                    );
                    self.stroke_line((cx, cy - 5.6 * u), (cx, cy + 0.2 * u), sw, color);
                }
            }
        }

        fn draw_chevron(&mut self, cx: f32, cy: f32, dpi: u32, color: Rgb) {
            let u = dpi as f32 / 96.0;
            let sw = (1.45 * u).max(1.2);
            self.stroke_line((cx - 2.0 * u, cy - 3.6 * u), (cx + 2.2 * u, cy), sw, color);
            self.stroke_line((cx + 2.2 * u, cy), (cx - 2.0 * u, cy + 3.6 * u), sw, color);
        }

        fn draw_toggle_switch(
            &mut self,
            right_x: f32,
            cy: f32,
            dpi: u32,
            checked: bool,
            palette: &MenuPalette,
        ) {
            let u = dpi as f32 / 96.0;
            let tw = 34.0 * u;
            let th = 19.0 * u;
            let tx = right_x - tw;
            let ty = cy - th * 0.5;
            let track_col = if checked {
                palette.accent
            } else {
                palette.switch_off_bg
            };
            self.fill_round_rect(
                RectF { x: tx, y: ty, w: tw, h: th },
                th * 0.5,
                track_col,
                1.0,
            );
            let knob_r = 7.2 * u;
            let knob_cx = if checked {
                tx + tw - th * 0.5
            } else {
                tx + th * 0.5
            };
            self.fill_circle(knob_cx, cy, knob_r, palette.switch_knob, 1.0);
        }
    }

    unsafe fn paint_popup(hwnd: HWND, rt: &PopupRuntime<'_>) {
        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(hwnd, &raw mut ps) };
        if hdc.is_invalid() {
            return;
        }

        let w = rt.width;
        let h = rt.height;
        let dpi = rt.dpi;
        let s = |v: i32| scale_px(v, dpi);
        let u = dpi as f32 / 96.0;
        let p = rt.palette;

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let Ok(dib) =
            (unsafe { CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) })
        else {
            unsafe {
                let _ = EndPaint(hwnd, &raw const ps);
            }
            return;
        };
        let mem_dc = unsafe { CreateCompatibleDC(Some(hdc)) };
        let old_bmp = unsafe { SelectObject(mem_dc, HGDIOBJ(dib.0)) };

        // 1. 抗锯齿绘制背景、顶部状态卡、悬停胶囊、分割线、矢量图标与开关
        {
            let pixels = unsafe {
                std::slice::from_raw_parts_mut(bits_ptr.cast::<u8>(), (w * h * 4) as usize)
            };
            let mut canvas = Canvas { pixels, w, h };
            canvas.clear(p.bg);

            let pad_x = s(LOGICAL_PAD_X) as f32;
            let pad_top = s(LOGICAL_PAD_TOP) as f32;
            let card_w = w as f32 - pad_x * 2.0;
            let card_h = s(LOGICAL_HEADER_HEIGHT) as f32;

            // 顶部状态卡片
            let header_rect = RectF {
                x: pad_x,
                y: pad_top,
                w: card_w,
                h: card_h,
            };
            canvas.fill_round_rect(header_rect, 10.0 * u, p.header_bg, 1.0);
            canvas.stroke_round_rect(header_rect, 10.0 * u, 1.0, p.header_border);

            // 状态卡片内的小版本号胶囊
            let badge_w = 46.0 * u;
            let badge_h = 19.0 * u;
            let badge_x = pad_x + card_w - badge_w - 10.0 * u;
            let badge_y = pad_top + 10.0 * u;
            canvas.fill_round_rect(
                RectF {
                    x: badge_x,
                    y: badge_y,
                    w: badge_w,
                    h: badge_h,
                },
                6.0 * u,
                p.badge_bg,
                1.0,
            );

            // 状态卡片内呼吸绿/琥珀/灰圆点
            let dot_col = match rt.state.status_tone {
                TrayStatusTone::Active => p.status_green,
                TrayStatusTone::Paused => p.status_amber,
                TrayStatusTone::Idle => p.status_slate,
            };
            let dot_cx = pad_x + 52.0 * u;
            let dot_cy = pad_top + 40.5 * u;
            canvas.fill_circle(dot_cx, dot_cy, 5.2 * u, dot_col, 0.22);
            canvas.fill_circle(dot_cx, dot_cy, 3.1 * u, dot_col, 1.0);

            // 菜单行背景与图形
            for (idx, row) in rt.rows.iter().enumerate() {
                let hovered = rt.hovered_row == Some(idx);
                let ry = row.top as f32;
                let rh = row.height as f32;
                let cy = ry + rh * 0.5;
                let row_rect = RectF {
                    x: pad_x,
                    y: ry,
                    w: card_w,
                    h: rh,
                };

                match row.kind {
                    MenuRowKind::Divider => {
                        let inset = s(14);
                        canvas.fill_rect(inset, row.top + row.height / 2, w - inset * 2, 1, p.divider);
                    }
                    MenuRowKind::PrimaryAction { icon, .. } => {
                        if hovered {
                            canvas.fill_round_rect(row_rect, 8.0 * u, p.hover_bg, 1.0);
                        }
                        // 主入口圆角强调色底标
                        let badge_sz = 24.0 * u;
                        let bx = pad_x + 8.0 * u;
                        let by = cy - badge_sz * 0.5;
                        canvas.fill_round_rect(
                            RectF {
                                x: bx,
                                y: by,
                                w: badge_sz,
                                h: badge_sz,
                            },
                            6.5 * u,
                            p.accent_soft_bg,
                            1.0,
                        );
                        canvas.draw_menu_icon(icon, bx + badge_sz * 0.5, cy, dpi, p.accent);
                        canvas.draw_chevron(pad_x + card_w - 13.0 * u, cy, dpi, p.text_tertiary);
                    }
                    MenuRowKind::Action { icon, danger, .. } => {
                        if hovered {
                            let hcol = if danger { p.danger_hover_bg } else { p.hover_bg };
                            canvas.fill_round_rect(row_rect, 8.0 * u, hcol, 1.0);
                        }
                        let icon_col = if danger {
                            p.danger
                        } else if hovered {
                            p.text_primary
                        } else {
                            p.text_secondary
                        };
                        canvas.draw_menu_icon(icon, pad_x + 20.0 * u, cy, dpi, icon_col);
                    }
                    MenuRowKind::Toggle { checked, .. } => {
                        if hovered {
                            canvas.fill_round_rect(row_rect, 8.0 * u, p.hover_bg, 1.0);
                        }
                        canvas.draw_toggle_switch(pad_x + card_w - 10.0 * u, cy, dpi, checked, &p);
                    }
                }
            }
        }

        // 2. 叠绘顶部状态卡片内的 1A 液态玻璃原生高清图标
        let pad_x = s(LOGICAL_PAD_X);
        let pad_top = s(LOGICAL_PAD_TOP);
        if let Some(hicon) = rt.header_icon {
            let icon_sz = s(28);
            let ix = pad_x + s(12);
            let iy = pad_top + (s(LOGICAL_HEADER_HEIGHT) - icon_sz) / 2;
            unsafe {
                let _ = DrawIconEx(mem_dc, ix, iy, hicon, icon_sz, icon_sz, 0, None, DI_NORMAL);
            }
        }

        // 3. 原生 ClearType 微软雅黑文字排版
        unsafe {
            let _ = SetBkMode(mem_dc, TRANSPARENT);
            let font_title = create_ui_font(s(14), FW_SEMIBOLD.0 as i32);
            let font_item_bold = create_ui_font(s(13), FW_SEMIBOLD.0 as i32);
            let font_item = create_ui_font(s(13), FW_NORMAL.0 as i32);
            let font_sub = create_ui_font(s(11), FW_NORMAL.0 as i32);
            let old_font = SelectObject(mem_dc, HGDIOBJ(font_title.0));

            // Header 标题 "DozeWall"
            let card_right = w - pad_x;
            draw_text_line(
                mem_dc,
                "DozeWall",
                RECT {
                    left: pad_x + s(48),
                    top: pad_top + s(10),
                    right: card_right - s(60),
                    bottom: pad_top + s(30),
                },
                p.text_primary,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            // Header 版本号胶囊文字
            let _ = SelectObject(mem_dc, HGDIOBJ(font_sub.0));
            draw_text_line(
                mem_dc,
                &rt.state.version_label,
                RECT {
                    left: card_right - s(56),
                    top: pad_top + s(10),
                    right: card_right - s(10),
                    bottom: pad_top + s(29),
                },
                p.text_secondary,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            // Header 状态副标题（含实时内存占用）
            let subtitle = if rt.state.memory_badge.is_empty() {
                rt.state.status_label.clone()
            } else {
                format!("{} · {}", rt.state.status_label, rt.state.memory_badge)
            };
            draw_text_line(
                mem_dc,
                &subtitle,
                RECT {
                    left: pad_x + s(60),
                    top: pad_top + s(31),
                    right: card_right - s(10),
                    bottom: pad_top + s(50),
                },
                p.text_secondary,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            // 菜单行文字
            for row in &rt.rows {
                match row.kind {
                    MenuRowKind::Divider => {}
                    MenuRowKind::PrimaryAction { label, .. } => {
                        let _ = SelectObject(mem_dc, HGDIOBJ(font_item_bold.0));
                        draw_text_line(
                            mem_dc,
                            label,
                            RECT {
                                left: pad_x + s(40),
                                top: row.top,
                                right: card_right - s(24),
                                bottom: row.top + row.height,
                            },
                            p.text_primary,
                            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                        );
                    }
                    MenuRowKind::Action { label, danger, .. } => {
                        let _ = SelectObject(mem_dc, HGDIOBJ(font_item.0));
                        draw_text_line(
                            mem_dc,
                            label,
                            RECT {
                                left: pad_x + s(38),
                                top: row.top,
                                right: card_right - s(12),
                                bottom: row.top + row.height,
                            },
                            if danger { p.danger } else { p.text_primary },
                            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                        );
                    }
                    MenuRowKind::Toggle { label, .. } => {
                        let _ = SelectObject(mem_dc, HGDIOBJ(font_item.0));
                        draw_text_line(
                            mem_dc,
                            label,
                            RECT {
                                left: pad_x + s(12),
                                top: row.top,
                                right: card_right - s(52),
                                bottom: row.top + row.height,
                            },
                            p.text_primary,
                            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                        );
                    }
                }
            }

            let _ = SelectObject(mem_dc, old_font);
            let _ = DeleteObject(HGDIOBJ(font_title.0));
            let _ = DeleteObject(HGDIOBJ(font_item_bold.0));
            let _ = DeleteObject(HGDIOBJ(font_item.0));
            let _ = DeleteObject(HGDIOBJ(font_sub.0));

            let _ = GdiFlush();
            let _ = BitBlt(hdc, 0, 0, w, h, Some(mem_dc), 0, 0, SRCCOPY);
            let _ = SelectObject(mem_dc, old_bmp);
            let _ = DeleteDC(mem_dc);
            let _ = DeleteObject(HGDIOBJ(dib.0));
            let _ = EndPaint(hwnd, &raw const ps);
        }
    }

    unsafe fn create_ui_font(pixel_height: i32, weight: i32) -> windows::Win32::Graphics::Gdi::HFONT {
        unsafe {
            CreateFontW(
                -pixel_height,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                windows::Win32::Graphics::Gdi::CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                w!("Microsoft YaHei UI"),
            )
        }
    }

    unsafe fn draw_text_line(
        hdc: windows::Win32::Graphics::Gdi::HDC,
        text: &str,
        mut rect: RECT,
        color: Rgb,
        flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
    ) {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let _ = SetTextColor(hdc, COLORREF(color.to_colorref()));
            let _ = DrawTextW(hdc, &mut wide, &raw mut rect, flags);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_state() -> TrayMenuState {
        TrayMenuState {
            status_label: "播放中 (1/1 屏)".to_string(),
            memory_badge: "1.7 MB".to_string(),
            version_label: "v0.4.3".to_string(),
            status_tone: TrayStatusTone::Active,
            is_manual_paused: false,
            pause_on_occluded: true,
            release_on_game: true,
            desktop_icons_hidden: false,
            theme: ThemeMode::Light,
            accent: AccentColor::Blue,
        }
    }

    #[test]
    fn layout_and_hit_testing_skip_dividers_and_scale_for_hidpi() {
        let state = sample_state();
        let (w_100, h_100, rows_100) = build_menu_layout(&state, 96);
        let (w_150, h_150, _) = build_menu_layout(&state, 144);
        assert_eq!(w_100, LOGICAL_WIDTH);
        assert!(w_150 > w_100);
        assert!(h_150 > h_100);

        let first = rows_100[0];
        let hit = hit_test_row(&rows_100, 120, first.top + 5, w_100, LOGICAL_PAD_X);
        assert_eq!(hit, Some(0));
        assert_eq!(action_of_row(rows_100[0].kind), Some(TrayMenuAction::OpenManager));

        // 分割线行不可命中
        let div = rows_100[1];
        assert_eq!(
            hit_test_row(&rows_100, 120, div.top + 2, w_100, LOGICAL_PAD_X),
            None
        );

        // 键盘导航自动跳过分割线
        assert_eq!(next_interactive_row(&rows_100, Some(0), 1), Some(2));
        assert_eq!(next_interactive_row(&rows_100, Some(2), -1), Some(0));
    }

    #[test]
    fn popup_origin_clamps_cleanly_inside_monitor_work_area() {
        // 典型右下角任务栏附近点击：自动贴近鼠标且不超出屏幕工作区
        let (x, y) = compute_popup_origin((2520, 1425), (276, 360), [0, 0, 2560, 1392], 10);
        assert!(x >= 10 && x + 276 <= 2550);
        assert_eq!(y, 1392 - 360 - 10);

        // 紧贴最右边缘点击时严格钳制在右留白内
        let (xr, _) = compute_popup_origin((2558, 1425), (276, 360), [0, 0, 2560, 1392], 10);
        assert_eq!(xr, 2560 - 276 - 10);

        // 左上角极限点击也不会出界
        let (x2, y2) = compute_popup_origin((5, 5), (276, 360), [0, 0, 1920, 1040], 10);
        assert!(x2 >= 10 && x2 + 276 <= 1910);
        assert!(y2 >= 10 && y2 + 360 <= 1030);
    }

    #[test]
    fn resolves_distinct_light_and_dark_palettes_with_accent() {
        let light = resolve_palette(false, AccentColor::Blue);
        let dark = resolve_palette(true, AccentColor::Purple);
        assert!(!light.is_dark);
        assert!(dark.is_dark);
        assert_eq!(light.bg, Rgb(255, 255, 255));
        assert_ne!(light.accent, dark.accent);
    }
}
