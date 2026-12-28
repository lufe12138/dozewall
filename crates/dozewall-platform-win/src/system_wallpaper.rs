//! Windows 原生桌面壁纸同步器（基于 `IDesktopWallpaper` COM 接口）。
//!
//! 用途（默认关闭，按需开启）：
//! - 当用户开启「静态壁纸同步写入系统桌面」后，DozeWall 在展示静态图片壁纸的同时，
//!   按物理显示器硬件路径把同一张图片写入 Windows 原生桌面，避免传统 GDI 截屏软件（不带 `CAPTUREBLT`）
//!   穿透桌面夹层拍到旧壁纸；
//! - 首次写入前会完整快照每块屏幕原本的系统壁纸路径、填充模式与纯色底色，
//!   在切换为动态视频、清除壁纸、关闭开关或优雅退出 `dozewalld` 时自动无损还原。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use dozewall_core::model::{DisplayId, DisplayInfo, ScaleMode};
use dozewall_core::traits::PlatformError;

#[cfg(any(target_os = "windows", test))]
use dozewall_core::model::DisplayBounds;

#[cfg(target_os = "windows")]
use std::os::windows::ffi::OsStrExt;

#[cfg(target_os = "windows")]
use windows::Win32::Foundation::COLORREF;
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
#[cfg(target_os = "windows")]
use windows::Win32::UI::Shell::{
    DESKTOP_WALLPAPER_POSITION, DWPOS_FILL, DWPOS_FIT, DWPOS_STRETCH, DesktopWallpaper,
    IDesktopWallpaper,
};
#[cfg(target_os = "windows")]
use windows::core::{PCWSTR, PWSTR};

/// 归一化待传给 `IDesktopWallpaper::SetWallpaper` 的 Windows 绝对路径（去掉 `\\?\` 扩展前缀，避免 COM 接口拒绝）。
#[cfg(any(target_os = "windows", test))]
pub(crate) fn normalize_windows_wallpaper_path(path: &Path) -> String {
    let raw_input = path.to_string_lossy();
    if let Some(unc) = raw_input.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{unc}");
    }
    if let Some(stripped) = raw_input.strip_prefix(r"\\?\") {
        return stripped.to_string();
    }

    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    abs.to_string_lossy().into_owned()
}

/// 在 `IDesktopWallpaper` 枚举出的物理显示器列表中，按硬件路径优先、屏幕边界矩形兜底匹配目标显示器。
#[cfg(any(target_os = "windows", test))]
pub(crate) fn match_monitor_device_path<'a>(
    display_id: &DisplayId,
    bounds: DisplayBounds,
    candidates: &'a [(String, Option<DisplayBounds>)],
) -> Option<&'a str> {
    if let Some(hw_path) = display_id.as_str().strip_prefix("win-path:") {
        let wanted = hw_path.to_ascii_lowercase();
        if let Some((mon_id, _)) = candidates
            .iter()
            .find(|(m, _)| m.to_ascii_lowercase() == wanted)
        {
            return Some(mon_id.as_str());
        }
    }

    if let Some((mon_id, _)) = candidates
        .iter()
        .find(|(_, rect)| rect.is_some_and(|r| r == bounds))
    {
        return Some(mon_id.as_str());
    }

    if candidates.len() == 1 {
        return Some(candidates[0].0.as_str());
    }

    None
}

/// Windows 静态壁纸同步与退出自动还原管理器（幂等、按显示器独立追踪、零后台轮询）。
#[derive(Debug, Default)]
pub struct WinSystemWallpaperSync {
    #[cfg(target_os = "windows")]
    original_position: Option<DESKTOP_WALLPAPER_POSITION>,
    #[cfg(target_os = "windows")]
    original_bg_color: Option<COLORREF>,
    /// key 为小写化的 Windows monitorDevicePath，value 为 `(原始大小写 monitor_id, 原壁纸路径，空串代表纯色背景)`。
    original_monitors: HashMap<String, (String, String)>,
    /// 记录当前由 DozeWall 同步过系统壁纸的屏幕，避免重复写入引起桌面闪烁。
    synced_displays: HashMap<DisplayId, (String, PathBuf, ScaleMode)>,
}

impl WinSystemWallpaperSync {
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前是否持有任何已同步屏幕或待还原快照。
    pub fn has_backup(&self) -> bool {
        !self.original_monitors.is_empty() || !self.synced_displays.is_empty()
    }

    /// 查询某块屏幕当前是否已由 DozeWall 同步写入了系统原生壁纸。
    pub fn is_display_synced(&self, display_id: &DisplayId) -> bool {
        self.synced_displays.contains_key(display_id)
    }

