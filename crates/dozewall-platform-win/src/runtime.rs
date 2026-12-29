use dozewall_core::hotkeys::HotkeyAction;
use dozewall_core::traits::PlatformError;

#[cfg(target_os = "windows")]
use std::ffi::c_void;
#[cfg(target_os = "windows")]
use std::sync::Once;
#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
#[cfg(target_os = "windows")]
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFShutdown, MFStartup};
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
#[cfg(target_os = "windows")]
use windows::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, SetConsoleCtrlHandler,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
#[cfg(target_os = "windows")]
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    PROCESS_MEMORY_COUNTERS_EX2,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_DWORD, RegCloseKey, RegGetValueW, RegOpenKeyExW,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::SystemInformation::GetLocalTime;
#[cfg(target_os = "windows")]
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, GetCurrentProcessId, OpenProcess,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
#[cfg(target_os = "windows")]
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, GetMessageW,
    GetWindowThreadProcessId, IsWindow, KillTimer, MSG, PBT_APMPOWERSTATUSCHANGE, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetTimer, TranslateMessage,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_DISPLAYCHANGE, WM_HOTKEY, WM_INPUT,
    WM_LBUTTONDBLCLK, WM_POWERBROADCAST, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER,
    WM_WTSSESSION_CHANGE, WNDCLASSW, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};
#[cfg(target_os = "windows")]
use windows::core::{BOOL, PWSTR, w};

#[cfg(target_os = "windows")]
const WM_DOZEWALL_SHELL_RESTARTED: u32 = WM_APP + 1;
#[cfg(target_os = "windows")]
const WM_DOZEWALL_DISPLAY_LAYOUT_CHANGED: u32 = WM_APP + 2;
#[cfg(target_os = "windows")]
const WM_DOZEWALL_MEDIA_CALLBACK: u32 = WM_APP + 3;
#[cfg(target_os = "windows")]
const WM_DOZEWALL_REQUEST_QUIT: u32 = WM_APP + 4;
#[cfg(target_os = "windows")]
const WM_DOZEWALL_DIAGNOSTICS_TICK: u32 = WM_APP + 5;
#[cfg(target_os = "windows")]
const WM_DOZEWALL_ENV_CHECK_TICK: u32 = WM_APP + 6;
#[cfg(target_os = "windows")]
pub(crate) const WM_DOZEWALL_TRAY_CALLBACK: u32 = WM_APP + 7;
#[cfg(target_os = "windows")]
const WM_DOZEWALL_TRAY_MENU: u32 = WM_APP + 8;
#[cfg(target_os = "windows")]
const WM_DOZEWALL_TRAY_DBLCLICK: u32 = WM_APP + 9;
#[cfg(target_os = "windows")]
const WM_DOZEWALL_IPC_COMMAND: u32 = WM_APP + 10;
#[cfg(target_os = "windows")]
const WM_DOZEWALL_DESKTOP_DBLCLICK: u32 = WM_APP + 11;
#[cfg(target_os = "windows")]
const WM_DOZEWALL_THEME_CHANGED: u32 = WM_APP + 12;
#[cfg(target_os = "windows")]
const WM_DOZEWALL_HOTKEY: u32 = WM_APP + 13;
#[cfg(target_os = "windows")]
const DIAGNOSTICS_TIMER_ID: usize = 1;
#[cfg(target_os = "windows")]
const ENVIRONMENT_TIMER_ID: usize = 2;
#[cfg(target_os = "windows")]
const ENVIRONMENT_POLL_INTERVAL_MS: u32 = 500;

/// 当前进程的系统物理内存与提交内存快照（字节）。
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessMemorySnapshot {
    /// 专用工作集（与 Windows 任务管理器“进程”页默认显示的“内存”列口径一致）。
    pub private_working_set_bytes: Option<u64>,
    /// 总工作集（含与系统共享的 DLL 只读页）。
    pub working_set_bytes: u64,
    /// 专用提交字节（已向操作系统承诺的私有虚拟内存）。
    pub private_commit_bytes: u64,
}

