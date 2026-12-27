use dozewall_core::model::{DisplayBounds, DisplayId, DisplayInfo};
use dozewall_core::traits::{DesktopLayerHost, PlatformError};

use crate::surface_registry::{HostMountPlacement, SharedSurfaceRegistry};

#[cfg(target_os = "windows")]
use std::collections::HashMap;
#[cfg(target_os = "windows")]
use std::ffi::c_void;
#[cfg(target_os = "windows")]
use std::sync::Once;

#[cfg(target_os = "windows")]
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{
    COLORREF, ERROR_SUCCESS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreateSolidBrush, DeleteDC, DeleteObject, EndPaint,
    EnumDisplayMonitors, FillRect, GetMonitorInfoW, HDC, HGDIOBJ, HMONITOR, MONITORINFO,
    MONITORINFOEXW, PAINTSTRUCT, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow, SRCCOPY,
    ScreenToClient, SelectObject,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, EnumWindows,
    FindWindowExW, FindWindowW, GWL_EXSTYLE, GWLP_USERDATA, GetClientRect, GetParent,
    GetWindowLongPtrW, GetWindowRect, HWND_TOP, IDC_ARROW, IsWindow, LWA_ALPHA, LoadCursorW,
    MONITORINFOF_PRIMARY, RegisterClassW, SMTO_NORMAL, SPI_SETDESKWALLPAPER, SW_SHOWNA,
    SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_SHOWWINDOW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SendMessageTimeoutW, SetLayeredWindowAttributes, SetWindowPos, ShowWindow,
    SystemParametersInfoW, WM_ERASEBKGND,
    WM_PAINT, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
};
#[cfg(target_os = "windows")]
use windows::core::{BOOL, w};

/// Windows 桌面图层挂载模式（用于在运行时兼容不同版本的 Windows 桌面架构）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WinDesktopInjectionMode {
    /// Windows 10 / Windows 11 23H2 及更早版本：挂载到顶层独立 `WorkerW` 窗口。
    LegacyTopLevelWorkerW,
    /// Windows 11 24H2 及更新版本：作为 `Progman` 的分层子窗口排在 `SHELLDLL_DefView` 正下方。
    Win1124H2ProgmanChild,
}

/// Windows 桌面夹层挂载器。
#[derive(Debug)]
pub struct WinDesktopLayerHost {
    detected_mode: Option<WinDesktopInjectionMode>,
    surfaces: SharedSurfaceRegistry,
}

impl WinDesktopLayerHost {
    pub fn new(surfaces: SharedSurfaceRegistry) -> Self {
        Self {
            detected_mode: None,
            surfaces,
        }
    }

    /// 返回当前已识别的 Windows 桌面挂载模式。
    pub fn detected_mode(&self) -> Option<WinDesktopInjectionMode> {
        self.detected_mode
    }
}

