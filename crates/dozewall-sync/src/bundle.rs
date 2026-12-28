//! 跨设备可移植同步清单结构、文件 SHA-256 指纹计算与纯函数合并逻辑。
//!
//! 严禁在同步清单中写入：
//! - WebDAV 密码或任何敏感凭据；
//! - 本机绝对磁盘路径（如 `C:\...` / `D:\...`）与本机物理显示器硬件 ID；
//! - 本机开机自启状态（每台设备可各自独立开关）。

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use dozewall_core::config::{
    AppConfig, ExtensionPreferences, UiPreferences, WallpaperSourceConfig,
};
use dozewall_core::model::PowerPolicy;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::SyncError;

/// 云端同步清单文件名。
pub const SYNC_MANIFEST_FILENAME: &str = "dozewall-sync.json";

/// 云端壁纸文件子目录名。
pub const SYNC_WALLPAPERS_SUBDIR: &str = "wallpapers";

/// 同步清单结构版本。
pub const SYNC_BUNDLE_SCHEMA_VERSION: u32 = 1;

/// 可跨设备同步的偏好与省电设置（不含密码与本机盘符路径）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedSettings {
    pub ui: UiPreferences,
    pub power_policy: PowerPolicy,
    pub extensions: ExtensionPreferences,
}

/// 可跨设备同步的单条壁纸记录（通过 SHA-256 与相对云端路径去重）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedWallpaperRecord {
    pub sha256: String,
    pub remote_rel_path: String,
    pub file_name: String,
    pub title: String,
    pub kind: String,
    pub resolution: String,
    pub size_bytes: u64,
    pub fps_label: String,
    pub source_name: String,
    #[serde(default)]
    pub remote_item_id: Option<String>,
}

/// 存放在 WebDAV 根目录 `dozewall-sync.json` 中的跨设备同步包。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncBundle {
    #[serde(default = "default_bundle_version")]
    pub schema_version: u32,
    pub updated_at_unix_secs: u64,
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub settings: Option<SyncedSettings>,
    #[serde(default)]
    pub sources: Option<Vec<WallpaperSourceConfig>>,
    #[serde(default)]
    pub wallpapers: Option<Vec<SyncedWallpaperRecord>>,
    /// 源设备当前主屏正在使用的壁纸指纹（供目标设备按需自动应用）。
    #[serde(default)]
    pub primary_wallpaper_sha256: Option<String>,
}

fn default_bundle_version() -> u32 {
    SYNC_BUNDLE_SCHEMA_VERSION
}

/// 流式计算任意本地文件的 SHA-256 小写十六进制指纹（低内存占用，不一次性读入整文件）。
pub fn hash_file_sha256(path: &Path) -> Result<String, SyncError> {
    let mut file = File::open(path)
        .map_err(|e| SyncError::new(format!("打开壁纸计算指纹失败 ({}): {e}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| SyncError::new(format!("读取壁纸计算指纹失败: {e}")))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(encode_hex_lower(&hasher.finalize()))
}

/// 生成安全且唯一的云端壁纸文件名（`<sha256前16位>_<安全文件名>.<ext>`）。
pub fn build_remote_wallpaper_filename(sha256: &str, original_path: &Path) -> String {
    let prefix: String = sha256.chars().take(16).collect();
    let ext = original_path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|e| {
            matches!(
                e.as_str(),
                "mp4" | "m4v" | "mov" | "webm" | "mkv" | "png" | "jpg" | "jpeg" | "webp" | "bmp"
            )
        })
        .unwrap_or_else(|| "jpg".to_string());
    let stem = original_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("wallpaper");
    let safe_stem: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(36)
        .collect();
    let clean_stem = safe_stem.trim_matches('_');
    if clean_stem.is_empty() {
        format!("{prefix}.{ext}")
    } else {
        format!("{prefix}_{clean_stem}.{ext}")
    }
}

/// 合并本地与云端的动态壁纸源（按 `id` 并集去重，保留两边新增的自定义源）。
pub fn merge_sources_union(
    local: &[WallpaperSourceConfig],
    remote: &[WallpaperSourceConfig],
    prefer_remote_existing: bool,
) -> Vec<WallpaperSourceConfig> {
    let mut merged: Vec<WallpaperSourceConfig> = local.to_vec();
    let mut index_by_id: HashMap<String, usize> = merged
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id.clone(), i))
        .collect();

    for r in remote {
        if let Some(&idx) = index_by_id.get(&r.id) {
            if prefer_remote_existing {
                merged[idx] = r.clone();
            }
        } else {
            index_by_id.insert(r.id.clone(), merged.len());
            merged.push(r.clone());
        }
    }
    merged
}