#[cfg(target_os = "windows")]
static WATCHER_HWND_RAW: AtomicIsize = AtomicIsize::new(0);
#[cfg(target_os = "windows")]
static TASKBAR_CREATED_MSG_ID: AtomicU32 = AtomicU32::new(0);
#[cfg(target_os = "windows")]
static SESSION_LOCKED: AtomicBool = AtomicBool::new(false);

/// Windows 系统桌面拓扑、外壳、环境巡检、托盘交互与异步媒体引擎通知事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WinDesktopEvent {
    /// Windows 资源管理器（`explorer.exe`）重启，原有桌面父窗口与系统托盘已重建。
    ShellRestarted,
    /// 显示器插拔、主副屏切换、坐标重排或分辨率/缩放改变。
    DisplayLayoutChanged,
    /// 后台视频引擎投递了新的异步状态通知。
    MediaEngineNotification,
    /// 一次性稳态诊断采样定时器到期（用于视频起播稳定后输出内存与显存基线）。
    DiagnosticsTimer,
    /// 环境巡检触发（定时 500ms 窗口遮挡检测，或锁屏/解锁/电源切换立即触发）。
    EnvironmentCheckTick,
    /// 用户右键点击系统托盘图标，请求弹出控制菜单。
    TrayContextMenuRequested,
    /// 用户左键双击系统托盘图标，快捷打开管理界面。
    TrayDoubleClicked,
    /// 本地 IPC 管道收到来自 `dozewall-ui` 或命令行的新控制指令。
    IpcCommandReceived,
    /// 用户双击了桌面空白区域，请求一键切换桌面图标显隐。
    DesktopBlankDoubleClicked,
    /// Windows 系统深浅色外观设置发生变更（收到 `WM_SETTINGCHANGE`）。
    SystemThemeChanged,
    /// 用户按下了已注册的系统托管全局快捷键。
    HotkeyPressed(HotkeyAction),
}

/// 后台守护进程单实例互斥守卫（防止重复启动多个 `dozewalld` 实例互相争抢桌面夹层）。
pub struct SingleInstanceGuard {
    #[cfg(target_os = "windows")]
    handle: HANDLE,
}

