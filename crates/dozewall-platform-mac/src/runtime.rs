//! macOS 运行时守卫、单实例文件锁、Mach 内存采样（与活动监视器口径一致）与零轮询 AppKit 主事件循环。

use std::path::PathBuf;
use std::process::Command;

use dozewall_core::hotkeys::HotkeyAction;
use dozewall_core::traits::PlatformError;

use crate::tray::TrayMenuAction;

/// 守护进程实测内存占用快照（与 Windows 端字段保持一致）。
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessMemorySnapshot {
    /// macOS `phys_footprint`（与“活动监视器”内存列完全一致）。
    pub private_working_set_bytes: Option<u64>,
    /// Mach `resident_size`（总常驻工作集）。
    pub working_set_bytes: u64,
    /// Mach `internal` 私有匿名内存提交。
    pub private_commit_bytes: u64,
}

/// 投递给守护主循环的平台事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacDesktopEvent {
    ShellRestarted,
    DisplayLayoutChanged,
    EnvironmentCheckTick,
    MediaEngineNotification,
    IpcCommandReceived,
    DiagnosticsTimer,
    SystemThemeChanged,
    HotkeyPressed(HotkeyAction),
    TrayAction(TrayMenuAction),
}

/// 初始化 macOS AppKit 运行环境（设为无 Dock 图标的纯菜单栏后台应用 `Accessory`）。
pub struct MacProcessGuard;

impl MacProcessGuard {
    pub fn init() -> Result<Self, PlatformError> {
        #[cfg(target_os = "macos")]
        {
            use objc2::MainThreadMarker;
            use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

            let mtm = MainThreadMarker::new()
                .ok_or_else(|| PlatformError::new("DozeWall 后台守护必须在 macOS 主线程初始化"))?;
            let app = NSApplication::sharedApplication(mtm);
            app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        }
        Ok(Self)
    }
}

/// 基于内核 `flock` 的跨进程单实例独占锁（进程异常终止后由内核自动回收，绝不留死锁文件）。
pub struct SingleInstanceGuard {
    #[cfg(unix)]
    _file: std::fs::File,
}

impl SingleInstanceGuard {
    pub fn try_acquire() -> Result<Option<Self>, PlatformError> {
        #[cfg(unix)]
        {
            use std::fs::{self, OpenOptions};
            use std::os::unix::io::AsRawFd;

            let dir = dozewall_core::config::app_data_dir();
            fs::create_dir_all(&dir)
                .map_err(|e| PlatformError::new(format!("创建应用数据目录失败: {e}")))?;
            let lock_path = dir.join("dozewalld.lock");
            let file = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&lock_path)
                .map_err(|e| PlatformError::new(format!("打开单实例锁文件失败: {e}")))?;

            const LOCK_EX: i32 = 2;
            const LOCK_NB: i32 = 4;
            unsafe extern "C" {
                fn flock(fd: i32, operation: i32) -> i32;
            }
            let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
            if rc != 0 {
                return Ok(None);
            }
            Ok(Some(Self { _file: file }))
        }

        #[cfg(not(unix))]
        {
            Ok(Some(Self {}))
        }
    }
}

