//! Windows 系统托盘图标、原生右键菜单与诊断弹窗（零外部图标文件、零 UI 框架常驻）。
//!
//! - 在内存中绘制一枚 32×32 ARGB 极简圆角屏幕播放图标，无需携带外部 `.ico` 资源文件；
//! - 支持 `explorer.exe` 重启收到 `TaskbarCreated` 后自动重新挂载托盘图标；
//! - 提供原生 Win32 右键菜单（状态预览、暂停/恢复、查看实时内存与休眠日志、遮挡与游戏休眠开关、重新校准、安全退出）。

use dozewall_core::traits::PlatformError;

#[cfg(target_os = "windows")]
use std::ffi::c_void;

#[cfg(target_os = "windows")]
use crate::runtime::{WM_DOZEWALL_TRAY_CALLBACK, watcher_hwnd_raw};

#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{GetLastError, HWND, LPARAM, POINT, WPARAM};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, HGDIOBJ,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
#[cfg(target_os = "windows")]
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    HICON, ICONINFO, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW, MB_ICONINFORMATION, MB_ICONWARNING,
    MB_OK, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MessageBoxW, PostMessageW,
    SetForegroundWindow, SetMenuDefaultItem, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, WM_NULL,
};
#[cfg(target_os = "windows")]
use windows::core::{BOOL, HSTRING, PCWSTR};

/// 托盘右键菜单触发的用户动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMenuAction {
    OpenManager,
    TogglePause,
    ShowDiagnostics,
    ToggleOcclusionPause,
    ToggleGameSuspend,
    ReattachDesktop,
    Quit,
}

#[cfg(target_os = "windows")]
const TRAY_ICON_UID: u32 = 0xD02E;

#[cfg(target_os = "windows")]
const CMD_STATUS_HEADER: usize = 1000;
#[cfg(target_os = "windows")]
const CMD_OPEN_MANAGER: usize = 1006;
#[cfg(target_os = "windows")]
const CMD_TOGGLE_PAUSE: usize = 1001;
#[cfg(target_os = "windows")]
const CMD_SHOW_DIAGNOSTICS: usize = 1002;
#[cfg(target_os = "windows")]
const CMD_TOGGLE_OCCLUSION: usize = 1003;
#[cfg(target_os = "windows")]
const CMD_TOGGLE_GAME_SUSPEND: usize = 1004;
#[cfg(target_os = "windows")]
const CMD_REATTACH_DESKTOP: usize = 1005;
#[cfg(target_os = "windows")]
const CMD_QUIT: usize = 1099;

/// Windows 右下角系统托盘控制器（RAII 管理图标句柄与托盘注销）。
pub struct WinSystemTray {
    #[cfg(target_os = "windows")]
    hwnd: HWND,
    #[cfg(target_os = "windows")]
    hicon: HICON,
    #[cfg(target_os = "windows")]
    installed: bool,
}

