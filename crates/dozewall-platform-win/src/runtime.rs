use dozewall_core::traits::PlatformError;

#[cfg(target_os = "windows")]
use std::ffi::c_void;
#[cfg(target_os = "windows")]
use std::sync::Once;
#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
#[cfg(target_os = "windows")]
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_NOSOCKET, MFShutdown, MFStartup};
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
#[cfg(target_os = "windows")]
use windows::Win32::System::Console::SetConsoleCtrlHandler;
#[cfg(target_os = "windows")]
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
#[cfg(target_os = "windows")]
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, IsWindow, MSG,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, TranslateMessage,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_DISPLAYCHANGE, WNDCLASSW,
};
#[cfg(target_os = "windows")]
use windows::core::{BOOL, w};

#[cfg(target_os = "windows")]
const WM_DOZEWALL_SHELL_RESTARTED: u32 = WM_APP + 1;
#[cfg(target_os = "windows")]
const WM_DOZEWALL_DISPLAY_LAYOUT_CHANGED: u32 = WM_APP + 2;
#[cfg(target_os = "windows")]
const WM_DOZEWALL_MEDIA_CALLBACK: u32 = WM_APP + 3;
#[cfg(target_os = "windows")]
const WM_DOZEWALL_REQUEST_QUIT: u32 = WM_APP + 4;

#[cfg(target_os = "windows")]
static WATCHER_HWND_RAW: AtomicIsize = AtomicIsize::new(0);
#[cfg(target_os = "windows")]
static TASKBAR_CREATED_MSG_ID: AtomicU32 = AtomicU32::new(0);

/// Windows 系统桌面拓扑、外壳与异步媒体引擎通知事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WinDesktopEvent {
    /// Windows 资源管理器（`explorer.exe`）重启，原有桌面父窗口已重建。
    ShellRestarted,
    /// 显示器插拔、主副屏切换、坐标重排或分辨率/缩放改变。
    DisplayLayoutChanged,
    /// 后台 Media Foundation 视频引擎投递了新的异步状态通知。
    MediaEngineNotification,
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
    mf_started: bool,
    #[cfg(target_os = "windows")]
    com_uninit_needed: bool,
}

impl WinProcessGuard {
    /// 初始化 Per-Monitor V2 高分屏物理像素感知、COM、Media Foundation，并预先创建主线程隐藏监听窗口。
    pub fn init() -> Result<Self, PlatformError> {
        #[cfg(target_os = "windows")]
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            if hr.is_err() {
                return Err(PlatformError::new(format!(
                    "初始化 Windows COM 环境失败: {hr:?}"
                )));
            }

            if let Err(err) = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) {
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
                    let _ = MFShutdown();
                    CoUninitialize();
                    return Err(err);
                }
            };
            let raw = watcher_hwnd.0 as isize;
            WATCHER_HWND_RAW.store(raw, Ordering::SeqCst);

            Ok(Self {
                watcher_hwnd_raw: raw,
                mf_started: true,
                com_uninit_needed: true,
            })
        }

        #[cfg(not(target_os = "windows"))]
        {
            Ok(Self {})
        }
    }
}

impl Drop for WinProcessGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        unsafe {
            WATCHER_HWND_RAW.store(0, Ordering::SeqCst);
            if self.watcher_hwnd_raw != 0 {
                let hwnd = HWND(self.watcher_hwnd_raw as *mut c_void);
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
                WM_DOZEWALL_REQUEST_QUIT => {
                    PostQuitMessage(0);
                    continue;
                }
                _ => {}
            }

            let _ = TranslateMessage(&raw const msg);
            DispatchMessageW(&raw const msg);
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