impl SingleInstanceGuard {
    /// 尝试抢占全局守护单实例锁；返回 `Ok(Some(guard))` 表示当前为唯一实例，返回 `Ok(None)` 表示后台已在运行。
    pub fn try_acquire() -> Result<Option<Self>, PlatformError> {
        #[cfg(target_os = "windows")]
        unsafe {
            let handle = CreateMutexW(None, false, w!("Local\\DozeWallDaemonSingleInstance"))
                .map_err(|e| PlatformError::new(format!("创建单实例互斥锁失败: {e}")))?;
            if handle.is_invalid() {
                return Err(PlatformError::new("单实例互斥锁句柄无效"));
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return Ok(None);
            }
            Ok(Some(Self { handle }))
        }

        #[cfg(not(target_os = "windows"))]
        {
            Ok(Some(Self {}))
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        unsafe {
            if !self.handle.is_invalid() {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

/// 查找并拉起位于当前可执行文件同目录下的配套二进制（如由 `dozewalld` 拉起 `dozewall-ui.exe`，或反之）。
pub fn spawn_sibling_executable(base_name: &str, args: &[&str]) -> Result<(), PlatformError> {
    let current_exe = std::env::current_exe()
        .map_err(|e| PlatformError::new(format!("获取当前程序路径失败: {e}")))?;
    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| PlatformError::new("无法解析当前程序所在目录"))?;

    #[cfg(target_os = "windows")]
    let file_name = if base_name.ends_with(".exe") {
        base_name.to_string()
    } else {
        format!("{base_name}.exe")
    };
    #[cfg(not(target_os = "windows"))]
    let file_name = base_name.trim_end_matches(".exe").to_string();

    let target = exe_dir.join(&file_name);
    if !target.exists() {
        return Err(PlatformError::new(format!(
            "未在同目录找到配套程序: {}",
            target.display()
        )));
    }

    let mut cmd = std::process::Command::new(&target);
    cmd.args(args);
    cmd.spawn()
        .map_err(|e| PlatformError::new(format!("启动 {} 失败: {e}", target.display())))?;
    Ok(())
}

#[cfg(target_os = "windows")]
pub(crate) fn watcher_hwnd_raw() -> isize {
    WATCHER_HWND_RAW.load(Ordering::SeqCst)
}

#[cfg(target_os = "windows")]
pub(crate) fn is_session_locked() -> bool {
    SESSION_LOCKED.load(Ordering::SeqCst)
}

/// 若进程从终端（如 PowerShell / CMD）启动，尝试附着父终端以便输出 `--help` 或设备枚举结果；
/// 双击启动或脱离终端时静默忽略，绝不弹出多余黑框控制台。
pub fn try_attach_parent_console() {
    #[cfg(target_os = "windows")]
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

/// 向主事件循环投递安全退出消息（供托盘菜单“退出并恢复原桌面”调用）。
pub fn request_quit() {
    #[cfg(target_os = "windows")]
    {
        let raw = WATCHER_HWND_RAW.load(Ordering::SeqCst);
        if raw != 0 {
            let hwnd = HWND(raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_DOZEWALL_REQUEST_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// 当用户从系统托盘点击「退出并恢复原桌面」时，优雅关闭同机打开的 `dozewall-ui.exe` 管理窗口。
pub fn close_sibling_ui_windows() {
    #[cfg(target_os = "windows")]
    unsafe {
        let my_pid = GetCurrentProcessId();
        let _ = EnumWindows(Some(close_ui_window_enum_proc), LPARAM(my_pid as isize));
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn close_ui_window_enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let my_pid = lparam.0 as u32;
    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&raw mut pid));
        if pid == 0 || pid == my_pid {
            return BOOL(1);
        }
        let Ok(proc_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return BOOL(1);
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &raw mut len,
        )
        .is_ok();
        let _ = CloseHandle(proc_handle);
        if ok && len > 0 {
            let path = String::from_utf16_lossy(&buf[..len as usize]).to_ascii_lowercase();
            if path.ends_with("\\dozewall-ui.exe") {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
    BOOL(1)
}

/// 返回本地时间 `HH:MM:SS` 文本（用于记录遮挡暂停与深度休眠切换历史）。
pub fn local_time_hms() -> String {
    #[cfg(target_os = "windows")]
    unsafe {
        let st = GetLocalTime();
        format!("{:02}:{:02}:{:02}", st.wHour, st.wMinute, st.wSecond)
    }

    #[cfg(not(target_os = "windows"))]
    {
        "00:00:00".to_string()
    }
}

/// 获取本地 `YYYY-MM-DD HH:MM:SS` 日期时间戳（供持久化滚动日志落盘使用）。
pub fn local_datetime_ymdhms() -> String {
    #[cfg(target_os = "windows")]
    unsafe {
        let st = GetLocalTime();
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        )
    }

    #[cfg(not(target_os = "windows"))]
    {
        dozewall_core::logging::utc_datetime_ymdhms()
    }
}

/// 返回本地当前时间距离今日 00:00 的分钟数（`0..1440`，供日夜定时切换扩展纯本地判断）。
pub fn local_minutes_of_day() -> u16 {
    #[cfg(target_os = "windows")]
    unsafe {
        let st = GetLocalTime();
        st.wHour.saturating_mul(60).saturating_add(st.wMinute)
    }

    #[cfg(not(target_os = "windows"))]
    {
        12 * 60
    }
}

/// 查询当前 Windows 是否启用了系统深色外观（读取 `Personalize\AppsUseLightTheme`，纯本地零联网）。
pub fn is_system_dark_mode() -> Option<bool> {
    #[cfg(target_os = "windows")]
    unsafe {
        let mut hkey = HKEY::default();
        let opened = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            None,
            KEY_READ,
            &raw mut hkey,
        );
        if opened.0 != 0 {
            return None;
        }
        let mut val: u32 = 1;
        let mut cb = std::mem::size_of::<u32>() as u32;
        let status = RegGetValueW(
            hkey,
            None,
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut val).cast::<c_void>()),
            Some(&raw mut cb),
        );
        let _ = RegCloseKey(hkey);
        (status.0 == 0).then_some(val == 0)
    }

    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// 采集当前后台进程的实时内存占用快照。
pub fn query_process_memory_snapshot() -> Option<ProcessMemorySnapshot> {
    #[cfg(target_os = "windows")]
    unsafe {
        let proc_handle = GetCurrentProcess();
        let mut pmc2 = PROCESS_MEMORY_COUNTERS_EX2 {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
            ..Default::default()
        };
        if GetProcessMemoryInfo(
            proc_handle,
            (&raw mut pmc2).cast::<PROCESS_MEMORY_COUNTERS>(),
            pmc2.cb,
        )
        .is_ok()
        {
            return Some(ProcessMemorySnapshot {
                private_working_set_bytes: Some(pmc2.PrivateWorkingSetSize as u64),
                working_set_bytes: pmc2.WorkingSetSize as u64,
                private_commit_bytes: pmc2.PrivateUsage as u64,
            });
        }

        let mut pmc_ex = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        if GetProcessMemoryInfo(
            proc_handle,
            (&raw mut pmc_ex).cast::<PROCESS_MEMORY_COUNTERS>(),
            pmc_ex.cb,
        )
        .is_ok()
        {
            return Some(ProcessMemorySnapshot {
                private_working_set_bytes: None,
                working_set_bytes: pmc_ex.WorkingSetSize as u64,
                private_commit_bytes: pmc_ex.PrivateUsage as u64,
            });
        }
        None
    }

    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// 预约一次延迟触发的稳态诊断通知（覆盖此前尚未触发的同一定时器，触发一次后自动取消）。
pub fn schedule_diagnostics_snapshot_ms(delay_ms: u32) {
    #[cfg(target_os = "windows")]
    {
        let raw = WATCHER_HWND_RAW.load(Ordering::SeqCst);
        if raw != 0 {
            let hwnd = HWND(raw as *mut c_void);
            unsafe {
                let _ = SetTimer(Some(hwnd), DIAGNOSTICS_TIMER_ID, delay_ms, None);
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = delay_ms;
    }
}

/// 由本地命名管道监听线程调用，唤醒主线程事件循环立即处理来自 `dozewall-ui` 的指令。
#[cfg(target_os = "windows")]
pub(crate) fn notify_main_loop_ipc_command() {
    let raw = WATCHER_HWND_RAW.load(Ordering::SeqCst);
    if raw != 0 {
        let hwnd = HWND(raw as *mut c_void);
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_DOZEWALL_IPC_COMMAND, WPARAM(0), LPARAM(0));
        }
    }
}

/// 由 Media Foundation 后台线程调用，通过主线程监听窗口句柄可靠投递通知（杜绝进入事件循环前丢消息）。
#[cfg(target_os = "windows")]
pub fn notify_main_loop_media_event() {
    let raw = WATCHER_HWND_RAW.load(Ordering::SeqCst);
    if raw != 0 {
        let hwnd = HWND(raw as *mut c_void);
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_DOZEWALL_MEDIA_CALLBACK, WPARAM(0), LPARAM(0));
        }
    }
}

/// Windows 平台进程级运行环境守卫（负责高分屏物理像素感知、COM、Media Foundation 与主消息接收窗口托管）。
pub struct WinProcessGuard {
    #[cfg(target_os = "windows")]
    watcher_hwnd_raw: isize,
    #[cfg(target_os = "windows")]
    wts_registered: bool,
    #[cfg(target_os = "windows")]
    mf_started: bool,
    #[cfg(target_os = "windows")]
    com_uninit_needed: bool,
}

impl WinProcessGuard {
    /// 初始化常驻后台主守护进程运行环境（高分屏物理像素感知、COM、隐藏监听窗口与锁屏会话通知）。
    ///
    /// 注意：主守护进程刻意**不调用** `MFStartup` 与 `D3D11CreateDevice`，彻底避免把 Media Foundation
    /// 和 NVIDIA/AMD/Intel 64 位显卡驱动常驻拉进主进程，确保深度休眠及静态壁纸下主进程长期保持 ~12~15 MiB。
    pub fn init() -> Result<Self, PlatformError> {
        Self::init_internal(false, true)
    }

    /// 初始化独立视频解码工作子进程运行环境（高分屏物理像素感知、COM、`MFStartup` 与隐藏监听窗口）。
    pub fn init_video_worker() -> Result<Self, PlatformError> {
        Self::init_internal(true, false)
    }

    fn init_internal(enable_mf: bool, enable_wts: bool) -> Result<Self, PlatformError> {
        #[cfg(target_os = "windows")]
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            if hr.is_err() {
                return Err(PlatformError::new(format!(
                    "初始化 Windows COM 环境失败: {hr:?}"
                )));
            }

            if enable_mf && let Err(err) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                CoUninitialize();
                return Err(PlatformError::new(format!(
                    "初始化 Windows Media Foundation 硬件媒体子系统失败: {err}"
                )));
            }

            let taskbar_msg = RegisterWindowMessageW(w!("TaskbarCreated"));
            TASKBAR_CREATED_MSG_ID.store(taskbar_msg, Ordering::SeqCst);

            let watcher_hwnd = match create_shell_watcher_window() {
                Ok(hwnd) => hwnd,
                Err(err) => {
                    if enable_mf {
                        let _ = MFShutdown();
                    }
                    CoUninitialize();
                    return Err(err);
                }
            };
            let raw = watcher_hwnd.0 as isize;
            WATCHER_HWND_RAW.store(raw, Ordering::SeqCst);
            SESSION_LOCKED.store(false, Ordering::SeqCst);
            let wts_registered = if enable_wts {
                WTSRegisterSessionNotification(watcher_hwnd, NOTIFY_FOR_THIS_SESSION).is_ok()
            } else {
                false
            };

            Ok(Self {
                watcher_hwnd_raw: raw,
                wts_registered,
                mf_started: enable_mf,
                com_uninit_needed: true,
            })
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = (enable_mf, enable_wts);
            Ok(Self {})
        }
    }
}

impl Drop for WinProcessGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        unsafe {
            crate::hotkeys::unregister_all_global_hotkeys();
            crate::desktop_icons::shutdown_double_click_listener();
            WATCHER_HWND_RAW.store(0, Ordering::SeqCst);
            if self.watcher_hwnd_raw != 0 {
                let hwnd = HWND(self.watcher_hwnd_raw as *mut c_void);
                if self.wts_registered && IsWindow(Some(hwnd)).as_bool() {
                    let _ = WTSUnRegisterSessionNotification(hwnd);
                }
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = DestroyWindow(hwnd);
                }
            }
            if self.mf_started {
                let _ = MFShutdown();
            }
            if self.com_uninit_needed {
                CoUninitialize();
            }
        }
    }
}

/// 运行零轮询阻塞式 Win32 消息循环，分发桌面外壳重启、屏幕布局变更与异步视频就绪通知。
pub fn run_event_loop<F>(mut on_desktop_event: F) -> Result<(), PlatformError>
where
    F: FnMut(WinDesktopEvent),
{
    #[cfg(target_os = "windows")]
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(console_ctrl_handler), true);
        let watcher_raw = WATCHER_HWND_RAW.load(Ordering::SeqCst);
        let watcher_hwnd = HWND(watcher_raw as *mut c_void);
        if watcher_raw != 0 {
            let _ = SetTimer(
                Some(watcher_hwnd),
                ENVIRONMENT_TIMER_ID,
                ENVIRONMENT_POLL_INTERVAL_MS,
                None,
            );
        }
        // 进入阻塞等待前先排空一次在初始化阶段可能已经到达的异步媒体事件
        on_desktop_event(WinDesktopEvent::MediaEngineNotification);