impl WinSystemTray {
    /// 在当前进程的主监听窗口上创建并注册 DozeWall 托盘图标。
    pub fn new(initial_tip: &str) -> Result<Self, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            let raw = watcher_hwnd_raw();
            if raw == 0 {
                return Err(PlatformError::new("主消息监听窗口未初始化，无法注册系统托盘"));
            }
            let hwnd = HWND(raw as *mut c_void);
            let hicon = load_embedded_tray_icon().or_else(|_| create_dozewall_tray_icon())?;
            let mut tray = Self {
                hwnd,
                hicon,
                installed: false,
            };
            tray.install_with_tip(initial_tip)?;
            Ok(tray)
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = initial_tip;
            Ok(Self {})
        }
    }

    /// 在 Windows 资源管理器重启（收到 `TaskbarCreated`）后重新挂载托盘图标，防止托盘消失。
    pub fn reinstall(&mut self, current_tip: &str) -> Result<(), PlatformError> {
        #[cfg(target_os = "windows")]
        {
            self.installed = false;
            self.install_with_tip(current_tip)
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = current_tip;
            Ok(())
        }
    }

    /// 更新鼠标悬停在托盘图标上时显示的提示文字。
    pub fn update_tooltip(&self, tip: &str) {
        #[cfg(target_os = "windows")]
        {
            if !self.installed {
                return;
            }
            let mut nid = build_notify_data(self.hwnd, self.hicon, tip);
            nid.uFlags = NIF_TIP;
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &raw const nid);
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = tip;
        }
    }

    /// 在鼠标当前位置弹出原生右键菜单并返回用户选中的操作。
    pub fn show_context_menu(
        &self,
        status_line: &str,
        is_manual_paused: bool,
        pause_on_occluded: bool,
        release_on_game: bool,
    ) -> Option<TrayMenuAction> {
        #[cfg(target_os = "windows")]
        unsafe {
            let Ok(hmenu) = CreatePopupMenu() else {
                return None;
            };

            let status_h = HSTRING::from(status_line);
            let open_ui_h = HSTRING::from("打开管理中心...");
            let pause_h = HSTRING::from(if is_manual_paused {
                "恢复壁纸播放"
            } else {
                "暂停壁纸播放"
            });
            let diag_h = HSTRING::from("查看运行状态与内存体检...");
            let occ_h = HSTRING::from("窗口遮挡时自动暂停");
            let game_h = HSTRING::from("全屏游戏时释放显存");
            let reattach_h = HSTRING::from("重新校准桌面壁纸层");
            let quit_h = HSTRING::from("退出并恢复原桌面");

            let _ = AppendMenuW(
                hmenu,
                MF_STRING | MF_GRAYED,
                CMD_STATUS_HEADER,
                PCWSTR(status_h.as_ptr()),
            );
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(hmenu, MF_STRING, CMD_OPEN_MANAGER, PCWSTR(open_ui_h.as_ptr()));
            let _ = SetMenuDefaultItem(hmenu, CMD_OPEN_MANAGER as u32, 0);
            let _ = AppendMenuW(hmenu, MF_STRING, CMD_TOGGLE_PAUSE, PCWSTR(pause_h.as_ptr()));
            let _ = AppendMenuW(
                hmenu,
                MF_STRING,
                CMD_SHOW_DIAGNOSTICS,
                PCWSTR(diag_h.as_ptr()),
            );
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

            let occ_flags = if pause_on_occluded {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(hmenu, occ_flags, CMD_TOGGLE_OCCLUSION, PCWSTR(occ_h.as_ptr()));

            let game_flags = if release_on_game {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(
                hmenu,
                game_flags,
                CMD_TOGGLE_GAME_SUSPEND,
                PCWSTR(game_h.as_ptr()),
            );
            let _ = AppendMenuW(
                hmenu,
                MF_STRING,
                CMD_REATTACH_DESKTOP,
                PCWSTR(reattach_h.as_ptr()),
            );
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(hmenu, MF_STRING, CMD_QUIT, PCWSTR(quit_h.as_ptr()));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&raw mut pt);
            // 微软官方文档要求：托盘弹窗前必须先 SetForegroundWindow，结束后 PostMessage(WM_NULL)，
            // 否则点击菜单外部时菜单无法正常自动收起。
            let _ = SetForegroundWindow(self.hwnd);
            let cmd = TrackPopupMenu(
                hmenu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                None,
                self.hwnd,
                None,
            );
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(hmenu);

            match cmd.0 as usize {
                CMD_OPEN_MANAGER => Some(TrayMenuAction::OpenManager),
                CMD_TOGGLE_PAUSE => Some(TrayMenuAction::TogglePause),
                CMD_SHOW_DIAGNOSTICS => Some(TrayMenuAction::ShowDiagnostics),
                CMD_TOGGLE_OCCLUSION => Some(TrayMenuAction::ToggleOcclusionPause),
                CMD_TOGGLE_GAME_SUSPEND => Some(TrayMenuAction::ToggleGameSuspend),
                CMD_REATTACH_DESKTOP => Some(TrayMenuAction::ReattachDesktop),
                CMD_QUIT => Some(TrayMenuAction::Quit),
                _ => None,
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = (
                status_line,
                is_manual_paused,
                pause_on_occluded,
                release_on_game,
                TrayMenuAction::Quit,
            );
            None
        }
    }

    #[cfg(target_os = "windows")]
    fn install_with_tip(&mut self, tip: &str) -> Result<(), PlatformError> {
        let nid = build_notify_data(self.hwnd, self.hicon, tip);
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &raw const nid) };
        if !ok.as_bool() {
            let err_code = unsafe { GetLastError().0 };
            return Err(PlatformError::new(format!(
                "注册 Windows 系统托盘图标失败 (Win32 error={err_code})"
            )));
        }
        self.installed = true;
        Ok(())
    }
}

