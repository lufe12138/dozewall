//! Windows 桌面图标显隐控制与零开销按需「双击桌面空白处切换」检测器。
//!
//! 设计原则：
//! - **原生同源切换**：查询 `SHELLDLL_DefView -> SysListView32` 的可见状态，并通过 Windows 资源管理器自带命令
//!   `WM_COMMAND(0x7402)` 切换（与桌面右键「查看 → 显示桌面图标」完全同步，异常退出也不锁死状态）；
//! - **非桌面场景零监听**：开启双击切换后仅挂载轻量级 `WINEVENT_OUTOFCONTEXT` 前景窗口切换通知（无 DLL 注入）；
//!   仅在桌面 (`Progman` / `WorkerW`) 成为当前焦点窗口时临时注册异步 `Raw Input` 鼠标通道，切回浏览器、办公软件或游戏时立即卸载，
//!   平时严格 0% 额外 CPU 与零鼠标延迟；
//! - **零注入防误触**：通过 `WindowFromPoint` 与 `LVM_GETSELECTEDCOUNT` 判定空白处，绝不向 `explorer.exe` 注入内存，
//!   同时排除拖拽框选、长按、修饰键与点击图标本身。

use dozewall_core::traits::PlatformError;

/// 双击切换成功后的防连点冷却时间（毫秒），防止快速三击导致闪烁反弹。
#[cfg(any(target_os = "windows", test))]
const TOGGLE_COOLDOWN_MS: u64 = 250;

/// 纯状态机：负责双击间隔、位移容差、拖拽框选排除与连点防抖（跨平台可单测）。
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Default)]
struct DesktopDoubleClickTracker {
    pending_down: Option<(i32, i32, u64)>,
    last_click: Option<(i32, i32, u64)>,
    last_toggle_ms: Option<u64>,
}

#[cfg(any(target_os = "windows", test))]
impl DesktopDoubleClickTracker {
    fn on_cancel(&mut self) {
        self.pending_down = None;
        self.last_click = None;
    }

    fn on_primary_down(
        &mut self,
        x: i32,
        y: i32,
        now_ms: u64,
        on_desktop_surface: bool,
        modifiers_held: bool,
    ) {
        if !on_desktop_surface || modifiers_held {
            self.on_cancel();
            return;
        }
        self.pending_down = Some((x, y, now_ms));
    }

    #[allow(clippy::too_many_arguments)]
    fn on_primary_up(
        &mut self,
        x: i32,
        y: i32,
        now_ms: u64,
        on_blank_desktop: bool,
        modifiers_held: bool,
        max_interval_ms: u64,
        max_dx: i32,
        max_dy: i32,
    ) -> bool {
        let Some((down_x, down_y, down_ms)) = self.pending_down.take() else {
            self.last_click = None;
            return false;
        };

        if !on_blank_desktop || modifiers_held {
            self.last_click = None;
            return false;
        }

        // 排除鼠标拖拽框选或移动超出容差
        if (x - down_x).abs() > max_dx || (y - down_y).abs() > max_dy {
            self.last_click = None;
            return false;
        }

        // 排除长按不放
        let max_hold_ms = max_interval_ms.max(600);
        if now_ms.saturating_sub(down_ms) > max_hold_ms {
            self.last_click = None;
            return false;
        }

        // 防三击/四击反弹
        if let Some(prev_toggle) = self.last_toggle_ms
            && now_ms.saturating_sub(prev_toggle) < TOGGLE_COOLDOWN_MS
        {
            self.last_click = None;
            return false;
        }

        if let Some((prev_x, prev_y, prev_ms)) = self.last_click
            && now_ms.saturating_sub(prev_ms) <= max_interval_ms
            && (x - prev_x).abs() <= max_dx
            && (y - prev_y).abs() <= max_dy
        {
            self.last_click = None;
            self.last_toggle_ms = Some(now_ms);
            return true;
        }

        self.last_click = Some((x, y, now_ms));
        false
    }
}