impl DesktopLayerHost for WinDesktopLayerHost {
    fn list_displays(&self) -> Result<Vec<DisplayInfo>, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            enumerate_physical_displays()
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = (
                DisplayId::new(""),
                HostMountPlacement {
                    parent_hwnd_raw: 0,
                    insert_after_hwnd_raw: 0,
                    client_x: 0,
                    client_y: 0,
                    width: 0,
                    height: 0,
                    needs_layered_child: false,
                },
                DisplayBounds {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                },
            );
            Err(PlatformError::new(
                "WinDesktopLayerHost 仅可在 Windows 系统上运行",
            ))
        }
    }

    fn is_host_valid(&self, display_id: &DisplayId) -> bool {
        #[cfg(target_os = "windows")]
        {
            let Some((gdi_raw, active_video_raw)) = self.surfaces.window_handles_raw(display_id)
            else {
                return false;
            };
            if !is_child_and_parent_alive(gdi_raw) {
                return false;
            }
            if let Some(vid_raw) = active_video_raw
                && !is_child_and_parent_alive(vid_raw)
            {
                return false;
            }
            true
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = display_id;
            false
        }
    }

    fn ensure_host_ready(&mut self, display: &DisplayInfo) -> Result<(), PlatformError> {
        #[cfg(target_os = "windows")]
        {
            let target = discover_desktop_container()?;
            self.detected_mode = Some(target.mode);

            let (hwnd, placement) =
                ensure_display_canvas_mounted(&self.surfaces, display, &target)?;
            self.surfaces
                .register_window(display.id.clone(), hwnd.0 as isize, placement);
            Ok(())
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = (&self.surfaces, display);
            Err(PlatformError::new(
                "WinDesktopLayerHost 仅可在 Windows 系统上运行",
            ))
        }
    }

    fn detach_display(&mut self, display_id: &DisplayId) -> Result<(), PlatformError> {
        #[cfg(target_os = "windows")]
        {
            if let Some(raw) = self.surfaces.remove_window(display_id) {
                let hwnd = HWND(raw as *mut c_void);
                unsafe {
                    if IsWindow(Some(hwnd)).as_bool() {
                        let parent = GetParent(hwnd).unwrap_or_default();
                        let mut screen_rect = RECT::default();
                        let got_rect = GetWindowRect(hwnd, &raw mut screen_rect).is_ok();

                        DestroyWindow(hwnd).map_err(|e| {
                            PlatformError::new(format!(
                                "销毁显示器 [{display_id}] 的承载窗口失败: {e}"
                            ))
                        })?;

                        if self.surfaces.is_empty() {
                            let _ = SystemParametersInfoW(
                                SPI_SETDESKWALLPAPER,
                                0,
                                None,
                                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                            );
                        } else if got_rect && !parent.is_invalid() && IsWindow(Some(parent)).as_bool()
                        {
                            let mut tl = POINT {
                                x: screen_rect.left,
                                y: screen_rect.top,
                            };
                            let mut br = POINT {
                                x: screen_rect.right,
                                y: screen_rect.bottom,
                            };
                            let _ = ScreenToClient(parent, &raw mut tl);
                            let _ = ScreenToClient(parent, &raw mut br);
                            let parent_rect = RECT {
                                left: tl.x,
                                top: tl.y,
                                right: br.x,
                                bottom: br.y,
                            };
                            let _ = RedrawWindow(
                                Some(parent),
                                Some(&raw const parent_rect),
                                None,
                                RDW_INVALIDATE | RDW_ERASE | RDW_UPDATENOW,
                            );
                        }
                    }
                }
            }
            Ok(())
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = self.surfaces.remove_window(display_id);
            Ok(())
        }
    }

    fn detach_all(&mut self) -> Result<(), PlatformError> {
        #[cfg(target_os = "windows")]
        {
            let handles = self.surfaces.drain_all_windows();
            unsafe {
                for raw in handles {
                    let hwnd = HWND(raw as *mut c_void);
                    if IsWindow(Some(hwnd)).as_bool() {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                let _ = SystemParametersInfoW(
                    SPI_SETDESKWALLPAPER,
                    0,
                    None,
                    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                );
            }
            self.detected_mode = None;
            Ok(())
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = self.surfaces.drain_all_windows();
            self.detected_mode = None;
            Ok(())
        }
    }
}

#[cfg(target_os = "windows")]
fn is_child_and_parent_alive(hwnd_raw: isize) -> bool {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        let parent = GetParent(hwnd).unwrap_or_default();
        !parent.is_invalid() && IsWindow(Some(parent)).as_bool()
    }
}

#[cfg(target_os = "windows")]
struct DesktopContainerTarget {
    mode: WinDesktopInjectionMode,
    parent_hwnd: HWND,
    insert_after_hwnd: HWND,
    needs_layered_child: bool,
}

#[cfg(target_os = "windows")]
struct RawMonitorRecord {
    gdi_device_name: String,
    bounds: DisplayBounds,
    is_primary: bool,
}

#[cfg(target_os = "windows")]
struct CcdTargetHardwareInfo {
    device_paths: Vec<String>,
    friendly_names: Vec<String>,
}

