//! 按需启用的「定时轮播」扩展调度器（未在扩展中心勾选时完全零开销，不访问磁盘也不切换壁纸）。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use dozewall_core::config::{AppConfig, LocalWallpaperItem};
use dozewall_core::model::{ScaleMode, WallpaperAsset, WallpaperKind};

/// 轻量级定时轮播状态机（挂接在现有 500ms 环境巡检节拍上，不额外开辟线程）。
pub struct PlaylistController {
    enabled: bool,
    interval: Duration,
    shuffle: bool,
    items: Vec<LocalWallpaperItem>,
    cursor: usize,
    last_switch: Instant,
}

impl PlaylistController {
    pub fn from_config(config: &AppConfig) -> Self {
        let mins = config.extensions.playlist_interval_minutes.max(1) as u64;
        Self {
            enabled: config.extensions.playlist_enabled,
            interval: Duration::from_secs(mins * 60),
            shuffle: config.extensions.playlist_shuffle,
            items: config
                .local_library
                .iter()
                .filter(|item| item.path.exists())
                .cloned()
                .collect(),
            cursor: 0,
            last_switch: Instant::now(),
        }
    }

    /// 当用户在管理界面修改扩展设置或增删本地库后热重载配置。
    pub fn reload(&mut self, config: &AppConfig) {
        let mins = config.extensions.playlist_interval_minutes.max(1) as u64;
        self.enabled = config.extensions.playlist_enabled;
        self.interval = Duration::from_secs(mins * 60);
        self.shuffle = config.extensions.playlist_shuffle;
        self.items = config
            .local_library
            .iter()
            .filter(|item| item.path.exists())
            .cloned()
            .collect();
        if self.cursor >= self.items.len() {
            self.cursor = 0;
        }
        self.last_switch = Instant::now();
    }

    /// 到达轮播间隔时返回下一份待切换壁纸，否则返回 `None`。
    pub fn poll_next(&mut self, current_path: Option<&PathBuf>) -> Option<(String, WallpaperAsset)> {
        if !self.enabled || self.items.len() < 2 {
            return None;
        }
        if self.last_switch.elapsed() < self.interval {
            return None;
        }
        self.pick_next_now(current_path)
    }

    /// 立即从本地库挑选下一份可用壁纸（供全局快捷键「切换下一张壁纸」与定时轮播复用）。
    pub fn pick_next_now(
        &mut self,
        current_path: Option<&PathBuf>,
    ) -> Option<(String, WallpaperAsset)> {
        if self.items.is_empty() {
            return None;
        }
        self.last_switch = Instant::now();

        let next_idx = if self.items.len() == 1 {
            0
        } else if self.shuffle {
            // 轻量无外部依赖伪随机选片，保证不连续重复同一张
            let seed = self.last_switch.elapsed().subsec_nanos() as usize
                ^ (self.cursor.wrapping_mul(31).wrapping_add(7));
            let mut candidate = seed % self.items.len();
            if current_path.is_some_and(|p| &self.items[candidate].path == p) {
                candidate = (candidate + 1) % self.items.len();
            }
            candidate
        } else {
            let candidate = (self.cursor + 1) % self.items.len();
            if current_path.is_some_and(|p| &self.items[candidate].path == p) {
                (candidate + 1) % self.items.len()
            } else {
                candidate
            }
        };

        self.cursor = next_idx;
        let item = &self.items[next_idx];
        let kind = if item.kind == "video" {
            WallpaperKind::Video { volume_percent: 0 }
        } else {
            WallpaperKind::StaticImage
        };
        Some((
            item.title.clone(),
            WallpaperAsset {
                path: item.path.clone(),
                kind,
                scale_mode: ScaleMode::Fill,
            },
        ))
    }
}