/// 查询当前 Windows 桌面图标是否处于隐藏状态（非 Windows 平台或桌面未就绪时返回 `None`）。
pub fn is_desktop_icons_hidden() -> Option<bool> {
    #[cfg(target_os = "windows")]
    {
        win_impl::is_desktop_icons_hidden()
    }

    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// 设置 Windows 桌面图标隐藏状态；返回值 `Ok(true)` 表示本次确实改变了系统状态，`Ok(false)` 表示原本已处于目标状态。
pub fn set_desktop_icons_hidden(hidden: bool) -> Result<bool, PlatformError> {
    #[cfg(target_os = "windows")]
    {
        win_impl::set_desktop_icons_hidden(hidden)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = hidden;
        Ok(false)
    }
}

/// 启用或停用「双击桌面空白处一键切换桌面图标」按需监听。
pub fn set_double_click_toggle_enabled(enabled: bool) -> Result<(), PlatformError> {
    #[cfg(target_os = "windows")]
    {
        win_impl::set_double_click_toggle_enabled(enabled)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = enabled;
        Ok(())
    }
}

/// 在桌面外壳重启后重新对齐前景窗口与 Raw Input 监听状态。
pub fn sync_double_click_foreground_state() {
    #[cfg(target_os = "windows")]
    {
        win_impl::sync_double_click_foreground_state();
    }
}

/// 在后台守护退出前彻底卸载 WinEvent 钩子与 Raw Input 注册。
pub fn shutdown_double_click_listener() {
    #[cfg(target_os = "windows")]
    {
        win_impl::shutdown_double_click_listener();
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn handle_raw_input_message(lparam: windows::Win32::Foundation::LPARAM) -> bool {
    win_impl::handle_raw_input_message(lparam)
}

#[cfg(target_os = "windows")]
mod win_impl {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::sync::OnceLock;
    use std::time::Instant;

    use dozewall_core::traits::PlatformError;
    use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
    use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::Controls::LVM_GETSELECTEDCOUNT;
    use windows::Win32::UI::Input::{
        GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
        RegisterRawInputDevices, RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEMOUSE,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, GetDoubleClickTime, VK_CONTROL, VK_LBUTTON, VK_MENU, VK_RBUTTON,
        VK_SHIFT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EVENT_SYSTEM_FOREGROUND, EnumWindows, FindWindowExW, FindWindowW, GetClassNameW,
        GetCursorPos, GetForegroundWindow, GetSystemMetrics, IsWindow, IsWindowVisible,
        RI_MOUSE_BUTTON_4_DOWN, RI_MOUSE_BUTTON_5_DOWN, RI_MOUSE_LEFT_BUTTON_DOWN,
        RI_MOUSE_LEFT_BUTTON_UP, RI_MOUSE_MIDDLE_BUTTON_DOWN, RI_MOUSE_RIGHT_BUTTON_DOWN,
        RI_MOUSE_RIGHT_BUTTON_UP, SM_CXDOUBLECLK, SM_CYDOUBLECLK, SM_SWAPBUTTON, SMTO_ABORTIFHUNG,
        SW_HIDE, SW_SHOW, SendMessageTimeoutW, ShowWindow, WINEVENT_OUTOFCONTEXT,
        WINEVENT_SKIPOWNPROCESS, WM_COMMAND, WindowFromPoint,
    };
    use windows::core::{BOOL, w};

    use super::DesktopDoubleClickTracker;
    use crate::runtime::watcher_hwnd_raw;

    /// Windows Explorer 内置「显示/隐藏桌面图标」菜单指令 ID（与桌面右键菜单完全同源）。
    const CMD_TOGGLE_DESKTOP_ICONS: usize = 0x7402;
    const HID_USAGE_PAGE_GENERIC: u16 = 0x01;
    const HID_USAGE_GENERIC_MOUSE: u16 = 0x02;

    #[derive(Debug, Clone, Copy)]
    struct DesktopIconWindows {
        top_desktop: HWND,
        def_view: HWND,
        list_view: HWND,
    }

    struct ListenerState {
        enabled: bool,
        foreground_hook: Option<HWINEVENTHOOK>,
        raw_input_armed: bool,
        tracker: DesktopDoubleClickTracker,
    }

    impl ListenerState {
        fn new() -> Self {
            Self {
                enabled: false,
                foreground_hook: None,
                raw_input_armed: false,
                tracker: DesktopDoubleClickTracker::default(),
            }
        }
    }

    // 所有 WinEvent 回调、WM_INPUT 处理与启停控制均运行在主消息循环线程上，使用 thread_local 零锁开销。
    thread_local! {
        static LISTENER: RefCell<ListenerState> = RefCell::new(ListenerState::new());
    }

    fn monotonic_ms() -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64
    }

    fn find_desktop_icon_windows() -> Option<DesktopIconWindows> {
        unsafe {
            // 优先检查 Progman（Windows 11 24H2+ 以及未拆分 WorkerW 时的常规路径）
            if let Ok(progman) = FindWindowW(w!("Progman"), None)
                && !progman.is_invalid()
                && let Ok(def_view) =
                    FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None)
                && !def_view.is_invalid()
                && let Ok(list_view) = FindWindowExW(Some(def_view), None, w!("SysListView32"), None)
                && !list_view.is_invalid()
            {
                return Some(DesktopIconWindows {
                    top_desktop: progman,
                    def_view,
                    list_view,
                });
            }

            // 兼容 Windows 10 / Windows 11 23H2：0x052C 拆分后 SHELLDLL_DefView 挂在顶层 WorkerW 下
            let mut found: Option<DesktopIconWindows> = None;
            let _ = EnumWindows(
                Some(enum_defview_owner_proc),
                LPARAM((&raw mut found) as isize),
            );
            found
        }
    }

    unsafe extern "system" fn enum_defview_owner_proc(top_hwnd: HWND, lparam: LPARAM) -> BOOL {
        if let Ok(def_view) = unsafe { FindWindowExW(Some(top_hwnd), None, w!("SHELLDLL_DefView"), None) }
            && !def_view.is_invalid()
            && let Ok(list_view) = unsafe { FindWindowExW(Some(def_view), None, w!("SysListView32"), None) }
            && !list_view.is_invalid()
        {
            let out = unsafe { &mut *(lparam.0 as *mut Option<DesktopIconWindows>) };
            *out = Some(DesktopIconWindows {
                top_desktop: top_hwnd,
                def_view,
                list_view,
            });
            return BOOL(0);
        }
        BOOL(1)
    }

    fn is_desktop_top_level_window(hwnd: HWND) -> bool {
        if hwnd.is_invalid() {
            return false;
        }
        unsafe {
            let mut cls_buf = [0u16; 32];
            let len = GetClassNameW(hwnd, &mut cls_buf);
            if len <= 0 {
                return false;
            }
            let class_name = String::from_utf16_lossy(&cls_buf[..len as usize]);
            if class_name != "Progman" && class_name != "WorkerW" {
                return false;
            }
            FindWindowExW(Some(hwnd), None, w!("SHELLDLL_DefView"), None)
                .ok()
                .is_some_and(|dv| !dv.is_invalid())
        }
    }

    pub(super) fn is_desktop_icons_hidden() -> Option<bool> {
        let wins = find_desktop_icon_windows()?;
        unsafe { Some(!IsWindowVisible(wins.list_view).as_bool()) }
    }

    pub(super) fn set_desktop_icons_hidden(hidden: bool) -> Result<bool, PlatformError> {
        let wins = find_desktop_icon_windows().ok_or_else(|| {
            PlatformError::new("未找到 Windows 桌面图标容器（资源管理器可能尚未就绪）")
        })?;
        unsafe {
            let currently_hidden = !IsWindowVisible(wins.list_view).as_bool();
            if currently_hidden == hidden {
                return Ok(false);
            }

            let mut msg_res = 0usize;
            let _ = SendMessageTimeoutW(
                wins.def_view,
                WM_COMMAND,
                WPARAM(CMD_TOGGLE_DESKTOP_ICONS),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                1000,
                Some(&raw mut msg_res),
            );

            // 若极少数定制外壳未响应 0x7402，安全回退到直接切换 SysListView32 可见性（不隐藏 SHELLDLL_DefView）
            let after_hidden = !IsWindowVisible(wins.list_view).as_bool();
            if after_hidden != hidden {
                let _ = ShowWindow(wins.list_view, if hidden { SW_HIDE } else { SW_SHOW });
            }
            Ok(true)
        }
    }

    fn set_raw_mouse_armed(state: &mut ListenerState, armed: bool) {
        if state.raw_input_armed == armed {
            return;
        }
        if armed {
            let raw_hwnd = watcher_hwnd_raw();
            if raw_hwnd == 0 {
                return;
            }
            let hwnd = HWND(raw_hwnd as *mut c_void);
            unsafe {
                if !IsWindow(Some(hwnd)).as_bool() {
                    return;
                }
                let device = RAWINPUTDEVICE {
                    usUsagePage: HID_USAGE_PAGE_GENERIC,
                    usUsage: HID_USAGE_GENERIC_MOUSE,
                    dwFlags: RIDEV_INPUTSINK,
                    hwndTarget: hwnd,
                };
                if RegisterRawInputDevices(&[device], std::mem::size_of::<RAWINPUTDEVICE>() as u32)
                    .is_ok()
                {
                    state.raw_input_armed = true;
                }
            }
        } else {
            unsafe {
                let device = RAWINPUTDEVICE {
                    usUsagePage: HID_USAGE_PAGE_GENERIC,
                    usUsage: HID_USAGE_GENERIC_MOUSE,
                    dwFlags: RIDEV_REMOVE,
                    hwndTarget: HWND::default(),
                };
                let _ =
                    RegisterRawInputDevices(&[device], std::mem::size_of::<RAWINPUTDEVICE>() as u32);
            }
            state.raw_input_armed = false;
        }
    }

    fn is_primary_button_swapped() -> bool {
        unsafe { GetSystemMetrics(SM_SWAPBUTTON) != 0 }
    }

    fn is_primary_mouse_button_down() -> bool {
        let vk = if is_primary_button_swapped() {
            VK_RBUTTON
        } else {
            VK_LBUTTON
        };
        unsafe { (GetAsyncKeyState(i32::from(vk.0)) as u16 & 0x8000) != 0 }
    }

    fn are_modifier_keys_held() -> bool {
        unsafe {
            let down = |vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY| {
                (GetAsyncKeyState(i32::from(vk.0)) as u16 & 0x8000) != 0
            };
            down(VK_CONTROL) || down(VK_SHIFT) || down(VK_MENU)
        }
    }

    fn cursor_pos() -> Option<POINT> {
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&raw mut pt).ok().map(|()| pt) }
    }

    fn is_point_over_desktop_surface(pt: POINT) -> bool {
        let Some(wins) = find_desktop_icon_windows() else {
            return false;
        };
        let hit = unsafe { WindowFromPoint(pt) };
        hit == wins.list_view || hit == wins.def_view || hit == wins.top_desktop
    }

    fn is_point_on_blank_desktop(pt: POINT) -> bool {
        let Some(wins) = find_desktop_icon_windows() else {
            return false;
        };
        unsafe {
            let hit = WindowFromPoint(pt);
            if hit != wins.list_view && hit != wins.def_view && hit != wins.top_desktop {
                return false;
            }
            // 若桌面图标当前处于可见状态，必须确认点击后桌面列表没有任何图标被选中（点到图标一定会触发选中）
            if IsWindowVisible(wins.list_view).as_bool() {
                let mut selected_count = 0usize;
                let ok = SendMessageTimeoutW(
                    wins.list_view,
                    LVM_GETSELECTEDCOUNT,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG,
                    120,
                    Some(&raw mut selected_count),
                );
                if ok.0 == 0 || selected_count > 0 {
                    return false;
                }
            }
            true
        }
    }

    fn apply_foreground_window(state: &mut ListenerState, fg_hwnd: HWND, seed_press: bool) {
        if !state.enabled {
            set_raw_mouse_armed(state, false);
            state.tracker.on_cancel();
            return;
        }
        if is_desktop_top_level_window(fg_hwnd) {
            set_raw_mouse_armed(state, true);
            // 从其他软件直接双击桌面空白处时，第一下按下会触发焦点切到桌面：趁左键仍按住无缝衔接首击
            if seed_press
                && is_primary_mouse_button_down()
                && !are_modifier_keys_held()
                && let Some(pt) = cursor_pos()
                && is_point_over_desktop_surface(pt)
            {
                state
                    .tracker
                    .on_primary_down(pt.x, pt.y, monotonic_ms(), true, false);
            }
        } else {
            set_raw_mouse_armed(state, false);
            state.tracker.on_cancel();
        }
    }

    unsafe extern "system" fn foreground_win_event_proc(
        _hook: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        _id_object: i32,
        _id_child: i32,
        _event_thread: u32,
        _event_time: u32,
    ) {
        if event != EVENT_SYSTEM_FOREGROUND {
            return;
        }
        LISTENER.with(|cell| {
            if let Ok(mut state) = cell.try_borrow_mut() {
                apply_foreground_window(&mut state, hwnd, true);
            }
        });
    }

    pub(super) fn set_double_click_toggle_enabled(enabled: bool) -> Result<(), PlatformError> {
        LISTENER.with(|cell| {
            let mut state = cell.borrow_mut();
            if state.enabled == enabled {
                return Ok(());
            }
            if enabled {
                let hook = unsafe {
                    SetWinEventHook(
                        EVENT_SYSTEM_FOREGROUND,
                        EVENT_SYSTEM_FOREGROUND,
                        None,
                        Some(foreground_win_event_proc),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                    )
                };
                if hook.is_invalid() {
                    return Err(PlatformError::new(
                        "注册 Windows 前景窗口监听钩子失败，无法开启双击桌面切换",
                    ));
                }
                state.enabled = true;
                state.foreground_hook = Some(hook);
                state.tracker.on_cancel();
                let fg = unsafe { GetForegroundWindow() };
                apply_foreground_window(&mut state, fg, false);
                Ok(())
            } else {
                state.enabled = false;
                if let Some(hook) = state.foreground_hook.take() {
                    unsafe {
                        let _ = UnhookWinEvent(hook);
                    }
                }
                set_raw_mouse_armed(&mut state, false);
                state.tracker.on_cancel();
                Ok(())
            }
        })
    }

    pub(super) fn sync_double_click_foreground_state() {
        LISTENER.with(|cell| {
            if let Ok(mut state) = cell.try_borrow_mut()
                && state.enabled
            {
                let fg = unsafe { GetForegroundWindow() };
                apply_foreground_window(&mut state, fg, false);
            }
        });
    }

    pub(super) fn shutdown_double_click_listener() {
        let _ = set_double_click_toggle_enabled(false);
    }

    pub(super) fn handle_raw_input_message(lparam: LPARAM) -> bool {
        let mut raw = RAWINPUT::default();
        let mut size = std::mem::size_of::<RAWINPUT>() as u32;
        let read = unsafe {
            GetRawInputData(
                HRAWINPUT(lparam.0 as *mut c_void),
                RID_INPUT,
                Some((&raw mut raw).cast::<c_void>()),
                &raw mut size,
                std::mem::size_of::<RAWINPUTHEADER>() as u32,
            )
        };
        if read == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE.0 {
            return false;
        }

        let button_flags = u32::from(unsafe { raw.data.mouse.Anonymous.Anonymous.usButtonFlags });
        // 绝大部分 WM_INPUT 是纯鼠标移动（button_flags == 0），纳秒级直接返回，绝不查窗口或光标
        if button_flags == 0 {
            return false;
        }

        let swapped = is_primary_button_swapped();
        let (primary_down, primary_up, secondary_down) = if swapped {
            (
                RI_MOUSE_RIGHT_BUTTON_DOWN,
                RI_MOUSE_RIGHT_BUTTON_UP,
                RI_MOUSE_LEFT_BUTTON_DOWN,
            )
        } else {
            (
                RI_MOUSE_LEFT_BUTTON_DOWN,
                RI_MOUSE_LEFT_BUTTON_UP,
                RI_MOUSE_RIGHT_BUTTON_DOWN,
            )
        };

        let other_down_mask =
            secondary_down | RI_MOUSE_MIDDLE_BUTTON_DOWN | RI_MOUSE_BUTTON_4_DOWN | RI_MOUSE_BUTTON_5_DOWN;
        if (button_flags & other_down_mask) != 0 {
            LISTENER.with(|cell| {
                if let Ok(mut state) = cell.try_borrow_mut() {
                    state.tracker.on_cancel();
                }
            });
            return false;
        }

        let has_down = (button_flags & primary_down) != 0;
        let has_up = (button_flags & primary_up) != 0;
        if !has_down && !has_up {
            return false;
        }

        let Some(pt) = cursor_pos() else {
            return false;
        };
        let now_ms = monotonic_ms();
        let modifiers = are_modifier_keys_held();

        LISTENER.with(|cell| {
            let Ok(mut state) = cell.try_borrow_mut() else {
                return false;
            };
            if !state.enabled || !state.raw_input_armed {
                return false;
            }

            if has_down {
                let on_desktop = is_point_over_desktop_surface(pt);
                state
                    .tracker
                    .on_primary_down(pt.x, pt.y, now_ms, on_desktop, modifiers);
            }

            if has_up {
                let on_blank = is_point_on_blank_desktop(pt);
                let max_interval_ms = u64::from(unsafe { GetDoubleClickTime() }.clamp(200, 1200));
                let max_dx = unsafe { GetSystemMetrics(SM_CXDOUBLECLK) }.max(6);
                let max_dy = unsafe { GetSystemMetrics(SM_CYDOUBLECLK) }.max(6);
                return state.tracker.on_primary_up(
                    pt.x,
                    pt.y,
                    now_ms,
                    on_blank,
                    modifiers,
                    max_interval_ms,
                    max_dx,
                    max_dy,
                );
            }
            false
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_blank_desktop_double_click_within_interval_and_tolerance() {
        let mut tracker = DesktopDoubleClickTracker::default();
        tracker.on_primary_down(500, 300, 1000, true, false);
        assert!(!tracker.on_primary_up(502, 301, 1060, true, false, 500, 6, 6));

        tracker.on_primary_down(501, 302, 1220, true, false);
        assert!(tracker.on_primary_up(503, 300, 1280, true, false, 500, 6, 6));

        // 三击在冷却期内不会二次反弹触发
        tracker.on_primary_down(503, 300, 1340, true, false);
        assert!(!tracker.on_primary_up(503, 300, 1390, true, false, 500, 6, 6));
    }

    #[test]
    fn ignores_icon_clicks_marquee_drag_modifiers_and_slow_clicks() {
        let mut tracker = DesktopDoubleClickTracker::default();

        // 点击桌面图标（on_blank_desktop == false）不触发
        tracker.on_primary_down(120, 120, 1000, true, false);
        assert!(!tracker.on_primary_up(120, 120, 1050, false, false, 500, 6, 6));
        tracker.on_primary_down(120, 120, 1180, true, false);
        assert!(!tracker.on_primary_up(120, 120, 1230, false, false, 500, 6, 6));

        // 拖拽框选（释放距离超容差）不触发
        tracker.on_primary_down(400, 400, 2000, true, false);
        assert!(!tracker.on_primary_up(550, 520, 2100, true, false, 500, 6, 6));

        // 按住 Ctrl 修饰键不触发
        tracker.on_primary_down(400, 400, 3000, true, true);
        assert!(!tracker.on_primary_up(400, 400, 3040, true, true, 500, 6, 6));

        // 两次点击间隔超过系统双击阈值不触发
        tracker.on_primary_down(400, 400, 4000, true, false);
        assert!(!tracker.on_primary_up(400, 400, 4050, true, false, 500, 6, 6));
        tracker.on_primary_down(400, 400, 4700, true, false);
        assert!(!tracker.on_primary_up(400, 400, 4750, true, false, 500, 6, 6));
    }

    #[test]
    fn focus_loss_or_cancel_clears_pending_first_click() {
        let mut tracker = DesktopDoubleClickTracker::default();
        tracker.on_primary_down(600, 400, 1000, true, false);
        assert!(!tracker.on_primary_up(600, 400, 1050, true, false, 500, 6, 6));

        // 中途切到其他窗口或右键取消
        tracker.on_cancel();

        tracker.on_primary_down(600, 400, 1200, true, false);
        assert!(!tracker.on_primary_up(600, 400, 1250, true, false, 500, 6, 6));
    }
}