/// 为 `dozewall-ui`（WKWebView 管理窗口）安装标准 macOS 应用与编辑菜单，
/// 确保输入框内的 `Cmd+C / Cmd+V / Cmd+X / Cmd+A / Cmd+Z` 与窗口 `Cmd+W / Cmd+Q` 快捷键原生生效。
pub fn install_ui_standard_menu() {
    #[cfg(target_os = "macos")]
    {
        use objc2::{MainThreadMarker, sel};
        use objc2_app_kit::{NSApplication, NSMenu, NSMenuItem};
        use objc2_foundation::NSString;

        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        let main_menu = NSMenu::new(mtm);

        // 1. 应用菜单（DozeWall -> 退出）
        let app_menu_item = NSMenuItem::new(mtm);
        let app_menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str("DozeWall"));
        let quit_item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                &NSString::from_str("退出 DozeWall 管理中心"),
                Some(sel!(terminate:)),
                &NSString::from_str("q"),
            )
        };
        app_menu.addItem(&quit_item);
        app_menu_item.setSubmenu(Some(&app_menu));
        main_menu.addItem(&app_menu_item);

        // 2. 编辑菜单（撤销/剪切/复制/粘贴/全选 -> 让 WKWebView 输入框支持 Cmd+C/V/A）
        let edit_menu_item = NSMenuItem::new(mtm);
        let edit_menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str("编辑"));
        let entries: [(&str, objc2::runtime::Sel, &str); 6] = [
            ("撤销", sel!(undo:), "z"),
            ("剪切", sel!(cut:), "x"),
            ("复制", sel!(copy:), "c"),
            ("粘贴", sel!(paste:), "v"),
            ("全选", sel!(selectAll:), "a"),
            ("关闭窗口", sel!(performClose:), "w"),
        ];
        for (title, action, key) in entries {
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str(title),
                    Some(action),
                    &NSString::from_str(key),
                )
            };
            edit_menu.addItem(&item);
        }
        edit_menu_item.setSubmenu(Some(&edit_menu));
        main_menu.addItem(&edit_menu_item);

        app.setMainMenu(Some(&main_menu));
    }
}

/// 兼容 Windows 端接口的空实现（macOS 终端原生直接附着输出）。
pub fn try_attach_parent_console() {}

/// 获取当前本地 `HH:MM:SS` 时间戳用于事件日志。
pub fn local_time_hms() -> String {
    let dt = local_datetime_ymdhms();
    dt.split_whitespace()
        .nth(1)
        .unwrap_or("00:00:00")
        .to_string()
}

/// 获取当前本地 `YYYY-MM-DD HH:MM:SS` 日期时间戳用于持久化滚动日志。
pub fn local_datetime_ymdhms() -> String {
    #[cfg(unix)]
    {
        #[repr(C)]
        struct Tm {
            tm_sec: i32,
            tm_min: i32,
            tm_hour: i32,
            tm_mday: i32,
            tm_mon: i32,
            tm_year: i32,
            tm_wday: i32,
            tm_yday: i32,
            tm_isdst: i32,
            tm_gmtoff: isize,
            tm_zone: *const i8,
        }
        unsafe extern "C" {
            fn time(t: *mut isize) -> isize;
            fn localtime_r(timep: *const isize, result: *mut Tm) -> *mut Tm;
        }
        unsafe {
            let mut now: isize = 0;
            time(&raw mut now);
            let mut tm = std::mem::zeroed::<Tm>();
            if !localtime_r(&raw const now, &raw mut tm).is_null() {
                return format!(
                    "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                    tm.tm_year + 1900,
                    tm.tm_mon + 1,
                    tm.tm_mday,
                    tm.tm_hour,
                    tm.tm_min,
                    tm.tm_sec
                );
            }
        }
    }
    dozewall_core::logging::utc_datetime_ymdhms()
}

/// 返回本地当前时间距离今日 00:00 的分钟数（`0..1440`，供日夜定时切换扩展纯本地判断）。
pub fn local_minutes_of_day() -> u16 {
    #[cfg(unix)]
    {
        #[repr(C)]
        struct Tm {
            tm_sec: i32,
            tm_min: i32,
            tm_hour: i32,
            tm_mday: i32,
            tm_mon: i32,
            tm_year: i32,
            tm_wday: i32,
            tm_yday: i32,
            tm_isdst: i32,
            tm_gmtoff: isize,
            tm_zone: *const i8,
        }
        unsafe extern "C" {
            fn time(t: *mut isize) -> isize;
            fn localtime_r(timep: *const isize, result: *mut Tm) -> *mut Tm;
        }
        unsafe {
            let mut now: isize = 0;
            time(&raw mut now);
            let mut tm = std::mem::zeroed::<Tm>();
            if !localtime_r(&raw const now, &raw mut tm).is_null() {
                let h = tm.tm_hour.clamp(0, 23) as u16;
                let m = tm.tm_min.clamp(0, 59) as u16;
                return h * 60 + m;
            }
        }
    }
    12 * 60
}