    /// 将指定屏幕的静态图片同步写入 Windows 原生桌面壁纸。
    ///
    /// 返回 `Ok(true)` 表示执行了实际写入；`Ok(false)` 表示该屏已是同一路径与填充模式（幂等跳过）。
    pub fn sync_static_wallpaper(
        &mut self,
        display: &DisplayInfo,
        path: &Path,
        scale_mode: ScaleMode,
    ) -> Result<bool, PlatformError> {
        if let Some((_, synced_path, synced_mode)) = self.synced_displays.get(&display.id)
            && synced_path == path
            && *synced_mode == scale_mode
        {
            return Ok(false);
        }

        #[cfg(target_os = "windows")]
        {
            if !path.exists() {
                return Err(PlatformError::new(format!(
                    "待同步的静态壁纸文件不存在: {}",
                    path.display()
                )));
            }

            let wp = create_desktop_wallpaper()?;
            let candidates = enumerate_wallpaper_monitors(&wp)?;
            let monitor_id = match_monitor_device_path(&display.id, display.bounds, &candidates)
                .ok_or_else(|| {
                    PlatformError::new(format!(
                        "未在 Windows 系统壁纸服务中匹配到显示器 {}",
                        display.name
                    ))
                })?
                .to_string();
            let mon_key = monitor_id.to_ascii_lowercase();

            // 首次修改前快照全局填充模式、背景纯色与该屏原壁纸路径（绝不覆写已保存的初始快照）
            if self.original_position.is_none()
                && let Ok(pos) = unsafe { wp.GetPosition() }
            {
                self.original_position = Some(pos);
            }
            if self.original_bg_color.is_none()
                && let Ok(bg) = unsafe { wp.GetBackgroundColor() }
            {
                self.original_bg_color = Some(bg);
            }
            if !self.original_monitors.contains_key(&mon_key) {
                let original_path = get_monitor_wallpaper(&wp, &monitor_id).unwrap_or_default();
                self.original_monitors
                    .insert(mon_key.clone(), (monitor_id.clone(), original_path));
            }

            let target_pos = map_scale_mode(scale_mode);
            let _ = unsafe { wp.SetPosition(target_pos) };

            let normalized = normalize_windows_wallpaper_path(path);
            set_monitor_wallpaper(&wp, &monitor_id, &normalized)?;

            self.synced_displays
                .insert(display.id.clone(), (mon_key, path.to_path_buf(), scale_mode));
            Ok(true)
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = (display, path, scale_mode);
            Ok(false)
        }
    }

    /// 还原单块屏幕在同步前原本的 Windows 原生壁纸（切换为动态视频或清除壁纸时调用）。
    pub fn restore_display(&mut self, display_id: &DisplayId) -> Result<bool, PlatformError> {
        let Some((mon_key, _, _)) = self.synced_displays.remove(display_id) else {
            return Ok(false);
        };

        #[cfg(target_os = "windows")]
        {
            let still_shared = self
                .synced_displays
                .values()
                .any(|(other_key, _, _)| other_key == &mon_key);
            if !still_shared
                && let Some((raw_monitor_id, orig_path)) = self.original_monitors.remove(&mon_key)
                && let Ok(wp) = create_desktop_wallpaper()
            {
                let _ = set_monitor_wallpaper(&wp, &raw_monitor_id, &orig_path);
                if orig_path.is_empty()
                    && let Some(bg) = self.original_bg_color
                {
                    let _ = unsafe { wp.SetBackgroundColor(bg) };
                }
                if self.original_monitors.is_empty() {
                    if let Some(pos) = self.original_position.take() {
                        let _ = unsafe { wp.SetPosition(pos) };
                    }
                    self.original_bg_color = None;
                }
            }
            Ok(true)
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = mon_key;
            Ok(false)
        }
    }

    /// 还原所有曾被同步修改过的显示器原生壁纸、填充模式与背景底色（关闭开关或退出后台守护时调用）。
    pub fn restore_all(&mut self) -> Result<bool, PlatformError> {
        if !self.has_backup() {
            return Ok(false);
        }

        self.synced_displays.clear();
        let backups: Vec<(String, String)> = self
            .original_monitors
            .drain()
            .map(|(_, entry)| entry)
            .collect();

        #[cfg(target_os = "windows")]
        {
            let orig_pos = self.original_position.take();
            let orig_bg = self.original_bg_color.take();

            let wp = create_desktop_wallpaper()?;
            let mut restored_solid = false;
            let mut first_err: Option<PlatformError> = None;

            for (monitor_id, orig_path) in backups {
                if orig_path.is_empty() {
                    restored_solid = true;
                }
                if let Err(err) = set_monitor_wallpaper(&wp, &monitor_id, &orig_path)
                    && first_err.is_none()
                {
                    first_err = Some(err);
                }
            }
            if let Some(pos) = orig_pos {
                let _ = unsafe { wp.SetPosition(pos) };
            }
            if restored_solid && let Some(bg) = orig_bg {
                let _ = unsafe { wp.SetBackgroundColor(bg) };
            }
            if let Some(err) = first_err {
                return Err(err);
            }
            Ok(true)
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = backups;
            Ok(false)
        }
    }
}

impl Drop for WinSystemWallpaperSync {
    fn drop(&mut self) {
        let _ = self.restore_all();
    }
}

#[cfg(target_os = "windows")]
fn map_scale_mode(mode: ScaleMode) -> DESKTOP_WALLPAPER_POSITION {
    match mode {
        ScaleMode::Fill => DWPOS_FILL,
        ScaleMode::Fit => DWPOS_FIT,
        ScaleMode::Stretch => DWPOS_STRETCH,
    }
}

