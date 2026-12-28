//! 按需启用的「定时轮播」扩展调度器（未在扩展中心勾选时完全零开销，不访问磁盘也不切换壁纸）。
//!
//! - 支持「轮播全部本地壁纸库」与「仅轮播用户勾选的自选清单」两种范围模式；
//! - 自选清单模式严格只播放被勾选且文件仍存在的壁纸，不足 2 份时暂停自动轮换；
//! - 同时服务于全局快捷键「切换下一张壁纸」。

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use dozewall_core::config::{AppConfig, LocalWallpaperItem, PlaylistScope};
use dozewall_core::model::{ScaleMode, WallpaperAsset, WallpaperKind};

/// 轻量级定时轮播状态机（挂接在现有环境巡检节拍上，不额外开辟线程）。
pub struct PlaylistController {
    enabled: bool,
    interval: Duration,
    shuffle: bool,
    scope: PlaylistScope,
    /// 当前生效的轮播候选列表（按 `scope` 过滤后的结果）。
    items: Vec<LocalWallpaperItem>,
    /// 全部可用本地壁纸（当自选清单为空且用户手动按“下一张”快捷键时用于友好回退）。
    all_items: Vec<LocalWallpaperItem>,
    cursor: usize,
    last_switch: Instant,
}

impl PlaylistController {
    pub fn from_config(config: &AppConfig) -> Self {
        let mut ctrl = Self {
            enabled: false,
            interval: Duration::from_secs(30 * 60),
            shuffle: true,
            scope: PlaylistScope::AllLibrary,
            items: Vec::new(),
            all_items: Vec::new(),
            cursor: 0,
            last_switch: Instant::now(),
        };
        ctrl.reload(config);
        ctrl
    }

    /// 当用户在管理界面修改扩展设置、勾选轮播清单或增删本地库后热重载配置。
    pub fn reload(&mut self, config: &AppConfig) {
        let mins = config.extensions.playlist_interval_minutes.max(1) as u64;
        self.enabled = config.extensions.playlist_enabled;
        self.interval = Duration::from_secs(mins * 60);
        self.shuffle = config.extensions.playlist_shuffle;
        self.scope = config.extensions.playlist_scope;

        self.all_items = config
            .local_library
            .iter()
            .filter(|item| item.path.is_file())
            .cloned()
            .collect();

        self.items = match self.scope {
            PlaylistScope::AllLibrary => self.all_items.clone(),
            PlaylistScope::SelectedOnly => {
                let selected_set: HashSet<&str> = config
                    .extensions
                    .playlist_wallpaper_ids
                    .iter()
                    .map(String::as_str)
                    .collect();
                self.all_items
                    .iter()
                    .filter(|item| selected_set.contains(item.id.as_str()))
                    .cloned()
                    .collect()
            }
        };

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
        self.pick_from_pool(true, current_path)
    }

    /// 立即从轮播清单挑选下一份可用壁纸（供全局快捷键「切换下一张壁纸」调用）。
    ///
    /// - 若用户处于自选清单模式且已勾选至少 1 份可用壁纸，严格在自选清单内轮换；
    /// - 若自选清单为空（尚未挑选），友好回退至全部本地库，避免快捷键按下去无响应。
    pub fn pick_next_now(
        &mut self,
        current_path: Option<&PathBuf>,
    ) -> Option<(String, WallpaperAsset)> {
        if !self.items.is_empty() {
            self.pick_from_pool(true, current_path)
        } else {
            self.pick_from_pool(false, current_path)
        }
    }

    fn pick_from_pool(
        &mut self,
        use_filtered: bool,
        current_path: Option<&PathBuf>,
    ) -> Option<(String, WallpaperAsset)> {
        let pool = if use_filtered {
            &self.items
        } else {
            &self.all_items
        };
        if pool.is_empty() {
            return None;
        }
        self.last_switch = Instant::now();

        let next_idx = if pool.len() == 1 {
            0
        } else if self.shuffle {
            // 轻量无外部依赖伪随机选片，保证不连续重复同一张
            let seed = self.last_switch.elapsed().subsec_nanos() as usize
                ^ (self.cursor.wrapping_mul(31).wrapping_add(7));
            let mut candidate = seed % pool.len();
            if current_path.is_some_and(|p| &pool[candidate].path == p) {
                candidate = (candidate + 1) % pool.len();
            }
            candidate
        } else {
            let candidate = (self.cursor + 1) % pool.len();
            if current_path.is_some_and(|p| &pool[candidate].path == p) {
                (candidate + 1) % pool.len()
            } else {
                candidate
            }
        };

        self.cursor = next_idx;
        let item = &pool[next_idx];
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

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn make_item(id: &str, title: &str, path: PathBuf) -> LocalWallpaperItem {
        LocalWallpaperItem {
            id: id.to_string(),
            title: title.to_string(),
            kind: "image".to_string(),
            path,
            thumbnail_path: None,
            resolution: String::new(),
            size_bytes: 10,
            fps_label: String::new(),
            source_name: String::new(),
            remote_item_id: None,
            content_sha256: None,
        }
    }

    #[test]
    fn selected_only_scope_rotates_strictly_within_picked_wallpapers() {
        let dir = std::env::temp_dir().join(format!("dozewall-pl-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let p1 = dir.join("1.jpg");
        let p2 = dir.join("2.jpg");
        let p3 = dir.join("3.jpg");
        fs::write(&p1, b"1").unwrap();
        fs::write(&p2, b"2").unwrap();
        fs::write(&p3, b"3").unwrap();

        let mut cfg = AppConfig::default();
        cfg.extensions.playlist_enabled = true;
        cfg.extensions.playlist_shuffle = false;
        cfg.extensions.playlist_scope = PlaylistScope::SelectedOnly;
        cfg.extensions.playlist_wallpaper_ids = vec!["w1".to_string(), "w3".to_string()];
        cfg.local_library = vec![
            make_item("w1", "图一", p1.clone()),
            make_item("w2", "图二（未选）", p2.clone()),
            make_item("w3", "图三", p3.clone()),
        ];

        let mut ctrl = PlaylistController::from_config(&cfg);
        let mut cur = Some(p1.clone());
        for _ in 0..6 {
            let (title, asset) = ctrl.pick_next_now(cur.as_ref()).expect("pick next");
            assert_ne!(title, "图二（未选）");
            assert!(asset.path == p1 || asset.path == p3);
            cur = Some(asset.path);
        }

        // 若只选了 1 张，定时自动轮播返回 None（不越界播放未选壁纸）
        cfg.extensions.playlist_wallpaper_ids = vec!["w1".to_string()];
        ctrl.reload(&cfg);
        ctrl.last_switch = Instant::now() - Duration::from_secs(3600);
        assert!(ctrl.poll_next(Some(&p1)).is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