/// 查询当前 macOS 是否启用了深色外观模式（读取 `NSUserDefaults.AppleInterfaceStyle`，纯本地零联网）。
pub fn is_system_dark_mode() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        use objc2_foundation::{NSString, NSUserDefaults};

        let defaults = NSUserDefaults::standardUserDefaults();
        let key = NSString::from_str("AppleInterfaceStyle");
        let is_dark = defaults
            .stringForKey(&key)
            .is_some_and(|s| s.to_string().eq_ignore_ascii_case("Dark"));
        Some(is_dark)
    }

    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// 通过 macOS Mach `task_info(TASK_VM_INFO)` 查询当前进程的 `phys_footprint`（与活动监视器内存口径一致）。
pub fn query_process_memory_snapshot() -> Option<ProcessMemorySnapshot> {
    #[cfg(target_os = "macos")]
    {
        // `task_vm_info_data_t` 前段布局（mach/task_info.h，Darwin arm64/x86_64 稳定 ABI）
        const TASK_VM_INFO: u32 = 22;
        const TASK_VM_INFO_COUNT: u32 =
            (std::mem::size_of::<TaskVmInfoRaw>() / std::mem::size_of::<u32>()) as u32;

        #[repr(C)]
        struct TaskVmInfoRaw {
            virtual_size: u64,
            region_count: i32,
            page_size: i32,
            resident_size: u64,
            resident_size_peak: u64,
            device: u64,
            device_peak: u64,
            internal: u64,
            internal_peak: u64,
            external: u64,
            external_peak: u64,
            reusable: u64,
            reusable_peak: u64,
            purgeable_volatile_pmap: u64,
            purgeable_volatile_resident: u64,
            purgeable_volatile_virtual: u64,
            compressed: u64,
            compressed_peak: u64,
            compressed_lifetime: u64,
            phys_footprint: u64,
            _tail: [u64; 16],
        }

        unsafe extern "C" {
            static mach_task_self_: u32;
            fn task_info(
                target_task: u32,
                flavor: u32,
                task_info_out: *mut u32,
                task_info_out_cnt: *mut u32,
            ) -> i32;
        }

        let mut info = unsafe { std::mem::zeroed::<TaskVmInfoRaw>() };
        let mut count = TASK_VM_INFO_COUNT;
        let kr = unsafe {
            task_info(
                mach_task_self_,
                TASK_VM_INFO,
                (&raw mut info).cast::<u32>(),
                &raw mut count,
            )
        };
        if kr == 0 {
            return Some(ProcessMemorySnapshot {
                private_working_set_bytes: Some(info.phys_footprint),
                working_set_bytes: info.resident_size,
                private_commit_bytes: info.internal,
            });
        }
    }
    None
}

/// 按名称启动位于当前可执行文件同目录的兄弟程序（如 `dozewalld` <-> `dozewall-ui`）。
pub fn spawn_sibling_executable(stem_name: &str, args: &[&str]) -> Result<(), PlatformError> {
    let exe = std::env::current_exe()
        .map_err(|e| PlatformError::new(format!("获取当前可执行路径失败: {e}")))?;
    let dir = exe
        .parent()
        .ok_or_else(|| PlatformError::new("无法解析当前程序所在目录"))?;
    let target: PathBuf = dir.join(stem_name);
    if !target.is_file() {
        return Err(PlatformError::new(format!(
            "未在同目录找到可执行文件: {}",
            target.display()
        )));
    }
    Command::new(&target)
        .args(args)
        .spawn()
        .map_err(|e| PlatformError::new(format!("启动 {} 失败: {e}", target.display())))?;
    Ok(())
}

/// 向 AppKit 主线程投递一条 IPC 到达事件（由 Unix 域套接字后台监听线程调用，零轮询唤醒）。
pub fn notify_main_loop_ipc_command() {
    post_mac_event(MacDesktopEvent::IpcCommandReceived);
}