impl Drop for WinSystemTray {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        unsafe {
            if self.installed {
                let nid = NOTIFYICONDATAW {
                    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: self.hwnd,
                    uID: TRAY_ICON_UID,
                    ..Default::default()
                };
                let _ = Shell_NotifyIconW(NIM_DELETE, &raw const nid);
                self.installed = false;
            }
            if !self.hicon.is_invalid() {
                let _ = DestroyIcon(self.hicon);
            }
        }
    }
}

/// 弹出原生 Windows 信息提示框（用户可直接按 `Ctrl + C` 复制弹窗内全部文字）。
pub fn show_info_dialog(title: &str, body: &str) {
    #[cfg(target_os = "windows")]
    unsafe {
        let title_h = HSTRING::from(title);
        let body_h = HSTRING::from(body);
        let _ = MessageBoxW(
            None,
            PCWSTR(body_h.as_ptr()),
            PCWSTR(title_h.as_ptr()),
            MB_OK | MB_ICONINFORMATION,
        );
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (title, body);
    }
}

/// 弹出原生 Windows 警告/错误提示框。
pub fn show_error_dialog(title: &str, body: &str) {
    #[cfg(target_os = "windows")]
    unsafe {
        let title_h = HSTRING::from(title);
        let body_h = HSTRING::from(body);
        let _ = MessageBoxW(
            None,
            PCWSTR(body_h.as_ptr()),
            PCWSTR(title_h.as_ptr()),
            MB_OK | MB_ICONWARNING,
        );
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (title, body);
    }
}

#[cfg(target_os = "windows")]
fn build_notify_data(hwnd: HWND, hicon: HICON, tip: &str) -> NOTIFYICONDATAW {
    let mut tip_buf = [0u16; 128];
    for (idx, code) in tip.encode_utf16().take(127).enumerate() {
        tip_buf[idx] = code;
    }

    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_UID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_DOZEWALL_TRAY_CALLBACK,
        hIcon: hicon,
        szTip: tip_buf,
        ..Default::default()
    }
}

/// 优先从当前可执行文件内嵌资源（ID = 1，`dozewall.ico`）加载 1A 液态玻璃原生高清托盘图标；
/// 若未内嵌资源（例如裸跑调试构建）则回退到内存绘制的 32×32 ARGB 图标。
#[cfg(target_os = "windows")]
fn load_embedded_tray_icon() -> Result<HICON, PlatformError> {
    unsafe {
        let hinstance = GetModuleHandleW(None)
            .map_err(|e| PlatformError::new(format!("获取模块句柄失败: {e}")))?;
        let handle = LoadImageW(
            Some(hinstance.into()),
            PCWSTR(std::ptr::without_provenance::<u16>(1)),
            IMAGE_ICON,
            32,
            32,
            LR_DEFAULTCOLOR,
        )
        .map_err(|e| PlatformError::new(format!("加载内嵌托盘图标资源失败: {e}")))?;
        if handle.is_invalid() {
            return Err(PlatformError::new("内嵌托盘图标句柄无效"));
        }
        Ok(HICON(handle.0))
    }
}

