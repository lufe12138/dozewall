//! 通用公开 JSON 清单适配器（支持任意个人站点、GitHub Pages、对象存储或私有 NAS 托管壁纸清单）。
//!
//! 支持两种标准格式：
//! 1. 带版本信封：`{ "version": 1, "items": [ ... ] }`
//! 2. 极简数组直出：`[ { "id": "...", "title": "...", "url": "..." }, ... ]`

use std::io::Read;
use std::time::Duration;

use dozewall_core::config::{WallpaperSourceConfig, WallpaperSourceKind};
use serde::Deserialize;

use crate::{
    MAX_FEED_BODY_BYTES, RemoteWallpaperItem, SourceError, WallpaperSourceProvider,
    build_http_agent, validate_public_http_url,
};

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum JsonFeedDocument {
    Envelope {
        #[allow(dead_code)]
        #[serde(default)]
        version: u32,
        items: Vec<RawFeedEntry>,
    },
    BareArray(Vec<RawFeedEntry>),
}

#[derive(Debug, Deserialize)]
struct RawFeedEntry {
    id: String,
    title: String,
    #[serde(default = "default_kind")]
    kind: String,
    url: String,
    #[serde(default)]
    thumbnail_url: Option<String>,
    #[serde(default)]
    resolution: Option<String>,
    #[serde(default)]
    size_bytes: Option<u64>,
    #[serde(default)]
    fps: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    license: Option<String>,
}

fn default_kind() -> String {
    "image".to_string()
}

pub struct JsonFeedProvider {
    timeout: Duration,
}

impl JsonFeedProvider {
    pub fn new(timeout: Duration) -> Self {
        Self { timeout }
    }

    pub fn parse_feed_json(
        raw_json: &str,
        config: &WallpaperSourceConfig,
        query: Option<&str>,
    ) -> Result<Vec<RemoteWallpaperItem>, SourceError> {
        let doc: JsonFeedDocument = serde_json::from_str(raw_json)
            .map_err(|e| SourceError::new(format!("JSON 壁纸清单格式错误: {e}")))?;

        let entries = match doc {
            JsonFeedDocument::Envelope { items, .. } => items,
            JsonFeedDocument::BareArray(items) => items,
        };

        let query_lower = query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_ascii_lowercase);

        let mut out = Vec::with_capacity(entries.len());
        for entry in entries {
            let Ok(download_url) = validate_public_http_url(&entry.url) else {
                continue;
            };
            let thumb = entry
                .thumbnail_url
                .as_deref()
                .and_then(|u| validate_public_http_url(u).ok())
                .unwrap_or_else(|| download_url.clone());

            let kind = if entry.kind.eq_ignore_ascii_case("video")
                || looks_like_video_url(&download_url)
            {
                "video".to_string()
            } else {
                "image".to_string()
            };

            if let Some(ref q) = query_lower
                && !entry.title.to_ascii_lowercase().contains(q)
                && !entry
                    .category
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .contains(q)
            {
                continue;
            }

            let resolution = entry
                .resolution
                .filter(|r| !r.trim().is_empty())
                .unwrap_or_else(|| "4K".to_string());
            let fps_label = entry.fps.filter(|f| !f.trim().is_empty()).unwrap_or_else(|| {
                if kind == "video" {
                    "60 FPS".to_string()
                } else {
                    "静态高清".to_string()
                }
            });

            out.push(RemoteWallpaperItem {
                id: format!("{}::{}", config.id, entry.id.trim()),
                source_id: config.id.clone(),
                source_name: config.name.clone(),
                title: entry.title.trim().to_string(),
                kind,
                category: normalize_category(entry.category.as_deref()),
                download_url,
                thumbnail_url: thumb,
                resolution,
                size_bytes: entry.size_bytes.unwrap_or(0),
                fps_label,
                author: entry.author.unwrap_or_default(),
                license: entry.license.unwrap_or_default(),
            });
        }

        Ok(out)
    }
}

impl WallpaperSourceProvider for JsonFeedProvider {
    fn supports(&self, kind: WallpaperSourceKind) -> bool {
        kind == WallpaperSourceKind::JsonFeed
    }

    fn fetch_items(
        &self,
        config: &WallpaperSourceConfig,
        query: Option<&str>,
    ) -> Result<Vec<RemoteWallpaperItem>, SourceError> {
        let url = validate_public_http_url(&config.url)?;
        let agent = build_http_agent(self.timeout);
        let response = agent
            .get(&url)
            .call()
            .map_err(|e| SourceError::new(format!("拉取动态源失败: {e}")))?;

        let mut body = String::new();
        response
            .into_body()
            .into_reader()
            .take(MAX_FEED_BODY_BYTES)
            .read_to_string(&mut body)
            .map_err(|e| SourceError::new(format!("读取动态源响应失败: {e}")))?;

        Self::parse_feed_json(&body, config, query)
    }
}

fn looks_like_video_url(url: &str) -> bool {
    let path_only = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    path_only.ends_with(".mp4")
        || path_only.ends_with(".webm")
        || path_only.ends_with(".mov")
        || path_only.ends_with(".m4v")
}

fn normalize_category(raw: Option<&str>) -> String {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("nature") | Some("landscape") | Some("自然") => "nature".to_string(),
        Some("night") | Some("city") | Some("夜景") => "night".to_string(),
        Some("abstract") | Some("space") | Some("minimal") | Some("极简") => {
            "abstract".to_string()
        }
        _ => "nature".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_cfg() -> WallpaperSourceConfig {
        WallpaperSourceConfig {
            id: "src-custom".to_string(),
            name: "测试 JSON 源".to_string(),
            kind: WallpaperSourceKind::JsonFeed,
            url: "https://example.com/feed.json".to_string(),
            enabled: true,
            builtin: false,
        }
    }

    #[test]
    fn parses_enveloped_json_feed_and_skips_unsafe_entries() {
        let json = r#"{
            "version": 1,
            "items": [
                {
                    "id": "aurora-1",
                    "title": "极光峡湾",
                    "kind": "video",
                    "url": "https://cdn.example.com/aurora.mp4",
                    "thumbnail_url": "https://cdn.example.com/aurora.webp",
                    "resolution": "3840x2160",
                    "size_bytes": 14200000,
                    "fps": "60 FPS",
                    "category": "nature"
                },
                {
                    "id": "bad-local",
                    "title": "非法路径",
                    "url": "file:///C:/Windows/System32/calc.exe"
                }
            ]
        }"#;

        let items = JsonFeedProvider::parse_feed_json(json, &sample_cfg(), None).expect("parse");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "src-custom::aurora-1");
        assert_eq!(items[0].kind, "video");
        assert_eq!(items[0].resolution, "3840x2160");
    }

    #[test]
    fn parses_bare_array_feed_and_filters_by_query() {
        let json = r#"[
            { "id": "a", "title": "Tokyo Night", "url": "https://cdn.example.com/tokyo.mp4", "category": "night" },
            { "id": "b", "title": "Blue Coast", "url": "https://cdn.example.com/coast.jpg", "category": "nature" }
        ]"#;
        let items =
            JsonFeedProvider::parse_feed_json(json, &sample_cfg(), Some("tokyo")).expect("parse");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Tokyo Night");
        assert_eq!(items[0].kind, "video");
    }
}