/// 安排延迟指定毫秒后触发一次诊断快照事件。
pub fn schedule_diagnostics_snapshot_ms(delay_ms: u32) {
    #[cfg(target_os = "macos")]
    {
        let delay = std::time::Duration::from_millis(u64::from(delay_ms));
        let _ = std::thread::Builder::new()
            .name("dozewall-diag-timer".to_string())
            .spawn(move || {
                std::thread::sleep(delay);
                post_mac_event(MacDesktopEvent::DiagnosticsTimer);
            });
    }
    #[cfg(not(target_os = "macos"))]
    let _ = delay_ms;
}

/// 请求优雅退出 macOS 主事件循环。
pub fn request_quit() {
    #[cfg(target_os = "macos")]
    mac_loop::request_app_stop();
}

/// 当用户从顶部菜单栏点击「退出 DozeWall 并恢复原桌面」时，同步优雅关闭同应用的管理界面（`dozewall-ui`）与 Dock 图标。
pub fn close_sibling_ui_windows() {
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::{NSRunningApplication, NSWorkspace};

        let current = NSRunningApplication::currentApplication();
        let apps = NSWorkspace::sharedWorkspace().runningApplications();
        for i in 0..apps.count() {
            let app = apps.objectAtIndex(i);
            if app == current {
                continue;
            }
            let is_dozewall_ui = app
                .executableURL()
                .and_then(|u| u.lastPathComponent())
                .is_some_and(|name| name.to_string() == "dozewall-ui");
            if is_dozewall_ui {
                let _ = app.terminate();
            }
        }
    }
}

/// 通过 macOS 原生 `NSFileManager::trashItemAtURL` 将指定文件或 `.app` 应用包安全移入废纸篓（无需 Finder 自动化权限，可从废纸篓找回）。
pub fn move_path_to_trash(path: &std::path::Path) -> Result<(), PlatformError> {
    #[cfg(target_os = "macos")]
    {
        use objc2_foundation::{NSFileManager, NSString, NSURL};

        let path_str = NSString::from_str(&path.to_string_lossy());
        let url = NSURL::fileURLWithPath(&path_str);
        let fm = NSFileManager::defaultManager();
        fm.trashItemAtURL_resultingItemURL_error(&url, None)
            .map_err(|err| {
                PlatformError::new(format!(
                    "将 {} 移入废纸篓失败: {}",
                    path.display(),
                    err.localizedDescription()
                ))
            })
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        Err(PlatformError::new("移入废纸篓接口仅在 macOS 上可用"))
    }
}

/// 从任意线程（菜单栏回调、IPC 线程、信号处理）安全向主事件循环投递事件。
pub(crate) fn post_mac_event(event: MacDesktopEvent) {
    #[cfg(target_os = "macos")]
    mac_loop::dispatch_event_to_main(event);
    #[cfg(not(target_os = "macos"))]
    let _ = event;
}

/// 运行基于 `NSApplication` 的零轮询主事件循环（直到用户退出或收到 `SIGINT`/`SIGTERM`）。
pub fn run_event_loop<F>(handler: F) -> Result<(), PlatformError>
where
    F: FnMut(MacDesktopEvent),
{
    #[cfg(target_os = "macos")]
    {
        mac_loop::run(handler)
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = handler;
        Err(PlatformError::new("macOS 事件循环仅在 macOS 上可用"))
    }
}

