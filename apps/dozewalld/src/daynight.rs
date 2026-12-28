//! 按需启用的「日夜 / 深浅色自动切换壁纸」调度器（纯本地零联网、零定位隐私）。
//!
//! - 支持「跟随系统深浅色外观」与「按本地时间段（如 07:00 日间 / 19:00 夜间）」两种触发模式；
//! - 仅在日夜阶段实际发生跨越或用户刚更新设置时切换壁纸，不打扰同一时段内用户的手动换图；
//! - 游戏全屏/锁屏深度休眠期间跳过切换，唤醒后立即对齐到当前正确时段。

use dozewall_core::config::{AppConfig, DayNightMode, LocalWallpaperItem};
use dozewall_core::model::{ScaleMode, WallpaperAsset, WallpaperKind};

/// 当前日夜阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DayNightPhase {
    Day,
    Night,
}

impl DayNightPhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Day => "日间 / 浅色",
            Self::Night => "夜间 / 深色",
        }
    }
}

/// 根据触发模式、系统深浅色状态与本地分钟数判定目标日夜阶段（纯函数，支持跨午夜时段）。
pub fn resolve_daynight_phase(
    mode: DayNightMode,
    is_system_dark: Option<bool>,
    local_minutes: u16,
    day_start_minutes: u16,
    night_start_minutes: u16,
) -> DayNightPhase {
    match mode {
        DayNightMode::SystemTheme => {
            if is_system_dark.unwrap_or(false) {
                DayNightPhase::Night
            } else {
                DayNightPhase::Day
            }
        }
        DayNightMode::Schedule => {
            let now = local_minutes % 1440;
            let day_s = day_start_minutes % 1440;
            let night_s = night_start_minutes % 1440;
            if day_s == night_s {
                return DayNightPhase::Day;
            }
            let is_day = if day_s < night_s {
                now >= day_s && now < night_s
            } else {
                now >= day_s || now < night_s
            };
            if is_day {
                DayNightPhase::Day
            } else {
                DayNightPhase::Night
            }
        }
    }
}

/// 日夜自动切换状态机。
pub struct DayNightController {
    enabled: bool,
    mode: DayNightMode,
    day_start_minutes: u16,
    night_start_minutes: u16,
    day_item: Option<LocalWallpaperItem>,
    night_item: Option<LocalWallpaperItem>,
    last_applied_phase: Option<DayNightPhase>,
}

impl DayNightController {
    pub fn from_config(config: &AppConfig) -> Self {
        let mut ctrl = Self {
            enabled: false,
            mode: DayNightMode::SystemTheme,
            day_start_minutes: 7 * 60,
            night_start_minutes: 19 * 60,
            day_item: None,
            night_item: None,
            last_applied_phase: None,
        };
        ctrl.reload(config);
        ctrl
    }

    pub fn reload(&mut self, config: &AppConfig) {
        let ext = &config.extensions;
        self.enabled = ext.daynight_enabled;
        self.mode = ext.daynight_mode;
        self.day_start_minutes = ext.daynight_day_start_minutes % 1440;
        self.night_start_minutes = ext.daynight_night_start_minutes % 1440;
        self.day_item = ext
            .daynight_day_wallpaper_id
            .as_deref()
            .and_then(|id| config.local_library.iter().find(|w| w.id == id))
            .filter(|w| w.path.is_file())
            .cloned();
        self.night_item = ext
            .daynight_night_wallpaper_id
            .as_deref()
            .and_then(|id| config.local_library.iter().find(|w| w.id == id))
            .filter(|w| w.path.is_file())
            .cloned();
        self.last_applied_phase = None;
    }