        let mut msg = MSG::default();
        loop {
            let ret = GetMessageW(&raw mut msg, None, 0, 0);
            if ret.0 <= 0 {
                break;
            }

            match msg.message {
                WM_DOZEWALL_SHELL_RESTARTED => {
                    on_desktop_event(WinDesktopEvent::ShellRestarted);
                    continue;
                }
                WM_DOZEWALL_DISPLAY_LAYOUT_CHANGED => {
                    on_desktop_event(WinDesktopEvent::DisplayLayoutChanged);
                    continue;
                }
                WM_DOZEWALL_MEDIA_CALLBACK => {
                    on_desktop_event(WinDesktopEvent::MediaEngineNotification);
                    continue;
                }
                WM_DOZEWALL_DIAGNOSTICS_TICK => {
                    on_desktop_event(WinDesktopEvent::DiagnosticsTimer);
                    continue;
                }
                WM_DOZEWALL_ENV_CHECK_TICK => {
                    on_desktop_event(WinDesktopEvent::EnvironmentCheckTick);
                    continue;
                }
                WM_DOZEWALL_TRAY_MENU => {
                    on_desktop_event(WinDesktopEvent::TrayContextMenuRequested);
                    continue;
                }
                WM_DOZEWALL_TRAY_DBLCLICK => {
                    on_desktop_event(WinDesktopEvent::TrayDoubleClicked);
                    continue;
                }
                WM_DOZEWALL_IPC_COMMAND => {
                    on_desktop_event(WinDesktopEvent::IpcCommandReceived);
                    continue;
                }
                WM_DOZEWALL_DESKTOP_DBLCLICK => {
                    on_desktop_event(WinDesktopEvent::DesktopBlankDoubleClicked);
                    continue;
                }
                WM_DOZEWALL_THEME_CHANGED => {
                    on_desktop_event(WinDesktopEvent::SystemThemeChanged);
                    continue;
                }
                WM_DOZEWALL_HOTKEY => {
                    if let Some(action) = HotkeyAction::from_numeric_id(msg.wParam.0 as u32) {
                        on_desktop_event(WinDesktopEvent::HotkeyPressed(action));
                    }
                    continue;
                }
                WM_DOZEWALL_REQUEST_QUIT => {
                    PostQuitMessage(0);
                    continue;
                }
                _ => {}
            }

            let _ = TranslateMessage(&raw const msg);
            DispatchMessageW(&raw const msg);
        }