#[cfg(target_os = "macos")]
mod mac_loop {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, Ordering};

    use block2::RcBlock;
    use dispatch2::DispatchQueue;
    use dozewall_core::traits::PlatformError;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{
        NSApplication, NSApplicationDidChangeScreenParametersNotification, NSEvent,
        NSEventModifierFlags, NSEventType, NSWorkspace, NSWorkspaceScreensDidSleepNotification,
        NSWorkspaceScreensDidWakeNotification,
    };
    use objc2_foundation::{
        NSDistributedNotificationCenter, NSNotificationCenter, NSPoint, NSString, NSTimer,
    };

    use super::MacDesktopEvent;
    use crate::environment_probe::set_screen_locked_or_asleep;

    type EventHandler = Box<dyn FnMut(MacDesktopEvent)>;

    thread_local! {
        static MAIN_HANDLER: RefCell<Option<EventHandler>> = const { RefCell::new(None) };
    }

    static SIGNAL_QUIT_REQUESTED: AtomicBool = AtomicBool::new(false);

    extern "C" fn handle_termination_signal(_sig: i32) {
        SIGNAL_QUIT_REQUESTED.store(true, Ordering::SeqCst);
    }

    fn invoke_handler_on_main(event: MacDesktopEvent) {
        MAIN_HANDLER.with(|cell| {
            // 取出后回调再放回，避免重入 `RefCell::borrow_mut` panic
            let mut handler_opt = cell.borrow_mut().take();
            if let Some(ref mut f) = handler_opt {
                f(event);
            }
            if cell.borrow().is_none() {
                *cell.borrow_mut() = handler_opt;
            }
        });
    }

    pub(super) fn dispatch_event_to_main(event: MacDesktopEvent) {
        DispatchQueue::main().exec_async(move || {
            invoke_handler_on_main(event);
        });
    }

    pub(super) fn request_app_stop() {
        DispatchQueue::main().exec_async(|| {
            if let Some(mtm) = MainThreadMarker::new() {
                let app = NSApplication::sharedApplication(mtm);
                app.stop(None);
                // 投递一个空的应用自定义事件立即唤醒阻塞中的 `nextEventMatchingMask`，确保零延迟退出
                if let Some(dummy) = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
                    NSEventType::ApplicationDefined,
                    NSPoint::new(0.0, 0.0),
                    NSEventModifierFlags::empty(),
                    0.0,
                    0,
                    None,
                    0,
                    0,
                    0,
                ) {
                    app.postEvent_atStart(&dummy, true);
                }
            }
        });
    }

    pub(super) fn run<F>(handler: F) -> Result<(), PlatformError>
    where
        F: FnMut(MacDesktopEvent),
    {
        let mtm = MainThreadMarker::new()
            .ok_or_else(|| PlatformError::new("run_event_loop 必须在 macOS 主线程调用"))?;

        // 安装 POSIX SIGINT/SIGTERM 处理，确保终端 Ctrl+C 优雅卸载壁纸恢复原桌面
        unsafe extern "C" {
            fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
        }
        const SIGINT: i32 = 2;
        const SIGTERM: i32 = 15;
        SIGNAL_QUIT_REQUESTED.store(false, Ordering::SeqCst);
        unsafe {
            signal(SIGINT, handle_termination_signal);
            signal(SIGTERM, handle_termination_signal);
        }

        // 将闭包安全扩展到本函数生命周期（函数返回前必清空 thread_local）
        let boxed: Box<dyn FnMut(MacDesktopEvent) + '_> = Box::new(handler);
        let static_boxed: EventHandler = unsafe { std::mem::transmute(boxed) };
        MAIN_HANDLER.with(|cell| {
            *cell.borrow_mut() = Some(static_boxed);
        });

        let app = NSApplication::sharedApplication(mtm);

        // 1. 监听显示器热插拔 / 分辨率 / 排列变化
        let default_nc = NSNotificationCenter::defaultCenter();
        let screen_block = RcBlock::new(|_note: std::ptr::NonNull<objc2_foundation::NSNotification>| {
            invoke_handler_on_main(MacDesktopEvent::DisplayLayoutChanged);
        });
        let screen_obs = unsafe {
            default_nc.addObserverForName_object_queue_usingBlock(
                Some(NSApplicationDidChangeScreenParametersNotification),
                None,
                None,
                &screen_block,
            )
        };

        // 2. 监听系统锁屏/解锁与息屏/亮屏通知（零轮询事件驱动）
        let dist_nc = NSDistributedNotificationCenter::defaultCenter();
        let lock_name = NSString::from_str("com.apple.screenIsLocked");
        let unlock_name = NSString::from_str("com.apple.screenIsUnlocked");
        let lock_block = RcBlock::new(|_note: std::ptr::NonNull<objc2_foundation::NSNotification>| {
            set_screen_locked_or_asleep(true);
            invoke_handler_on_main(MacDesktopEvent::EnvironmentCheckTick);
        });
        let unlock_block = RcBlock::new(|_note: std::ptr::NonNull<objc2_foundation::NSNotification>| {
            set_screen_locked_or_asleep(false);
            invoke_handler_on_main(MacDesktopEvent::EnvironmentCheckTick);
        });
        let lock_obs = unsafe {
            dist_nc.addObserverForName_object_queue_usingBlock(
                Some(&lock_name),
                None,
                None,
                &lock_block,
            )
        };
        let unlock_obs = unsafe {
            dist_nc.addObserverForName_object_queue_usingBlock(
                Some(&unlock_name),
                None,
                None,
                &unlock_block,
            )
        };
        let theme_name = NSString::from_str("AppleInterfaceThemeChangedNotification");
        let theme_block = RcBlock::new(|_note: std::ptr::NonNull<objc2_foundation::NSNotification>| {
            invoke_handler_on_main(MacDesktopEvent::SystemThemeChanged);
        });
        let theme_obs = unsafe {
            dist_nc.addObserverForName_object_queue_usingBlock(
                Some(&theme_name),
                None,
                None,
                &theme_block,
            )
        };

        let ws_nc = NSWorkspace::sharedWorkspace().notificationCenter();
        let sleep_block = RcBlock::new(|_note: std::ptr::NonNull<objc2_foundation::NSNotification>| {
            set_screen_locked_or_asleep(true);
            invoke_handler_on_main(MacDesktopEvent::EnvironmentCheckTick);
        });
        let wake_block = RcBlock::new(|_note: std::ptr::NonNull<objc2_foundation::NSNotification>| {
            set_screen_locked_or_asleep(false);
            invoke_handler_on_main(MacDesktopEvent::EnvironmentCheckTick);
        });
        let sleep_obs = unsafe {
            ws_nc.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceScreensDidSleepNotification),
                None,
                None,
                &sleep_block,
            )
        };
        let wake_obs = unsafe {
            ws_nc.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceScreensDidWakeNotification),
                None,
                None,
                &wake_block,
            )
        };

        // 3. 1 秒低频定时器：检测单屏遮挡、全屏游戏、低电量模式、定时轮播以及 POSIX 退出信号
        let tick_block = RcBlock::new(|_timer: std::ptr::NonNull<NSTimer>| {
            if SIGNAL_QUIT_REQUESTED.load(Ordering::SeqCst) {
                request_app_stop();
                return;
            }
            invoke_handler_on_main(MacDesktopEvent::EnvironmentCheckTick);
        });
        let tick_timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_repeats_block(1.0, true, &tick_block)
        };

        // 进入原生 AppKit 主循环
        app.run();

        // 清理热键、定时器、通知观察者与主循环回调，避免悬挂引用
        crate::hotkeys::unregister_all_global_hotkeys();
        tick_timer.invalidate();
        unsafe {
            use objc2::rc::Retained;
            use objc2::runtime::AnyObject;
            default_nc.removeObserver(&*Retained::as_ptr(&screen_obs).cast::<AnyObject>());
            dist_nc.removeObserver(&*Retained::as_ptr(&lock_obs).cast::<AnyObject>());
            dist_nc.removeObserver(&*Retained::as_ptr(&unlock_obs).cast::<AnyObject>());
            dist_nc.removeObserver(&*Retained::as_ptr(&theme_obs).cast::<AnyObject>());
            ws_nc.removeObserver(&*Retained::as_ptr(&sleep_obs).cast::<AnyObject>());
            ws_nc.removeObserver(&*Retained::as_ptr(&wake_obs).cast::<AnyObject>());
        }
        MAIN_HANDLER.with(|cell| {
            *cell.borrow_mut() = None;
        });

        Ok(())
    }
}