    /// 检查当前是否需要切换日/夜壁纸；无需切换时返回 `None`。
    pub fn poll_switch(
        &mut self,
        is_system_dark: Option<bool>,
        local_minutes: u16,
        current_asset: Option<&WallpaperAsset>,
    ) -> Option<(DayNightPhase, String, WallpaperAsset)> {
        if !self.enabled {
            return None;
        }
        let target_phase = resolve_daynight_phase(
            self.mode,
            is_system_dark,
            local_minutes,
            self.day_start_minutes,
            self.night_start_minutes,
        );
        if self.last_applied_phase == Some(target_phase) {
            return None;
        }

        let item = match target_phase {
            DayNightPhase::Day => self.day_item.as_ref(),
            DayNightPhase::Night => self.night_item.as_ref(),
        };
        let Some(item) = item else {
            self.last_applied_phase = Some(target_phase);
            return None;
        };
        if !item.path.is_file() {
            self.last_applied_phase = Some(target_phase);
            return None;
        }

        self.last_applied_phase = Some(target_phase);
        if current_asset.is_some_and(|a| a.path == item.path) {
            return None;
        }

        let scale_mode = current_asset.map(|a| a.scale_mode).unwrap_or(ScaleMode::Fill);
        let volume_percent = match current_asset.map(|a| &a.kind) {
            Some(WallpaperKind::Video { volume_percent }) => *volume_percent,
            _ => 0,
        };
        let kind = if item.kind == "video" {
            WallpaperKind::Video { volume_percent }
        } else {
            WallpaperKind::StaticImage
        };

        Some((
            target_phase,
            item.title.clone(),
            WallpaperAsset {
                path: item.path.clone(),
                kind,
                scale_mode,
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn resolves_system_theme_and_schedule_including_overnight_wrap() {
        assert_eq!(
            resolve_daynight_phase(DayNightMode::SystemTheme, Some(false), 1200, 420, 1140),
            DayNightPhase::Day
        );
        assert_eq!(
            resolve_daynight_phase(DayNightMode::SystemTheme, Some(true), 600, 420, 1140),
            DayNightPhase::Night
        );

        // 常规 07:00 ~ 19:00 为日间
        assert_eq!(
            resolve_daynight_phase(DayNightMode::Schedule, None, 6 * 60 + 59, 420, 1140),
            DayNightPhase::Night
        );
        assert_eq!(
            resolve_daynight_phase(DayNightMode::Schedule, None, 7 * 60, 420, 1140),
            DayNightPhase::Day
        );
        assert_eq!(
            resolve_daynight_phase(DayNightMode::Schedule, None, 19 * 60, 420, 1140),
            DayNightPhase::Night
        );

        // 跨午夜 20:00 ~ 06:00 为日间
        assert_eq!(
            resolve_daynight_phase(DayNightMode::Schedule, None, 22 * 60, 20 * 60, 6 * 60),
            DayNightPhase::Day
        );
        assert_eq!(
            resolve_daynight_phase(DayNightMode::Schedule, None, 3 * 60, 20 * 60, 6 * 60),
            DayNightPhase::Day
        );
        assert_eq!(
            resolve_daynight_phase(DayNightMode::Schedule, None, 12 * 60, 20 * 60, 6 * 60),
            DayNightPhase::Night
        );
    }

    #[test]
    fn controller_switches_once_per_phase_transition_and_respects_manual_override() {
        let dir = std::env::temp_dir().join(format!("dozewall-dn-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let day_path = dir.join("day.jpg");
        let night_path = dir.join("night.mp4");
        fs::write(&day_path, b"day").unwrap();
        fs::write(&night_path, b"night").unwrap();

        let mut cfg = AppConfig::default();
        cfg.extensions.daynight_enabled = true;
        cfg.extensions.daynight_mode = DayNightMode::SystemTheme;
        cfg.extensions.daynight_day_wallpaper_id = Some("wp-day".to_string());
        cfg.extensions.daynight_night_wallpaper_id = Some("wp-night".to_string());
        cfg.local_library.push(LocalWallpaperItem {
            id: "wp-day".to_string(),
            title: "晴空日间".to_string(),
            kind: "image".to_string(),
            path: day_path.clone(),
            thumbnail_path: None,
            resolution: String::new(),
            size_bytes: 3,
            fps_label: String::new(),
            source_name: String::new(),
            remote_item_id: None,
            content_sha256: None,
        });
        cfg.local_library.push(LocalWallpaperItem {
            id: "wp-night".to_string(),
            title: "静谧极夜".to_string(),
            kind: "video".to_string(),
            path: night_path.clone(),
            thumbnail_path: None,
            resolution: String::new(),
            size_bytes: 5,
            fps_label: String::new(),
            source_name: String::new(),
            remote_item_id: None,
            content_sha256: None,
        });

        let mut ctrl = DayNightController::from_config(&cfg);
        let first = ctrl.poll_switch(Some(false), 600, None).expect("day switch");
        assert_eq!(first.0, DayNightPhase::Day);
        assert_eq!(first.2.path, day_path);

        // 同一阶段不重复触发（哪怕用户手动换了别的图）
        assert!(ctrl.poll_switch(Some(false), 605, None).is_none());

        // 系统切深色立即触发夜间壁纸
        let second = ctrl
            .poll_switch(Some(true), 610, Some(&first.2))
            .expect("night switch");
        assert_eq!(second.0, DayNightPhase::Night);
        assert_eq!(second.2.path, night_path);
        assert_eq!(second.2.kind, WallpaperKind::Video { volume_percent: 0 });

        let _ = fs::remove_dir_all(&dir);
    }
}
