//! 微软必应每日 4K 超清官方壁纸接口适配器（免 API Key、国内直连高速、官方长期稳定）。

use std::io::Read;
use std::time::Duration;

use dozewall_core::config::{WallpaperSourceConfig, WallpaperSourceKind};
use serde::Deserialize;

use crate::{
    MAX_FEED_BODY_BYTES, RemoteWallpaperItem, SourceError, WallpaperSourceProvider,
    build_http_agent, validate_public_http_url,
};

const BING_ORIGIN: &str = "https://cn.bing.com";

#[derive(Debug, Deserialize)]
struct BingArchiveResponse {
    #[serde(default)]
    images: Vec<BingArchiveEntry>,
}

#[derive(Debug, Deserialize)]
struct BingArchiveEntry {
    #[serde(default)]
    startdate: String,
    #[serde(default)]
    urlbase: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    copyright: String,
}

pub struct BingUhdProvider {
    timeout: Duration,
}

impl BingUhdProvider {
    pub fn new(timeout: Duration) -> Self {
        Self { timeout }
    }

    pub fn parse_response_json(
        raw_json: &str,
        config: &WallpaperSourceConfig,
        query: Option<&str>,
    ) -> Result<Vec<RemoteWallpaperItem>, SourceError> {
        let parsed: BingArchiveResponse = serde_json::from_str(raw_json)
            .map_err(|e| SourceError::new(format!("解析必应壁纸接口返回失败: {e}")))?;

        let origin = extract_origin(&config.url).unwrap_or(BING_ORIGIN);
        let q_lower = query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_ascii_lowercase);

        let mut items = Vec::with_capacity(parsed.images.len());
        for (idx, entry) in parsed.images.into_iter().enumerate() {
            let download_url = if !entry.urlbase.is_empty() {
                format!("{origin}{}_UHD.jpg", entry.urlbase)
            } else if !entry.url.is_empty() {
                if entry.url.starts_with("http") {
                    entry.url.clone()
                } else {
                    format!("{origin}{}", entry.url)
                }
            } else {
                continue;
            };
            let Ok(download_url) = validate_public_http_url(&download_url) else {
                continue;
            };

            let thumb_url = if !entry.urlbase.is_empty() {
                let candidate = format!("{origin}{}_800x480.jpg", entry.urlbase);
                validate_public_http_url(&candidate).unwrap_or_else(|_| download_url.clone())
            } else {
                download_url.clone()
            };

            let title = if !entry.title.trim().is_empty() {
                entry.title.trim().to_string()
            } else {
                entry
                    .copyright
                    .split('(')
                    .next()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("必应每日 4K 壁纸")
                    .to_string()
            };

            if let Some(ref q) = q_lower
                && !title.to_ascii_lowercase().contains(q)
                && !entry.copyright.to_ascii_lowercase().contains(q)
            {
                continue;
            }

            let date_tag = if entry.startdate.is_empty() {
                format!("day-{idx}")
            } else {
                entry.startdate.clone()
            };

            items.push(RemoteWallpaperItem {
                id: format!("{}::{}", config.id, date_tag),
                source_id: config.id.clone(),
                source_name: config.name.clone(),
                title: title.clone(),
                kind: "image".to_string(),
                category: classify_bing_theme(&title, &entry.copyright),
                download_url,
                thumbnail_url: thumb_url,
                resolution: "4K UHD".to_string(),
                size_bytes: 0,
                fps_label: "必应每日 4K".to_string(),
                author: extract_bing_author(&entry.copyright),
                license: "Bing Daily Wallpaper".to_string(),
            });
        }
        Ok(items)
    }
}

impl WallpaperSourceProvider for BingUhdProvider {
    fn supports(&self, kind: WallpaperSourceKind) -> bool {
        kind == WallpaperSourceKind::BingUhd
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
            .map_err(|e| SourceError::new(format!("连接必应官方接口失败: {e}")))?;

        let mut body = String::new();
        response
            .into_body()
            .into_reader()
            .take(MAX_FEED_BODY_BYTES)
            .read_to_string(&mut body)
            .map_err(|e| SourceError::new(format!("读取必应壁纸响应失败: {e}")))?;

        Self::parse_response_json(&body, config, query)
    }
}

fn extract_origin(url: &str) -> Option<&str> {
    let scheme_end = url.find("://")?;
    let rest = &url[scheme_end + 3..];
    match rest.find('/') {
        Some(slash) => Some(&url[..scheme_end + 3 + slash]),
        None => Some(url),
    }
}

fn extract_bing_author(copyright: &str) -> String {
    if let Some(start) = copyright.rfind('(') {
        let inner = copyright[start + 1..].trim_end_matches(')').trim();
        if !inner.is_empty() {
            return inner.to_string();
        }
    }
    "Bing".to_string()
}

fn classify_bing_theme(title: &str, copyright: &str) -> String {
    let combined = format!("{title} {copyright}").to_ascii_lowercase();
    if combined.contains("夜")
        || combined.contains("城")
        || combined.contains("灯")
        || combined.contains("night")
        || combined.contains("city")
    {
        "night".to_string()
    } else if combined.contains("极光")
        || combined.contains("星")
        || combined.contains("建筑")
        || combined.contains("aurora")
        || combined.contains("space")
    {
        "abstract".to_string()
    } else {
        "nature".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bing_uhd_archive_response() {
        let raw = r#"{
            "images": [
                {
                    "startdate": "20261226",
                    "urlbase": "/th?id=OHR.GreenlandAurora_ZH-CN4310467098",
                    "url": "/th?id=OHR.GreenlandAurora_ZH-CN4310467098_1920x1080.jpg",
                    "title": "冰山诞生的地方",
                    "copyright": "北极光，伊卢利萨特上空，格陵兰岛 (© nevereverro/Getty Images)"
                }
            ]
        }"#;
        let cfg = WallpaperSourceConfig {
            id: "src-bing-uhd".to_string(),
            name: "必应每日 4K 精选".to_string(),
            kind: WallpaperSourceKind::BingUhd,
            url: "https://cn.bing.com/HPImageArchive.aspx?format=js&idx=0&n=8&uhd=1&mkt=zh-CN"
                .to_string(),
            enabled: true,
            builtin: true,
        };
        let items = BingUhdProvider::parse_response_json(raw, &cfg, None).expect("parse bing");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "冰山诞生的地方");
        assert_eq!(
            items[0].download_url,
            "https://cn.bing.com/th?id=OHR.GreenlandAurora_ZH-CN4310467098_UHD.jpg"
        );
        assert_eq!(
            items[0].thumbnail_url,
            "https://cn.bing.com/th?id=OHR.GreenlandAurora_ZH-CN4310467098_800x480.jpg"
        );
        assert_eq!(items[0].category, "abstract");

        let filtered =
            BingUhdProvider::parse_response_json(raw, &cfg, Some("格陵兰")).expect("filter");
        assert_eq!(filtered.len(), 1);
        let empty =
            BingUhdProvider::parse_response_json(raw, &cfg, Some("不存在的词")).expect("empty");
        assert!(empty.is_empty());
    }
}
