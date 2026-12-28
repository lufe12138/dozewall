//! `dozewall-sync`：高内聚、零后台常驻占用的 WebDAV 多设备同步引擎。
//!
//! 严格与常驻后台 `dozewalld` 解耦，仅由按需启动的 `dozewall-ui` 调用：
//! - 支持双向智能合并、仅推送到云端、仅从云端拉取三种同步策略；
//! - 支持按类别独立开关（偏好设置 / 动态壁纸源 / 壁纸库与文件）；
//! - 壁纸文件按 SHA-256 指纹严格去重，并支持单文件体积保护上限，避免大体积 4K 视频刷爆网盘流量。

pub mod bundle;
pub mod webdav;

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use dozewall_core::config::{AppConfig, LocalWallpaperItem};
use serde::{Deserialize, Serialize};

use crate::bundle::{
    SYNC_BUNDLE_SCHEMA_VERSION, SYNC_MANIFEST_FILENAME, SYNC_WALLPAPERS_SUBDIR, SyncBundle,
    SyncedWallpaperRecord, apply_remote_settings, build_remote_wallpaper_filename,
    extract_local_settings, hash_file_sha256, merge_sources_union, merge_wallpaper_records,
};
use crate::webdav::{WebDavAccount, WebDavClient};

/// 云端同步清单 JSON 允许的最大体积（4 MiB）。
const MAX_SYNC_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;

/// WebDAV 同步操作错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncError {
    pub message: String,
}

impl SyncError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for SyncError {}

/// 同步方向模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    /// 智能双向合并：拉取云端新增壁纸/源与较新配置，同时补齐上传本机新增内容。
    Bidirectional,
    /// 以本机为准覆盖推送到云端。
    PushOnly,
    /// 以云端为准拉取并合入本机。
    PullOnly,
    /// 本地改动防抖自动增量上传：始终保留本机最新设置，并与云端已有壁纸/源清单并集保留，不触发意外下载。
    AutoPush,
}

/// 实时推送给前端的同步进度事件。
#[derive(Debug, Clone, Serialize)]
pub struct SyncProgress {
    pub stage: String,
    pub detail: String,
    pub percent: u8,
}

/// 单次 WebDAV 同步完成后的结构化汇报。
#[derive(Debug, Clone, Serialize)]
pub struct SyncReport {
    pub mode: SyncMode,
    pub uploaded_files: usize,
    pub downloaded_files: usize,
    pub skipped_large_files: usize,
    pub settings_updated: bool,
    pub sources_count: usize,
    pub synced_at_unix_secs: u64,
    pub summary: String,
    /// 若用户开启「拉取后自动应用主屏壁纸」且云端主屏壁纸已落盘到本地库，返回对应的本地库条目 ID。
    pub suggested_primary_wallpaper_id: Option<String>,
}

/// 测试 WebDAV 账号与目录连接是否可用。
pub fn test_webdav_account(account: WebDavAccount) -> Result<(), SyncError> {
    let client = WebDavClient::new(account);
    client.test_connection()
}

