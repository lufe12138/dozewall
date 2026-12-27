//! 本地壁纸库管理、安全媒体流读取（含 HTTP Range 支持）、原生文件选择与缓存清理模块。

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use dozewall_core::config::{AppConfig, LocalWallpaperItem, thumbnail_cache_dir};

/// 通过系统原生文件选择对话框挑选本地图片或动态视频文件并生成库条目。
pub fn pick_local_wallpapers() -> Vec<LocalWallpaperItem> {
    let Some(paths) = rfd::FileDialog::new()
        .set_title("选择本地壁纸（支持静态图片与动态视频）")
        .add_filter(
            "壁纸文件 (图片 / MP4 视频)",
            &[
                "mp4", "m4v", "mov", "webm", "mkv", "png", "jpg", "jpeg", "webp", "bmp",
            ],
        )
        .pick_files()
    else {
        return Vec::new();
    };

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);

    paths
        .into_iter()
        .enumerate()
        .filter(|(_, p)| p.is_file())
        .map(|(idx, path)| build_local_item_from_path(path, now_ms + idx as u128, "本地导入", None, None))
        .collect()
}

/// 根据本地文件路径构造标准 `LocalWallpaperItem`。
pub fn build_local_item_from_path(
    path: PathBuf,
    unique_nonce: u128,
    source_name: &str,
    thumbnail_path: Option<PathBuf>,
    remote_item_id: Option<String>,
) -> LocalWallpaperItem {
    let title = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("未命名壁纸")
        .to_string();

    let is_video = is_video_path(&path);
    let size_bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);

    LocalWallpaperItem {
        id: format!("local-{unique_nonce}"),
        title,
        kind: if is_video {
            "video".to_string()
        } else {
            "image".to_string()
        },
        path,
        thumbnail_path,
        resolution: if is_video {
            "本地视频".to_string()
        } else {
            "本地图片".to_string()
        },
        size_bytes,
        fps_label: if is_video {
            "硬解动态".to_string()
        } else {
            "静态原画".to_string()
        },
        source_name: source_name.to_string(),
        remote_item_id,
    }
}

pub fn is_video_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "wmv"
            )
        })
}

/// 根据壁纸条目 ID 查找白名单允许预览的本地文件（优先返回静态封面缩略图，避免视频缩略图全量读取）。
pub fn resolve_allowed_media_path(config: &AppConfig, item_id: &str, prefer_thumb: bool) -> Option<PathBuf> {
    let item = config.local_library.iter().find(|w| w.id == item_id)?;
    if prefer_thumb
        && let Some(thumb) = &item.thumbnail_path
        && thumb.is_file()
    {
        return Some(thumb.clone());
    }
    if item.path.is_file() {
        Some(item.path.clone())
    } else {
        None
    }
}

/// 在系统文件管理器中选中并打开指定壁纸文件所在位置。
pub fn reveal_in_file_manager(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err("该壁纸原文件已不存在或已被移动".to_string());
    }

    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer.exe")
            .arg(format!("/select,{}", path.display()))
            .spawn()
            .map_err(|e| format!("打开资源管理器失败: {e}"))?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
            .map_err(|e| format!("打开访达失败: {e}"))?;
        Ok(())
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(parent) = path.parent() {
            let _ = std::process::Command::new("xdg-open").arg(parent).spawn();
        }
        Ok(())
    }
}

/// 计算缩略图缓存目录当前占用的总字节数。
pub fn compute_cache_size_bytes() -> u64 {
    let dir = thumbnail_cache_dir();
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

/// 清空封面缩略图缓存目录（不会删除用户本地导入或已下载的壁纸原文件）。
pub fn clear_thumbnail_cache() -> Result<u64, String> {
    let dir = thumbnail_cache_dir();
    if !dir.exists() {
        return Ok(0);
    }
    let mut freed = 0u64;
    let entries = fs::read_dir(&dir).map_err(|e| format!("读取缓存目录失败: {e}"))?;
    for entry in entries.flatten() {
        if let Ok(meta) = entry.metadata()
            && meta.is_file()
        {
            freed += meta.len();
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(freed)
}

/// 推断本地媒体文件的 MIME 类型。
pub fn mime_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        Some("mp4") | Some("m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("mkv") => "video/x-matroska",
        _ => "application/octet-stream",
    }
}

/// 本地媒体分片读取结果（支持 HTTP `206 Partial Content` 响应）。
pub struct MediaRangeChunk {
    pub status_code: u16,
    pub bytes: Vec<u8>,
    pub content_range: Option<(u64, u64, u64)>,
}

/// 读取文件片段（支持 HTTP `Range: bytes=start-end`，供 WebView `<video>` 极速加载首帧封面）。
pub fn read_file_range(path: &Path, range_header: Option<&str>) -> Result<MediaRangeChunk, String> {
    let mut file = File::open(path).map_err(|e| format!("打开媒体文件失败: {e}"))?;
    let total = file
        .metadata()
        .map_err(|e| format!("读取文件大小失败: {e}"))?
        .len();

    if let Some(raw) = range_header
        && let Some(spec) = raw.strip_prefix("bytes=")
        && let Some((start_s, end_s)) = spec.split_once('-')
    {
        let start = start_s.parse::<u64>().unwrap_or(0).min(total.saturating_sub(1));
        let max_chunk: u64 = 2 * 1024 * 1024;
        let requested_end = end_s
            .parse::<u64>()
            .ok()
            .unwrap_or_else(|| (start + max_chunk - 1).min(total.saturating_sub(1)));
        let end = requested_end.min(total.saturating_sub(1));
        if start <= end && total > 0 {
            let len = (end - start + 1) as usize;
            file.seek(SeekFrom::Start(start))
                .map_err(|e| format!("定位文件偏移失败: {e}"))?;
            let mut buf = vec![0u8; len];
            file.read_exact(&mut buf)
                .map_err(|e| format!("读取文件分片失败: {e}"))?;
            return Ok(MediaRangeChunk {
                status_code: 206,
                bytes: buf,
                content_range: Some((start, end, total)),
            });
        }
    }

    // 非分片全量读取（限制单次不超过 32 MiB，超大视频强制走分片首帧预览）
    let cap = total.min(32 * 1024 * 1024) as usize;
    let mut buf = vec![0u8; cap];
    let n = file
        .read(&mut buf)
        .map_err(|e| format!("读取文件失败: {e}"))?;
    buf.truncate(n);
    Ok(MediaRangeChunk {
        status_code: 200,
        bytes: buf,
        content_range: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_file_range_supports_full_and_partial_slices() {
        let dir = std::env::temp_dir().join(format!(
            "dozewall-ui-range-test-{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let file = dir.join("sample.mp4");
        fs::write(&file, b"0123456789abcdef").expect("write temp media");

        let partial = read_file_range(&file, Some("bytes=2-5")).expect("partial read");
        assert_eq!(partial.status_code, 206);
        assert_eq!(partial.bytes, b"2345");
        assert_eq!(partial.content_range, Some((2, 5, 16)));

        let full = read_file_range(&file, None).expect("full read");
        assert_eq!(full.status_code, 200);
        assert_eq!(full.bytes, b"0123456789abcdef");
        assert_eq!(full.content_range, None);

        let _ = fs::remove_dir_all(&dir);
    }
}