        if watcher_raw != 0 && IsWindow(Some(watcher_hwnd)).as_bool() {
            let _ = KillTimer(Some(watcher_hwnd), ENVIRONMENT_TIMER_ID);
            let _ = KillTimer(Some(watcher_hwnd), DIAGNOSTICS_TIMER_ID);
        }
        let _ = SetConsoleCtrlHandler(Some(console_ctrl_handler), false);
        Ok(())
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = &mut on_desktop_event;
        Err(PlatformError::new(
            "Windows 事件循环仅可在 Windows 系统上运行",
        ))
    }
}

#[cfg(target_os = "windows")]
fn create_shell_watcher_window() -> Result<HWND, PlatformError> {
    static REGISTER_WATCHER_ONCE: Once = Once::new();
    let mut reg_err: Option<String> = None;

    REGISTER_WATCHER_ONCE.call_once(|| unsafe {
        let Ok(hinstance) = GetModuleHandleW(None) else {
            reg_err = Some("获取模块句柄失败".to_string());
            return;
        };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(watcher_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: w!("DozeWallShellWatcher"),
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            reg_err = Some("注册系统广播监听窗口类失败".to_string());
        }
    });

    if let Some(err) = reg_err {
        return Err(PlatformError::new(err));
    }

    unsafe {
        let hinstance = GetModuleHandleW(None)
            .map_err(|e| PlatformError::new(format!("获取模块句柄失败: {e}")))?;
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("DozeWallShellWatcher"),
            w!("DozeWallWatcher"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .map_err(|e| PlatformError::new(format!("创建系统广播监听窗口失败: {e}")))
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn watcher_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let taskbar_created = TASKBAR_CREATED_MSG_ID.load(Ordering::SeqCst);
    if taskbar_created != 0 && msg == taskbar_created {
        unsafe {
            let _ = PostMessageW(
                Some(hwnd),
                WM_DOZEWALL_SHELL_RESTARTED,
                WPARAM(0),
                LPARAM(0),
            );
        }
        return LRESULT(0);
    }

    if msg == WM_DISPLAYCHANGE {
        unsafe {
            let _ = PostMessageW(
                Some(hwnd),
                WM_DOZEWALL_DISPLAY_LAYOUT_CHANGED,
                WPARAM(0),
                LPARAM(0),
            );
        }
        return LRESULT(0);
    }

    if msg == WM_TIMER {
        if wparam.0 == DIAGNOSTICS_TIMER_ID {
            unsafe {
                let _ = KillTimer(Some(hwnd), DIAGNOSTICS_TIMER_ID);
                let _ = PostMessageW(
                    Some(hwnd),
                    WM_DOZEWALL_DIAGNOSTICS_TICK,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            return LRESULT(0);
        }
        if wparam.0 == ENVIRONMENT_TIMER_ID {
            unsafe {
                let _ = PostMessageW(
                    Some(hwnd),
                    WM_DOZEWALL_ENV_CHECK_TICK,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            return LRESULT(0);
        }
    }

    if msg == WM_WTSSESSION_CHANGE {
        let event_code = wparam.0 as u32;
        if event_code == WTS_SESSION_LOCK {
            SESSION_LOCKED.store(true, Ordering::SeqCst);
            unsafe {
                let _ = PostMessageW(
                    Some(hwnd),
                    WM_DOZEWALL_ENV_CHECK_TICK,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            return LRESULT(0);
        }
        if event_code == WTS_SESSION_UNLOCK {
            SESSION_LOCKED.store(false, Ordering::SeqCst);
            unsafe {
                let _ = PostMessageW(
                    Some(hwnd),
                    WM_DOZEWALL_ENV_CHECK_TICK,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            return LRESULT(0);
        }
    }

    if msg == WM_POWERBROADCAST && wparam.0 as u32 == PBT_APMPOWERSTATUSCHANGE {
        unsafe {
            let _ = PostMessageW(
                Some(hwnd),
                WM_DOZEWALL_ENV_CHECK_TICK,
                WPARAM(0),
                LPARAM(0),
            );
        }
        return LRESULT(0);
    }

    if msg == WM_DOZEWALL_TRAY_CALLBACK {
        let mouse_msg = (lparam.0 & 0xFFFF) as u32;
        if mouse_msg == WM_RBUTTONUP {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_DOZEWALL_TRAY_MENU, WPARAM(0), LPARAM(0));
            }
            return LRESULT(0);
        }
        if mouse_msg == WM_LBUTTONDBLCLK {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_DOZEWALL_TRAY_DBLCLICK, WPARAM(0), LPARAM(0));
            }
            return LRESULT(0);
        }
        return LRESULT(0);
    }

    if msg == WM_SETTINGCHANGE {
        unsafe {
            let _ = PostMessageW(
                Some(hwnd),
                WM_DOZEWALL_THEME_CHANGED,
                WPARAM(0),
                LPARAM(0),
            );
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    if msg == WM_HOTKEY {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_DOZEWALL_HOTKEY, wparam, LPARAM(0));
        }
        return LRESULT(0);
    }

    if msg == WM_INPUT {
        if crate::desktop_icons::handle_raw_input_message(lparam) {
            unsafe {
                let _ = PostMessageW(
                    Some(hwnd),
                    WM_DOZEWALL_DESKTOP_DBLCLICK,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
        // 按 MSDN 要求，处理完 WM_INPUT 后必须继续交由 DefWindowProcW 清理内部资源
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    if msg == WM_CLOSE {
        unsafe {
            PostQuitMessage(0);
        }
        return LRESULT(0);
    }

    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn console_ctrl_handler(_ctrl_type: u32) -> BOOL {
    let raw = WATCHER_HWND_RAW.load(Ordering::SeqCst);
    if raw != 0 {
        let hwnd = HWND(raw as *mut c_void);
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_DOZEWALL_REQUEST_QUIT, WPARAM(0), LPARAM(0));
        }
        return BOOL(1);
    }
    BOOL(0)
}