/// 执行完整的 WebDAV 同步流程，直接更新传入的 `AppConfig`（由调用方持久化到磁盘）。
pub fn run_webdav_sync<F>(
    account: WebDavAccount,
    config: &mut AppConfig,
    mode: SyncMode,
    mut on_progress: F,
) -> Result<SyncReport, SyncError>
where
    F: FnMut(SyncProgress),
{
    let client = WebDavClient::new(account);
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    on_progress(SyncProgress {
        stage: "connecting".to_string(),
        detail: "正在连接 WebDAV 并校验同步目录...".to_string(),
        percent: 8,
    });
    client.test_connection()?;

    let max_file_bytes: u64 = if config.sync.max_file_size_mb == 0 {
        0
    } else {
        u64::from(config.sync.max_file_size_mb) * 1024 * 1024
    };

    // 1. 拉取远端现有同步清单（如果首次同步不存在则返回 None）
    on_progress(SyncProgress {
        stage: "fetching".to_string(),
        detail: "正在读取云端同步清单...".to_string(),
        percent: 18,
    });
    let remote_bundle: Option<SyncBundle> = match client.get_bytes(
        SYNC_MANIFEST_FILENAME,
        MAX_SYNC_MANIFEST_BYTES,
    )? {
        Some(bytes) => {
            let parsed: SyncBundle = serde_json::from_slice(&bytes)
                .map_err(|e| SyncError::new(format!("解析云端同步清单失败: {e}")))?;
            Some(parsed)
        }
        None => None,
    };

    if mode == SyncMode::PullOnly && remote_bundle.is_none() {
        return Err(SyncError::new(
            "云端尚无 DozeWall 同步记录，请先在另一台设备上执行一次推送或双向同步",
        ));
    }

    let mut settings_updated = false;
    let mut uploaded_files = 0usize;
    let mut downloaded_files = 0usize;
    let mut skipped_large_files = 0usize;

    let should_pull_remote = matches!(mode, SyncMode::Bidirectional | SyncMode::PullOnly);

    // 2. 合并设置与偏好（仅双向同步或仅拉取时吸纳云端设置，自动上传与手动推送均以本机最新设置为准）
    if config.sync.sync_settings
        && should_pull_remote
        && let Some(ref rb) = remote_bundle
        && let Some(ref remote_settings) = rb.settings
    {
        let should_apply = mode == SyncMode::PullOnly
            || rb.updated_at_unix_secs > config.sync.last_sync_unix_secs;
        if should_apply {
            apply_remote_settings(config, remote_settings);
            settings_updated = true;
        }
    }

    // 3. 合并动态壁纸源（按 ID 并集融合，不误删另一台设备自定义源）
    if config.sync.sync_sources
        && should_pull_remote
        && let Some(ref rb) = remote_bundle
        && let Some(ref remote_sources) = rb.sources
    {
        config.sources = merge_sources_union(
            &config.sources,
            remote_sources,
            mode == SyncMode::PullOnly,
        );
    }

    // 4. 计算并缓存本地壁纸库 SHA-256 指纹（仅对存在且尚未缓存指纹的条目计算一次）
    let mut local_records: Vec<SyncedWallpaperRecord> = Vec::new();
    let mut local_by_sha: HashMap<String, usize> = HashMap::new();
    let mut primary_sha_local: Option<String> = None;

    if config.sync.sync_wallpapers {
        on_progress(SyncProgress {
            stage: "hashing".to_string(),
            detail: "正在比对本地壁纸指纹（仅增量同步差异文件）...".to_string(),
            percent: 32,
        });

        let primary_path_opt = config.displays.values().next().map(|a| a.path.clone());

        for (idx, item) in config.local_library.iter_mut().enumerate() {
            if !item.path.is_file() {
                continue;
            }
            let actual_size = fs::metadata(&item.path)
                .map(|m| m.len())
                .unwrap_or(item.size_bytes);
            item.size_bytes = actual_size;

            let sha = match item.content_sha256.clone().filter(|s| s.len() == 64) {
                Some(cached) => cached,
                None => match hash_file_sha256(&item.path) {
                    Ok(h) => {
                        item.content_sha256 = Some(h.clone());
                        h
                    }
                    Err(_) => continue,
                },
            };

            if primary_path_opt.as_ref() == Some(&item.path) {
                primary_sha_local = Some(sha.clone());
            }

            local_by_sha.insert(sha.clone(), idx);

            if max_file_bytes > 0 && actual_size > max_file_bytes {
                skipped_large_files += 1;
                continue;
            }

            let file_name = build_remote_wallpaper_filename(&sha, &item.path);
            let remote_rel_path = format!("{SYNC_WALLPAPERS_SUBDIR}/{file_name}");
            local_records.push(SyncedWallpaperRecord {
                sha256: sha,
                remote_rel_path,
                file_name,
                title: item.title.clone(),
                kind: item.kind.clone(),
                resolution: item.resolution.clone(),
                size_bytes: actual_size,
                fps_label: item.fps_label.clone(),
                source_name: item.source_name.clone(),
                remote_item_id: item.remote_item_id.clone(),
            });
        }

        // 5. 下载本地缺失的云端壁纸到用户自定义的壁纸存储目录（仅双向合并与手动下载触发）
        if should_pull_remote
            && let Some(ref rb) = remote_bundle
            && let Some(ref remote_wallpapers) = rb.wallpapers
        {
            let target_dir = config.effective_wallpapers_dir();
            let missing: Vec<&SyncedWallpaperRecord> = remote_wallpapers
                .iter()
                .filter(|r| !local_by_sha.contains_key(&r.sha256.to_ascii_lowercase()))
                .collect();

            let total_dl = missing.len().max(1);
            for (i, rec) in missing.into_iter().enumerate() {
                if max_file_bytes > 0 && rec.size_bytes > max_file_bytes {
                    skipped_large_files += 1;
                    continue;
                }
                let pct = 38 + ((i * 25) / total_dl) as u8;
                on_progress(SyncProgress {
                    stage: "downloading".to_string(),
                    detail: format!("正在拉取云端壁纸 ({}/{})：{}", i + 1, total_dl, rec.title),
                    percent: pct.min(63),
                });

                let dest_path = target_dir.join(&rec.file_name);
                match client.download_file_verified(
                    &rec.remote_rel_path,
                    &dest_path,
                    &rec.sha256,
                    max_file_bytes,
                ) {
                    Ok(bytes) => {
                        let new_item = LocalWallpaperItem {
                            id: format!("sync-{now_secs}-{i}"),
                            title: rec.title.clone(),
                            kind: rec.kind.clone(),
                            path: dest_path,
                            thumbnail_path: None,
                            resolution: rec.resolution.clone(),
                            size_bytes: bytes,
                            fps_label: rec.fps_label.clone(),
                            source_name: format!("云端同步 · {}", rec.source_name),
                            remote_item_id: rec.remote_item_id.clone(),
                            content_sha256: Some(rec.sha256.clone()),
                        };
                        config.local_library.insert(0, new_item);
                        local_by_sha.insert(rec.sha256.to_ascii_lowercase(), 0);
                        downloaded_files += 1;
                    }
                    Err(err) => {
                        // 单份远端缺失或损坏不阻断其余壁纸同步
                        on_progress(SyncProgress {
                            stage: "downloading".to_string(),
                            detail: format!("跳过云端壁纸「{}」：{}", rec.title, err),
                            percent: pct.min(63),
                        });
                    }
                }
            }
        }

        // 6. 上传云端缺失的本机壁纸文件（按 SHA-256 检查 HEAD 去重，绝不重复上传）
        if mode != SyncMode::PullOnly && !local_records.is_empty() {
            client.ensure_collection(SYNC_WALLPAPERS_SUBDIR)?;
            let remote_sha_set: HashMap<String, ()> = remote_bundle
                .as_ref()
                .and_then(|b| b.wallpapers.as_ref())
                .map(|list| {
                    list.iter()
                        .map(|r| (r.sha256.to_ascii_lowercase(), ()))
                        .collect()
                })
                .unwrap_or_default();

            let to_upload: Vec<&SyncedWallpaperRecord> = local_records
                .iter()
                .filter(|r| {
                    mode == SyncMode::PushOnly
                        || !remote_sha_set.contains_key(&r.sha256.to_ascii_lowercase())
                })
                .collect();

            let total_up = to_upload.len().max(1);
            for (i, rec) in to_upload.into_iter().enumerate() {
                let pct = 65 + ((i * 25) / total_up) as u8;
                let Some(local_item) = config
                    .local_library
                    .iter()
                    .find(|w| w.content_sha256.as_deref() == Some(rec.sha256.as_str()))
                else {
                    continue;
                };

                // 先发一次轻量 HEAD 确认云端尚未存有同指纹文件
                if client.exists(&rec.remote_rel_path).unwrap_or(false) {
                    continue;
                }

                on_progress(SyncProgress {
                    stage: "uploading".to_string(),
                    detail: format!("正在上传壁纸 ({}/{})：{}", i + 1, total_up, rec.title),
                    percent: pct.min(90),
                });

                let mime = mime_for_sync_path(&local_item.path);
                client.upload_file_stream(&rec.remote_rel_path, &local_item.path, mime)?;
                uploaded_files += 1;
            }
        }
    }

    // 7. 若非仅拉取模式，写回最新合并后的同步清单 `dozewall-sync.json`
    let merged_remote_wallpapers = if config.sync.sync_wallpapers {
        let remote_list = remote_bundle
            .as_ref()
            .and_then(|b| b.wallpapers.as_deref())
            .unwrap_or(&[]);
        if mode == SyncMode::PushOnly {
            Some(local_records)
        } else {
            Some(merge_wallpaper_records(&local_records, remote_list))
        }
    } else {
        remote_bundle.as_ref().and_then(|b| b.wallpapers.clone())
    };

    let primary_sha_final = primary_sha_local
        .or_else(|| remote_bundle.as_ref().and_then(|b| b.primary_wallpaper_sha256.clone()));

    if mode != SyncMode::PullOnly {
        on_progress(SyncProgress {
            stage: "committing".to_string(),
            detail: "正在写入最新云端同步清单...".to_string(),
            percent: 94,
        });

        let next_bundle = SyncBundle {
            schema_version: SYNC_BUNDLE_SCHEMA_VERSION,
            updated_at_unix_secs: now_secs,
            device_name: detect_device_name(),
            settings: if config.sync.sync_settings {
                Some(extract_local_settings(config))
            } else {
                remote_bundle.as_ref().and_then(|b| b.settings.clone())
            },
            sources: if config.sync.sync_sources {
                if mode == SyncMode::AutoPush
                    && let Some(ref remote_sources) =
                        remote_bundle.as_ref().and_then(|b| b.sources.clone())
                {
                    Some(merge_sources_union(&config.sources, remote_sources, false))
                } else {
                    Some(config.sources.clone())
                }
            } else {
                remote_bundle.as_ref().and_then(|b| b.sources.clone())
            },
            wallpapers: merged_remote_wallpapers,
            primary_wallpaper_sha256: primary_sha_final.clone(),
        };

        let json_bytes = serde_json::to_vec_pretty(&next_bundle)
            .map_err(|e| SyncError::new(format!("序列化同步清单失败: {e}")))?;
        client.put_bytes(
            SYNC_MANIFEST_FILENAME,
            &json_bytes,
            "application/json; charset=utf-8",
        )?;
    }

    let suggested_primary_wallpaper_id = if config.sync.auto_apply_primary_wallpaper
        && should_pull_remote
        && let Some(ref target_sha) = remote_bundle
            .as_ref()
            .and_then(|b| b.primary_wallpaper_sha256.clone())
    {
        config
            .local_library
            .iter()
            .find(|w| w.content_sha256.as_deref() == Some(target_sha.as_str()) && w.path.is_file())
            .map(|w| w.id.clone())
    } else {
        None
    };

    let mut parts = Vec::new();
    if uploaded_files > 0 {
        parts.push(format!("上传 {uploaded_files} 份壁纸"));
    }
    if downloaded_files > 0 {
        parts.push(format!("拉取 {downloaded_files} 份壁纸"));
    }
    if settings_updated {
        parts.push("已同步外观与省电设置".to_string());
    }
    if skipped_large_files > 0 {
        parts.push(format!("跳过 {skipped_large_files} 份超大文件"));
    }
    if parts.is_empty() {
        let fallback = match mode {
            SyncMode::PushOnly => "已将本机配置与壁纸清单上传至云端",
            SyncMode::AutoPush => "已自动将最新改动增量上传至云端",
            SyncMode::PullOnly => "云端配置与壁纸均已是最新，无需下载",
            SyncMode::Bidirectional => "两端配置与壁纸已是最新一致",
        };
        parts.push(fallback.to_string());
    }
    let summary = parts.join(" · ");

    config.sync.last_sync_unix_secs = now_secs;
    config.sync.last_sync_summary = summary.clone();

    on_progress(SyncProgress {
        stage: "done".to_string(),
        detail: summary.clone(),
        percent: 100,
    });

    Ok(SyncReport {
        mode,
        uploaded_files,
        downloaded_files,
        skipped_large_files,
        settings_updated,
        sources_count: config.sources.len(),
        synced_at_unix_secs: now_secs,
        summary,
        suggested_primary_wallpaper_id,
    })
}

fn detect_device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "DozeWall-Device".to_string())
}

fn mime_for_sync_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("mp4") | Some("m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("mkv") => "video/x-matroska",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_mode_serializes_as_snake_case_for_ui_rpc() {
        assert_eq!(serde_json::to_string(&SyncMode::Bidirectional).unwrap(), "\"bidirectional\"");
        assert_eq!(serde_json::to_string(&SyncMode::PushOnly).unwrap(), "\"push_only\"");
        assert_eq!(serde_json::to_string(&SyncMode::PullOnly).unwrap(), "\"pull_only\"");
        assert_eq!(serde_json::to_string(&SyncMode::AutoPush).unwrap(), "\"auto_push\"");
        let parsed: SyncMode = serde_json::from_str("\"auto_push\"").unwrap();
        assert_eq!(parsed, SyncMode::AutoPush);
    }
}