/// 在内存中绘制一枚 32×32 ARGB 托盘图标（与 1A「晴空极光液态玻璃折页」主视觉同源），在深浅色任务栏上均通透锐利。
#[cfg(target_os = "windows")]
fn create_dozewall_tray_icon() -> Result<HICON, PlatformError> {
    const SIZE: i32 = 32;
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIZE,
            biHeight: -SIZE,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    unsafe {
        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let color_bmp = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
            .map_err(|e| PlatformError::new(format!("创建托盘图标位图失败: {e}")))?;
        if color_bmp.is_invalid() || bits_ptr.is_null() {
            return Err(PlatformError::new("托盘图标位图指针为空"));
        }

        let pixels =
            std::slice::from_raw_parts_mut(bits_ptr.cast::<u8>(), (SIZE * SIZE * 4) as usize);
        for y in 0..SIZE {
            for x in 0..SIZE {
                let idx = ((y * SIZE + x) * 4) as usize;
                let nx = (x as f32 + 0.5) / SIZE as f32;
                let ny = (y as f32 + 0.5) / SIZE as f32;

                let in_tile = is_inside_rounded_rect(x, y, 2, 2, 29, 29, 7);
                if !in_tile {
                    pixels[idx] = 0;
                    pixels[idx + 1] = 0;
                    pixels[idx + 2] = 0;
                    pixels[idx + 3] = 0;
                    continue;
                }

                // 晴空天蓝到冰川青的柔和极光渐变底面
                let diag = (nx * 0.65 + ny * 0.55).clamp(0.0, 1.0);
                let mut r = 24.0 + diag * 32.0;
                let mut g = 94.0 + diag * 124.0;
                let mut b = 224.0 + diag * 31.0;

                // 内层乳白半透液态玻璃画布（右下角斜线掀起露出青蓝极光）
                let in_sheet = is_inside_rounded_rect(x, y, 7, 7, 24, 24, 4);
                let peel_dist = (x as f32 - 18.0) * 0.75 + (y as f32 - 18.0) * 0.66;
                if in_sheet {
                    if peel_dist < 1.2 {
                        // 乳白半透磨砂玻璃面
                        let fold_hi = (1.0 - (peel_dist.abs() / 3.2).min(1.0)) * 0.35;
                        r = r * 0.25 + 240.0 * 0.75 + fold_hi * 15.0;
                        g = g * 0.25 + 247.0 * 0.75 + fold_hi * 8.0;
                        b = b * 0.25 + 255.0 * 0.75;
                    } else if peel_dist < 3.6 {
                        // 卷角贴合接触阴影
                        r *= 0.62;
                        g *= 0.70;
                        b *= 0.85;
                    } else {
                        // 右下角掀开后透出的高亮冰川青极光
                        r = 86.0;
                        g = 232.0;
                        b = 255.0;
                    }
                }

                // 顶部 1px 苹果式高光微边
                if y <= 3 && is_inside_rounded_rect(x, y, 3, 2, 28, 4, 4) {
                    r = (r + 48.0).min(255.0);
                    g = (g + 48.0).min(255.0);
                    b = (b + 48.0).min(255.0);
                }

                pixels[idx] = b.clamp(0.0, 255.0) as u8;
                pixels[idx + 1] = g.clamp(0.0, 255.0) as u8;
                pixels[idx + 2] = r.clamp(0.0, 255.0) as u8;
                pixels[idx + 3] = 255;
            }
        }

        let mask_bytes = [0u8; (SIZE * SIZE / 8) as usize];
        let mask_bmp = CreateBitmap(
            SIZE,
            SIZE,
            1,
            1,
            Some(mask_bytes.as_ptr().cast::<c_void>()),
        );
        if mask_bmp.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(color_bmp.0));
            return Err(PlatformError::new("创建托盘图标掩码位图失败"));
        }

        let icon_info = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon_res = CreateIconIndirect(&raw const icon_info);
        let _ = DeleteObject(HGDIOBJ(mask_bmp.0));
        let _ = DeleteObject(HGDIOBJ(color_bmp.0));

        icon_res.map_err(|e| PlatformError::new(format!("合成系统托盘图标句柄失败: {e}")))
    }
}

#[cfg(target_os = "windows")]
fn is_inside_rounded_rect(
    x: i32,
    y: i32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: i32,
) -> bool {
    if x < left || x > right || y < top || y > bottom {
        return false;
    }
    let dx = if x < left + radius {
        left + radius - x
    } else if x > right - radius {
        x - (right - radius)
    } else {
        0
    };
    let dy = if y < top + radius {
        top + radius - y
    } else if y > bottom - radius {
        y - (bottom - radius)
    } else {
        0
    };
    dx * dx + dy * dy <= radius * radius
}