#[cfg(target_os = "windows")]
fn query_ccd_hardware_map() -> HashMap<String, CcdTargetHardwareInfo> {
    let mut map: HashMap<String, CcdTargetHardwareInfo> = HashMap::new();
    unsafe {
        let mut path_count = 0u32;
        let mut mode_count = 0u32;
        if GetDisplayConfigBufferSizes(
            QDC_ONLY_ACTIVE_PATHS,
            &raw mut path_count,
            &raw mut mode_count,
        ) != ERROR_SUCCESS
            || path_count == 0
        {
            return map;
        }

        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];

        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &raw mut path_count,
            paths.as_mut_ptr(),
            &raw mut mode_count,
            modes.as_mut_ptr(),
            None,
        ) != ERROR_SUCCESS
        {
            return map;
        }
        paths.truncate(path_count as usize);

        for path in &paths {
            let mut src_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&raw mut src_name.header) != ERROR_SUCCESS.0 as i32 {
                continue;
            }
            let gdi_name = wide_nul_slice_to_string(&src_name.viewGdiDeviceName);
            if gdi_name.is_empty() {
                continue;
            }

            let mut target_name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&raw mut target_name.header) != ERROR_SUCCESS.0 as i32 {
                continue;
            }

            let dev_path = wide_nul_slice_to_string(&target_name.monitorDevicePath)
                .trim()
                .to_ascii_lowercase();
            let friendly = wide_nul_slice_to_string(&target_name.monitorFriendlyDeviceName)
                .trim()
                .to_string();

            let entry = map
                .entry(gdi_name.to_ascii_lowercase())
                .or_insert_with(|| CcdTargetHardwareInfo {
                    device_paths: Vec::new(),
                    friendly_names: Vec::new(),
                });
            if !dev_path.is_empty() && !entry.device_paths.contains(&dev_path) {
                entry.device_paths.push(dev_path);
            }
            if !friendly.is_empty() && !entry.friendly_names.contains(&friendly) {
                entry.friendly_names.push(friendly);
            }
        }
    }
    map
}

#[cfg(target_os = "windows")]
fn wide_nul_slice_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

#[cfg(target_os = "windows")]
fn enumerate_physical_displays() -> Result<Vec<DisplayInfo>, PlatformError> {
    let mut records: Vec<RawMonitorRecord> = Vec::new();
    unsafe {
        let ok = EnumDisplayMonitors(
            None,
            None,
            Some(monitor_enum_proc),
            LPARAM((&raw mut records) as isize),
        );
        if !ok.as_bool() {
            return Err(PlatformError::new("枚举 Windows 显示器列表失败"));
        }
    }

    if records.is_empty() {
        return Err(PlatformError::new("未检测到任何活动显示器"));
    }

    records.sort_by(|a, b| {
        b.is_primary
            .cmp(&a.is_primary)
            .then_with(|| a.bounds.x.cmp(&b.bounds.x))
            .then_with(|| a.bounds.y.cmp(&b.bounds.y))
            .then_with(|| a.gdi_device_name.cmp(&b.gdi_device_name))
    });

    let ccd_map = query_ccd_hardware_map();

    let candidate_paths: Vec<Option<String>> = records
        .iter()
        .map(|rec| {
            let key = rec.gdi_device_name.to_ascii_lowercase();
            ccd_map.get(&key).and_then(|hw| {
                if hw.device_paths.len() == 1 {
                    Some(hw.device_paths[0].clone())
                } else if hw.device_paths.len() > 1 {
                    let mut sorted = hw.device_paths.clone();
                    sorted.sort();
                    Some(sorted.join("|"))
                } else {
                    None
                }
            })
        })
        .collect();

    let mut path_counts: HashMap<&str, usize> = HashMap::new();
    for path in candidate_paths.iter().flatten() {
        *path_counts.entry(path.as_str()).or_insert(0) += 1;
    }

    let displays = records
        .into_iter()
        .enumerate()
        .map(|(idx, rec)| {
            let gdi_lower = rec.gdi_device_name.to_ascii_lowercase();
            let friendly_label = ccd_map
                .get(&gdi_lower)
                .filter(|hw| !hw.friendly_names.is_empty())
                .map(|hw| format!("{} ({})", hw.friendly_names.join(" / "), rec.gdi_device_name))
                .unwrap_or_else(|| rec.gdi_device_name.clone());

            let (id, identity_reliable) = match &candidate_paths[idx] {
                Some(hw_path) if path_counts.get(hw_path.as_str()) == Some(&1) => {
                    (DisplayId::new(format!("win-path:{hw_path}")), true)
                }
                _ => (
                    DisplayId::new(format!("win-unidentified:{gdi_lower}")),
                    false,
                ),
            };

            DisplayInfo {
                id,
                display_index: (idx + 1) as u32,
                name: friendly_label,
                bounds: rec.bounds,
                is_primary: rec.is_primary,
                identity_reliable,
            }
        })
        .collect();

    Ok(displays)
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn monitor_enum_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _clip: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let records = unsafe { &mut *(lparam.0 as *mut Vec<RawMonitorRecord>) };
    let mut info_ex = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
            ..Default::default()
        },
        ..Default::default()
    };

    let got_info = unsafe { GetMonitorInfoW(hmonitor, (&raw mut info_ex).cast::<MONITORINFO>()) };
    if got_info.as_bool() {
        let rc = info_ex.monitorInfo.rcMonitor;
        let width = (rc.right - rc.left).max(0) as u32;
        let height = (rc.bottom - rc.top).max(0) as u32;
        if width > 0 && height > 0 {
            let gdi_device_name = wide_nul_slice_to_string(&info_ex.szDevice);
            let is_primary = (info_ex.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;

            records.push(RawMonitorRecord {
                gdi_device_name,
                bounds: DisplayBounds {
                    x: rc.left,
                    y: rc.top,
                    width,
                    height,
                },
                is_primary,
            });
        }
    }

    BOOL(1)
}

