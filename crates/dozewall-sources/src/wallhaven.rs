//! Wallhaven 公开检索接口适配器（无需登录即可拉取 SFW 16:9 高清桌面壁纸）。

use std::io::Read;
use std::time::Duration;

use dozewall_core::config::{WallpaperSourceConfig, WallpaperSourceKind};
use serde::Deserialize;

use crate::{
    MAX_FEED_BODY_BYTES, RemoteWallpaperItem, SourceError, WallpaperSourceProvider,
    build_http_agent, validate_public_http_url,
};

#[derive(Debug, Deserialize)]
struct WallhavenResponse {
    data: Vec<WallhavenEntry>,
}

#[derive(Debug, Deserialize)]
struct WallhavenEntry {
    id: String,
    path: String,
    #[serde(default)]
    resolution: String,
    #[serde(default)]
    file_size: u64,
    #[serde(default)]
    category: String,
    thumbs: WallhavenThumbs,
}

#[derive(Debug, Deserialize)]
struct WallhavenThumbs {
    large: String,
    #[serde(default)]
    original: String,
}

pub struct WallhavenProvider {
    timeout: Duration,
}

impl WallhavenProvider {
    pub fn new(timeout: Duration) -> Self {
        Self { timeout }
    }

    pub fn parse_response_json(
        raw_json: &str,
        config: &WallpaperSourceConfig,
    ) -> Result<Vec<RemoteWallpaperItem>, SourceError> {
        let parsed: WallhavenResponse = serde_json::from_str(raw_json)
            .map_err(|e| SourceError::new(format!("解析 Wallhaven 接口返回失败: {e}")))?;

        let mut items = Vec::with_capacity(parsed.data.len());
        for entry in parsed.data {
            let Ok(download_url) = validate_public_http_url(&entry.path) else {
                continue;
            };
            let thumb = validate_public_http_url(&entry.thumbs.large)
                .or_else(|_| validate_public_http_url(&entry.thumbs.original))
                .unwrap_or_else(|_| download_url.clone());

            let res_label = if entry.resolution.is_empty() {
                "4K".to_string()
            } else {
                entry.resolution.replace('x', "×")
            };

            items.push(RemoteWallpaperItem {
                id: format!("{}::{}", config.id, entry.id),
                source_id: config.id.clone(),
                source_name: config.name.clone(),
                title: format!("Wallhaven #{}", entry.id.to_ascii_uppercase()),
                kind: "image".to_string(),
                category: map_wallhaven_category(&entry.category),
                download_url,
                thumbnail_url: thumb,
                resolution: res_label,
                size_bytes: entry.file_size,
                fps_label: "静态高清".to_string(),
                author: "Wallhaven".to_string(),
                license: "Wallhaven Public".to_string(),
            });
        }
        Ok(items)
    }
}

impl WallpaperSourceProvider for WallhavenProvider {
    fn supports(&self, kind: WallpaperSourceKind) -> bool {
        kind == WallpaperSourceKind::Wallhaven
    }

    fn fetch_items(
        &self,
        config: &WallpaperSourceConfig,
        query: Option<&str>,
    ) -> Result<Vec<RemoteWallpaperItem>, SourceError> {
        let mut url = validate_public_http_url(&config.url)?;
        if let Some(q) = query.map(str::trim).filter(|q| !q.is_empty()) {
            let sep = if url.contains('?') { '&' } else { '?' };
            url.push(sep);
            url.push_str("q=");
            url.push_str(&percent_encode_query(q));
        }

        let agent = build_http_agent(self.timeout);
        let response = agent
            .get(&url)
            .call()
            .map_err(|e| SourceError::new(format!("连接 Wallhaven 失败: {e}")))?;

        let mut body = String::new();
        response
            .into_body()
            .into_reader()
            .take(MAX_FEED_BODY_BYTES)
            .read_to_string(&mut body)
            .map_err(|e| SourceError::new(format!("读取 Wallhaven 响应失败: {e}")))?;

        Self::parse_response_json(&body, config)
    }
}

fn map_wallhaven_category(cat: &str) -> String {
    match cat.trim().to_ascii_lowercase().as_str() {
        "anime" => "abstract".to_string(),
        "people" => "night".to_string(),
        _ => "nature".to_string(),
    }
}

fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            b' ' => out.push('+'),
            other => {
                out.push_str(&format!("%{other:02X}"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wallhaven_search_payload() {
        let raw = r#"{
            "data": [
                {
                    "id": "ab12cd",
                    "path": "https://w.wallhaven.cc/full/ab/wallhaven-ab12cd.jpg",
                    "resolution": "3840x2160",
                    "file_size": 2450120,
                    "category": "general",
                    "thumbs": {
                        "large": "https://th.wallhaven.cc/lg/ab/ab12cd.jpg",
                        "original": "https://th.wallhaven.cc/orig/ab/ab12cd.jpg"
                    }
                }
            ]
        }"#;
        let cfg = WallpaperSourceConfig {
            id: "src-wh".to_string(),
            name: "Wallhaven".to_string(),
            kind: WallpaperSourceKind::Wallhaven,
            url: "https://wallhaven.cc/api/v1/search".to_string(),
            enabled: true,
            builtin: true,
        };
        let list = WallhavenProvider::parse_response_json(raw, &cfg).expect("parse");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].resolution, "3840×2160");
        assert_eq!(list[0].kind, "image");
    }
}