/// 合并两端的壁纸元数据清单（按 SHA-256 指纹去重，合并为完整并集）。
pub fn merge_wallpaper_records(
    local: &[SyncedWallpaperRecord],
    remote: &[SyncedWallpaperRecord],
) -> Vec<SyncedWallpaperRecord> {
    let mut merged = Vec::with_capacity(local.len() + remote.len());
    let mut seen: HashMap<String, usize> = HashMap::new();

    for rec in local.iter().chain(remote.iter()) {
        let key = rec.sha256.to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        if let std::collections::hash_map::Entry::Vacant(e) = seen.entry(key) {
            e.insert(merged.len());
            merged.push(rec.clone());
        }
    }
    merged
}

/// 提取本机当前用于同步的通用偏好快照（刻意保留本机 `sync_enabled` 避免同步后意外自关扩展）。
pub fn extract_local_settings(cfg: &AppConfig) -> SyncedSettings {
    SyncedSettings {
        ui: cfg.ui.clone(),
        power_policy: cfg.power_policy,
        extensions: cfg.extensions.clone(),
    }
}

/// 将云端通用偏好合并回本地配置（保留本机的 `sync_enabled = true` 状态）。
pub fn apply_remote_settings(cfg: &mut AppConfig, remote: &SyncedSettings) {
    let keep_sync_enabled = cfg.extensions.sync_enabled;
    cfg.ui = remote.ui.clone();
    cfg.power_policy = remote.power_policy;
    cfg.extensions = remote.extensions.clone();
    cfg.extensions.sync_enabled = keep_sync_enabled || remote.extensions.sync_enabled;
}

pub(crate) fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use dozewall_core::config::WallpaperSourceKind;

    use super::*;

    #[test]
    fn merges_sources_and_wallpapers_by_identity_without_duplicates() {
        let s1 = WallpaperSourceConfig {
            id: "src-bing-uhd".into(),
            name: "必应".into(),
            kind: WallpaperSourceKind::BingUhd,
            url: "https://cn.bing.com/test".into(),
            enabled: true,
            builtin: true,
        };
        let s_custom_a = WallpaperSourceConfig {
            id: "src-a".into(),
            name: "设备 A 源".into(),
            kind: WallpaperSourceKind::JsonFeed,
            url: "https://a.example.com/feed.json".into(),
            enabled: true,
            builtin: false,
        };
        let s_custom_b = WallpaperSourceConfig {
            id: "src-b".into(),
            name: "设备 B 源".into(),
            kind: WallpaperSourceKind::JsonFeed,
            url: "https://b.example.com/feed.json".into(),
            enabled: true,
            builtin: false,
        };

        let merged = merge_sources_union(&[s1.clone(), s_custom_a], &[s1, s_custom_b], false);
        assert_eq!(merged.len(), 3);

        let w1 = SyncedWallpaperRecord {
            sha256: "a".repeat(64),
            remote_rel_path: "wallpapers/aaa_demo.mp4".into(),
            file_name: "aaa_demo.mp4".into(),
            title: "Demo".into(),
            kind: "video".into(),
            resolution: "4K".into(),
            size_bytes: 1000,
            fps_label: "60 FPS".into(),
            source_name: "本地导入".into(),
            remote_item_id: None,
        };
        let w2 = SyncedWallpaperRecord {
            sha256: "b".repeat(64),
            remote_rel_path: "wallpapers/bbb_sky.jpg".into(),
            file_name: "bbb_sky.jpg".into(),
            title: "Sky".into(),
            kind: "image".into(),
            resolution: "4K".into(),
            size_bytes: 500,
            fps_label: "静态".into(),
            source_name: "必应".into(),
            remote_item_id: None,
        };
        let merged_w = merge_wallpaper_records(std::slice::from_ref(&w1), &[w1.clone(), w2]);
        assert_eq!(merged_w.len(), 2);
    }

    #[test]
    fn builds_safe_remote_wallpaper_filename_without_traversal() {
        let name = build_remote_wallpaper_filename(
            "0123456789abcdef9999",
            &PathBuf::from("../../桌面 极光!!.MP4"),
        );
        assert!(name.starts_with("0123456789abcdef"));
        assert!(name.ends_with(".mp4"));
        assert!(!name.contains(".."));
        assert!(!name.contains('/'));
    }
}
