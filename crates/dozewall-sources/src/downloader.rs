//! 安全流式壁纸下载器（支持进度回调、最大体积保护、文件名防路径穿越与 `.part` 原子落盘）。

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{RemoteWallpaperItem, SourceError, build_http_agent, validate_public_http_url};

/// 单份壁纸允许下载的最大体积上限（256 MiB，避免恶意无限流撑满磁盘）。
pub const MAX_WALLPAPER_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;

/// 封面缩略图最大体积上限（8 MiB）。
pub const MAX_THUMBNAIL_BYTES: u64 = 8 * 1024 * 1024;

/// 下载完成结果。
#[derive(Debug, Clone)]
pub struct DownloadedAsset {
    pub file_path: PathBuf,
    pub thumbnail_path: Option<PathBuf>,
    pub bytes_written: u64,
}

/// 将远端壁纸条目安全流式下载到本地目录，期间通过 `on_progress(downloaded, total_opt)` 汇报进度。
pub fn download_remote_wallpaper<F>(
    item: &RemoteWallpaperItem,
    wallpapers_dir: &Path,
    cache_dir: &Path,
    mut on_progress: F,
) -> Result<DownloadedAsset, SourceError>
where
    F: FnMut(u64, Option<u64>),
{
    let download_url = validate_public_http_url(&item.download_url)?;
    fs::create_dir_all(wallpapers_dir)
        .map_err(|e| SourceError::new(format!("创建壁纸下载目录失败: {e}")))?;

    let ext = infer_safe_extension(&download_url, &item.kind);
    let safe_stem = sanitize_file_stem(&item.id);
    let final_path = wallpapers_dir.join(format!("{safe_stem}.{ext}"));
    let part_path = wallpapers_dir.join(format!("{safe_stem}.{ext}.part"));

    let agent = build_http_agent(Duration::from_secs(120));
    let response = agent
        .get(&download_url)
        .call()
        .map_err(|e| SourceError::new(format!("下载壁纸失败: {e}")))?;

    let total_len = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| (item.size_bytes > 0).then_some(item.size_bytes));

    if let Some(len) = total_len
        && len > MAX_WALLPAPER_DOWNLOAD_BYTES
    {
        return Err(SourceError::new("目标壁纸文件超过 256 MB 安全上限，已取消下载"));
    }

    let mut file = File::create(&part_path)
        .map_err(|e| SourceError::new(format!("创建下载临时文件失败: {e}")))?;
    let mut reader = response.into_body().into_reader();
    let mut buf = [0u8; 32 * 1024];
    let mut written: u64 = 0;

    loop {
        let n = reader.read(&mut buf).map_err(|e| {
            let _ = fs::remove_file(&part_path);
            SourceError::new(format!("读取壁纸数据流中断: {e}"))
        })?;
        if n == 0 {
            break;
        }
        written += n as u64;
        if written > MAX_WALLPAPER_DOWNLOAD_BYTES {
            let _ = fs::remove_file(&part_path);
            return Err(SourceError::new("壁纸下载流超过 256 MB 安全上限，已终止"));
        }
        file.write_all(&buf[..n]).map_err(|e| {
            let _ = fs::remove_file(&part_path);
            SourceError::new(format!("写入壁纸文件失败: {e}"))
        })?;
        on_progress(written, total_len);
    }

    file.flush().map_err(|e| {
        let _ = fs::remove_file(&part_path);
        SourceError::new(format!("刷盘壁纸文件失败: {e}"))
    })?;
    drop(file);

    if final_path.exists() {
        let _ = fs::remove_file(&final_path);
    }
    fs::rename(&part_path, &final_path).map_err(|e| {
        let _ = fs::remove_file(&part_path);
        SourceError::new(format!("保存已下载壁纸失败: {e}"))
    })?;

    // 最佳努力拉取封面缩略图（若视频或独立封面），失败不影响主壁纸入库
    let thumbnail_path = if item.thumbnail_url != item.download_url {
        download_thumbnail_best_effort(&item.thumbnail_url, &safe_stem, cache_dir)
    } else {
        None
    };

    Ok(DownloadedAsset {
        file_path: final_path,
        thumbnail_path,
        bytes_written: written,
    })
}

fn download_thumbnail_best_effort(
    thumb_url: &str,
    safe_stem: &str,
    cache_dir: &Path,
) -> Option<PathBuf> {
    let url = validate_public_http_url(thumb_url).ok()?;
    fs::create_dir_all(cache_dir).ok()?;
    let ext = infer_safe_extension(&url, "image");
    let dest = cache_dir.join(format!("thumb_{safe_stem}.{ext}"));
    let agent = build_http_agent(Duration::from_secs(15));
    let response = agent.get(&url).call().ok()?;
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_THUMBNAIL_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() {
        return None;
    }
    fs::write(&dest, &bytes).ok()?;
    Some(dest)
}

/// 清洗壁纸 ID 为安全的文件名（仅保留字母、数字、`-`、`_`，杜绝 `../` 路径穿越）。
pub fn sanitize_file_stem(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(64));
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
        if out.len() >= 64 {
            break;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "wallpaper".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 从 URL 中提取白名单媒体扩展名，兜底按壁纸类型返回 `.mp4` 或 `.jpg`。
pub fn infer_safe_extension(url: &str, kind: &str) -> &'static str {
    let path_part = url.split('?').next().unwrap_or(url);
    let ext = path_part
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "mp4" => "mp4",
        "m4v" => "m4v",
        "mov" => "mov",
        "webm" => "webm",
        "mkv" => "mkv",
        "png" => "png",
        "jpg" | "jpeg" => "jpg",
        "webp" => "webp",
        "bmp" => "bmp",
        _ if kind == "video" => "mp4",
        _ => "jpg",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_traversal_attempts_and_infers_safe_extensions() {
        assert_eq!(sanitize_file_stem("../../etc/passwd"), "etc_passwd");
        assert_eq!(sanitize_file_stem("src-wh::ab12cd"), "src-wh__ab12cd");
        assert_eq!(sanitize_file_stem("///"), "wallpaper");

        assert_eq!(
            infer_safe_extension("https://cdn.example.com/a/b.MP4?token=1", "video"),
            "mp4"
        );
        assert_eq!(
            infer_safe_extension("https://cdn.example.com/image.exe", "image"),
            "jpg"
        );
    }
}