#[cfg(target_os = "windows")]
fn to_wide_nul(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(target_os = "windows")]
unsafe fn take_co_task_pwstr(pwstr: PWSTR) -> String {
    if pwstr.is_null() {
        return String::new();
    }
    let text = unsafe { pwstr.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(pwstr.0.cast())) };
    text
}

#[cfg(target_os = "windows")]
fn create_desktop_wallpaper() -> Result<IDesktopWallpaper, PlatformError> {
    unsafe {
        CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL)
            .map_err(|e| PlatformError::new(format!("初始化 Windows IDesktopWallpaper 接口失败: {e}")))
    }
}

#[cfg(target_os = "windows")]
fn enumerate_wallpaper_monitors(
    wp: &IDesktopWallpaper,
) -> Result<Vec<(String, Option<DisplayBounds>)>, PlatformError> {
    unsafe {
        let count = wp
            .GetMonitorDevicePathCount()
            .map_err(|e| PlatformError::new(format!("枚举系统壁纸显示器数量失败: {e}")))?;
        let mut out = Vec::with_capacity(count as usize);
        for idx in 0..count {
            let Ok(raw_id) = wp.GetMonitorDevicePathAt(idx) else {
                continue;
            };
            let mon_id = take_co_task_pwstr(raw_id);
            if mon_id.is_empty() {
                continue;
            }
            let wide = to_wide_nul(&mon_id);
            let rect_bounds = wp.GetMonitorRECT(PCWSTR(wide.as_ptr())).ok().and_then(|r| {
                let w = r.right - r.left;
                let h = r.bottom - r.top;
                (w > 0 && h > 0).then_some(DisplayBounds {
                    x: r.left,
                    y: r.top,
                    width: w as u32,
                    height: h as u32,
                })
            });
            out.push((mon_id, rect_bounds));
        }
        Ok(out)
    }
}

#[cfg(target_os = "windows")]
fn get_monitor_wallpaper(wp: &IDesktopWallpaper, monitor_id: &str) -> Result<String, PlatformError> {
    let wide = to_wide_nul(monitor_id);
    unsafe {
        let raw = wp
            .GetWallpaper(PCWSTR(wide.as_ptr()))
            .map_err(|e| PlatformError::new(format!("读取原系统壁纸路径失败: {e}")))?;
        Ok(take_co_task_pwstr(raw))
    }
}

#[cfg(target_os = "windows")]
fn set_monitor_wallpaper(
    wp: &IDesktopWallpaper,
    monitor_id: &str,
    wallpaper_path: &str,
) -> Result<(), PlatformError> {
    let wide_mon = to_wide_nul(monitor_id);
    let wide_path = to_wide_nul(wallpaper_path);
    unsafe {
        wp.SetWallpaper(PCWSTR(wide_mon.as_ptr()), PCWSTR(wide_path.as_ptr()))
            .map_err(|e| PlatformError::new(format!("写入 Windows 系统原生壁纸失败: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_windows_verbatim_and_unc_prefixes() {
        assert_eq!(
            normalize_windows_wallpaper_path(Path::new(r"\\?\C:\Users\Lufe\wall.jpg")),
            r"C:\Users\Lufe\wall.jpg"
        );
        assert_eq!(
            normalize_windows_wallpaper_path(Path::new(r"\\?\UNC\nas\share\wall.png")),
            r"\\nas\share\wall.png"
        );
    }

    #[test]
    fn matches_monitor_by_case_insensitive_device_path_then_bounds() {
        let candidates = vec![
            (
                r"\\?\DISPLAY#SKG2716#5&33CB46D0&0&UID4352#{e6f07b5f}".to_string(),
                Some(DisplayBounds {
                    x: 0,
                    y: 0,
                    width: 2560,
                    height: 1440,
                }),
            ),
            (
                r"\\?\DISPLAY#DEL4123#5&33CB46D0&0&UID4353#{e6f07b5f}".to_string(),
                Some(DisplayBounds {
                    x: 2560,
                    y: 0,
                    width: 1920,
                    height: 1080,
                }),
            ),
        ];

        // 1. 硬件路径忽略大小写精确命中
        let id = DisplayId::new(r"win-path:\\?\display#skg2716#5&33cb46d0&0&uid4352#{e6f07b5f}");
        assert_eq!(
            match_monitor_device_path(
                &id,
                DisplayBounds {
                    x: 0,
                    y: 0,
                    width: 1280,
                    height: 720
                },
                &candidates
            ),
            Some(candidates[0].0.as_str())
        );

        // 2. 降级身份按屏幕矩形边界精确命中副屏
        let fallback_id = DisplayId::new(r"win-unidentified:\\.\display2");
        assert_eq!(
            match_monitor_device_path(
                &fallback_id,
                DisplayBounds {
                    x: 2560,
                    y: 0,
                    width: 1920,
                    height: 1080
                },
                &candidates
            ),
            Some(candidates[1].0.as_str())
        );
    }
}