#[cfg(target_os = "windows")]
fn discover_desktop_container() -> Result<DesktopContainerTarget, PlatformError> {
    unsafe {
        let progman = FindWindowW(w!("Progman"), None)
            .map_err(|e| PlatformError::new(format!("未找到桌面 Progman 窗口: {e}")))?;
        if progman.is_invalid() {
            return Err(PlatformError::new(
                "Progman 窗口句柄无效，Windows 资源管理器可能尚未就绪",
            ));
        }

        let mut msg_result = 0usize;
        let _ = SendMessageTimeoutW(
            progman,
            0x052C,
            WPARAM(0xD),
            LPARAM(0x1),
            SMTO_NORMAL,
            1000,
            Some(&raw mut msg_result),
        );

        let progman_ex_style = GetWindowLongPtrW(progman, GWL_EXSTYLE) as u32;
        let is_no_redirection = (progman_ex_style & WS_EX_NOREDIRECTIONBITMAP.0) != 0;

        let progman_defview = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None)
            .ok()
            .filter(|h| !h.is_invalid());
        let progman_child_workerw = FindWindowExW(Some(progman), None, w!("WorkerW"), None)
            .ok()
            .filter(|h| !h.is_invalid());

        if let Some(def_view) = progman_defview
            && (is_no_redirection || progman_child_workerw.is_some())
        {
            return Ok(DesktopContainerTarget {
                mode: WinDesktopInjectionMode::Win1124H2ProgmanChild,
                parent_hwnd: progman,
                insert_after_hwnd: def_view,
                needs_layered_child: true,
            });
        }

        if let Some(legacy_workerw) = find_legacy_top_level_workerw() {
            let _ = ShowWindow(legacy_workerw, SW_SHOWNA);
            return Ok(DesktopContainerTarget {
                mode: WinDesktopInjectionMode::LegacyTopLevelWorkerW,
                parent_hwnd: legacy_workerw,
                insert_after_hwnd: HWND_TOP,
                needs_layered_child: false,
            });
        }

        let _ = SendMessageTimeoutW(
            progman,
            0x052C,
            WPARAM(0),
            LPARAM(0),
            SMTO_NORMAL,
            1000,
            Some(&raw mut msg_result),
        );

        if let Some(legacy_workerw) = find_legacy_top_level_workerw() {
            let _ = ShowWindow(legacy_workerw, SW_SHOWNA);
            return Ok(DesktopContainerTarget {
                mode: WinDesktopInjectionMode::LegacyTopLevelWorkerW,
                parent_hwnd: legacy_workerw,
                insert_after_hwnd: HWND_TOP,
                needs_layered_child: false,
            });
        }

        if let Ok(def_view) = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None)
            && !def_view.is_invalid()
        {
            return Ok(DesktopContainerTarget {
                mode: WinDesktopInjectionMode::Win1124H2ProgmanChild,
                parent_hwnd: progman,
                insert_after_hwnd: def_view,
                needs_layered_child: true,
            });
        }

        Err(PlatformError::new(
            "未能定位到可用的桌面图标后方夹层（SHELLDLL_DefView / WorkerW）",
        ))
    }
}

#[cfg(target_os = "windows")]
fn find_legacy_top_level_workerw() -> Option<HWND> {
    let mut found_workerw = HWND::default();
    unsafe {
        let _ = EnumWindows(
            Some(enum_legacy_workerw_proc),
            LPARAM((&raw mut found_workerw) as isize),
        );
    }
    if found_workerw.is_invalid() {
        None
    } else {
        Some(found_workerw)
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn enum_legacy_workerw_proc(top_hwnd: HWND, lparam: LPARAM) -> BOOL {
    let def_view = unsafe { FindWindowExW(Some(top_hwnd), None, w!("SHELLDLL_DefView"), None) };
    if let Ok(dv) = def_view
        && !dv.is_invalid()
        && let Ok(workerw) = unsafe { FindWindowExW(None, Some(top_hwnd), w!("WorkerW"), None) }
        && !workerw.is_invalid()
    {
        let out_ptr = lparam.0 as *mut HWND;
        unsafe {
            *out_ptr = workerw;
        }
        return BOOL(0);
    }
    BOOL(1)
}

#[cfg(target_os = "windows")]
fn ensure_canvas_class_registered() -> Result<(), PlatformError> {
    static REGISTER_ONCE: Once = Once::new();
    let mut reg_err: Option<String> = None;

    REGISTER_ONCE.call_once(|| unsafe {
        let hinstance = match GetModuleHandleW(None) {
            Ok(h) => h,
            Err(e) => {
                reg_err = Some(format!("获取模块实例句柄失败: {e}"));
                return;
            }
        };

        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(canvas_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("DozeWallHostCanvas"),
            ..Default::default()
        };

        if RegisterClassW(&wc) == 0 {
            reg_err = Some("注册桌面承载窗口类 DozeWallHostCanvas 失败".to_string());
        }
    });

    if let Some(msg) = reg_err {
        return Err(PlatformError::new(msg));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn ensure_display_canvas_mounted(
    surfaces: &SharedSurfaceRegistry,
    display: &DisplayInfo,
    target: &DesktopContainerTarget,
) -> Result<(HWND, HostMountPlacement), PlatformError> {
    ensure_canvas_class_registered()?;

    unsafe {
        let mut top_left = POINT {
            x: display.bounds.x,
            y: display.bounds.y,
        };
        let _ = ScreenToClient(target.parent_hwnd, &raw mut top_left);

        let placement = HostMountPlacement {
            parent_hwnd_raw: target.parent_hwnd.0 as isize,
            insert_after_hwnd_raw: target.insert_after_hwnd.0 as isize,
            client_x: top_left.x,
            client_y: top_left.y,
            width: display.bounds.width,
            height: display.bounds.height,
            needs_layered_child: target.needs_layered_child,
        };

        let existing = surfaces.window_handles_raw(&display.id);
        let active_video_raw = existing.and_then(|(_, v)| v);

        let existing_valid = existing.and_then(|(raw, _)| {
            let hwnd = HWND(raw as *mut c_void);
            if IsWindow(Some(hwnd)).as_bool() {
                let current_parent = GetParent(hwnd).unwrap_or_default();
                if current_parent == target.parent_hwnd {
                    return Some(hwnd);
                }
                let _ = DestroyWindow(hwnd);
            }
            None
        });

        let hwnd = if let Some(valid_hwnd) = existing_valid {
            valid_hwnd
        } else {
            let hinstance = GetModuleHandleW(None)
                .map_err(|e| PlatformError::new(format!("获取模块句柄失败: {e}")))?;

            let mut ex_style = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            if target.needs_layered_child {
                ex_style |= WS_EX_LAYERED;
            }

            // 注意：初始不带 WS_VISIBLE，只有绑定了静态位图时才由 set_bitmap 显示，避免空窗口黑框闪现
            let created = CreateWindowExW(
                ex_style,
                w!("DozeWallHostCanvas"),
                w!("DozeWallCanvas"),
                WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
                top_left.x,
                top_left.y,
                display.bounds.width as i32,
                display.bounds.height as i32,
                Some(target.parent_hwnd),
                None,
                Some(hinstance.into()),
                None,
            )
            .map_err(|e| PlatformError::new(format!("创建壁纸承载子窗口失败: {e}")))?;

            if target.needs_layered_child {
                SetLayeredWindowAttributes(created, COLORREF(0), 255, LWA_ALPHA).map_err(|e| {
                    let _ = DestroyWindow(created);
                    PlatformError::new(format!("配置 24H2 分层子窗口不透明度失败: {e}"))
                })?;
            }

            created
        };

        // 定位 GDI 承载窗口（若当前正在放视频，不强制把已隐藏的 GDI 窗口重新 SWP_SHOWWINDOW）
        let gdi_flags = if active_video_raw.is_some()
            || GetWindowLongPtrW(hwnd, GWLP_USERDATA) == 0
        {
            SWP_NOACTIVATE
        } else {
            SWP_NOACTIVATE | SWP_SHOWWINDOW
        };

        SetWindowPos(
            hwnd,
            Some(target.insert_after_hwnd),
            top_left.x,
            top_left.y,
            display.bounds.width as i32,
            display.bounds.height as i32,
            gdi_flags,
        )
        .map_err(|e| PlatformError::new(format!("调整壁纸窗口图层顺序与尺寸失败: {e}")))?;

        // 若该屏幕当前有正在显示的独立视频子窗口，异步同步校准其坐标（跨进程绝不阻塞主循环）
        if let Some(vid_raw) = active_video_raw {
            let vid_hwnd = HWND(vid_raw as *mut c_void);
            if IsWindow(Some(vid_hwnd)).as_bool() {
                let _ = SetWindowPos(
                    vid_hwnd,
                    Some(target.insert_after_hwnd),
                    top_left.x,
                    top_left.y,
                    display.bounds.width as i32,
                    display.bounds.height as i32,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS,
                );
            }
        }

        Ok((hwnd, placement))
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn canvas_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &raw mut ps) };
            if !hdc.is_invalid() {
                let mut client_rect = RECT::default();
                let _ = unsafe { GetClientRect(hwnd, &raw mut client_rect) };
                let width = client_rect.right - client_rect.left;
                let height = client_rect.bottom - client_rect.top;

                let raw_bitmap = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
                if raw_bitmap != 0 && width > 0 && height > 0 {
                    unsafe {
                        let mem_dc = CreateCompatibleDC(Some(hdc));
                        if !mem_dc.is_invalid() {
                            let old_obj = SelectObject(mem_dc, HGDIOBJ(raw_bitmap as *mut c_void));
                            let _ = BitBlt(hdc, 0, 0, width, height, Some(mem_dc), 0, 0, SRCCOPY);
                            let _ = SelectObject(mem_dc, old_obj);
                            let _ = DeleteDC(mem_dc);
                        }
                    }
                } else {
                    unsafe {
                        let brush = CreateSolidBrush(COLORREF(0x0000_0000));
                        let _ = FillRect(hdc, &raw const client_rect, brush);
                        let _ = DeleteObject(HGDIOBJ(brush.0));
                    }
                }
                let _ = unsafe { EndPaint(hwnd, &raw const ps) };
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
