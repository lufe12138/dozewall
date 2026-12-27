//! `dozewall-sources`：高内聚、低耦合的动态壁纸源与流式下载引擎。
//!
//! 本模块完全独立于常驻后台 `dozewalld` 与桌面前端框架：
//! - 任何第三方公开壁纸网站或自建 JSON 清单均通过实现 [`WallpaperSourceProvider`] 接入；
//! - 单个壁纸源超时或损坏时严格局部隔离，绝不影响本地壁纸库及其他正常源；
//! - 所有网络下载均执行协议白名单校验、文件名防穿越清洗与 `.part` 原子落盘。

pub mod bing;
pub mod downloader;
pub mod json_feed;
pub mod wallhaven;

use std::fmt;
use std::time::Duration;

use dozewall_core::config::{WallpaperSourceConfig, WallpaperSourceKind};
use serde::{Deserialize, Serialize};

/// 单次动态源元数据请求的默认超时上限。
pub const DEFAULT_FEED_TIMEOUT: Duration = Duration::from_secs(10);

/// 单个 JSON 清单允许拉取的最大响应体字节数（防止恶意超大响应撑爆内存）。
pub const MAX_FEED_BODY_BYTES: u64 = 4 * 1024 * 1024;

/// 远端动态壁纸源中的单条壁纸元数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteWallpaperItem {
    pub id: String,
    pub source_id: String,
    pub source_name: String,
    pub title: String,
    /// `"video"` 或 `"image"`
    pub kind: String,
    /// 分类标签（如 `"nature"` | `"night"` | `"abstract"` | `"general"`）
    pub category: String,
    pub download_url: String,
    pub thumbnail_url: String,
    pub resolution: String,
    pub size_bytes: u64,
    pub fps_label: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub license: String,
}

/// 单个壁纸源的健康与拉取状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SourceHealth {
    Healthy { item_count: usize },
    Unreachable { reason: String },
}

/// 单个壁纸源拉取结果汇总。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFetchSummary {
    pub source_id: String,
    pub source_name: String,
    pub health: SourceHealth,
}

/// 跨多个已启用动态源的聚合拉取报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AggregatedCatalog {
    pub items: Vec<RemoteWallpaperItem>,
    pub summaries: Vec<SourceFetchSummary>,
}

/// 动态源协议与网络错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceError {
    pub message: String,
}

impl SourceError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for SourceError {}

/// 动态壁纸源提供方统一扩展接口（SOLID 开闭原则：新增任意站点适配器无需改动调度与 UI 层）。
pub trait WallpaperSourceProvider: Send + Sync {
    fn supports(&self, kind: WallpaperSourceKind) -> bool;

    fn fetch_items(
        &self,
        config: &WallpaperSourceConfig,
        query: Option<&str>,
    ) -> Result<Vec<RemoteWallpaperItem>, SourceError>;
}

/// 校验动态源或下载链接是否属于安全的公开 HTTP/HTTPS 地址（禁止 `file://` 等本地协议）。
pub fn validate_public_http_url(raw: &str) -> Result<String, SourceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SourceError::new("壁纸源地址不能为空"));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(SourceError::new("壁纸源地址包含非法空白或控制字符"));
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return Err(SourceError::new("仅允许 http:// 或 https:// 公开网络地址"));
    }
    let after_scheme = if lower.starts_with("https://") {
        &trimmed[8..]
    } else {
        &trimmed[7..]
    };
    let host = after_scheme.split('/').next().unwrap_or("");
    if host.is_empty() || host.starts_with('.') {
        return Err(SourceError::new("壁纸源地址缺少有效主机名"));
    }
    Ok(trimmed.to_string())
}

/// 构造共享超时的轻量 HTTP 客户端：
/// - 显式启用系统原生 TLS（Windows SChannel / macOS Security.framework）与系统内置根证书库，
///   避免 Windows 代理或系统证书链触发 `unable to find any user-specified roots`；
/// - 自动继承环境变量及 Windows 系统代理设置。
pub(crate) fn build_http_agent(timeout: Duration) -> ureq::Agent {
    let tls_config = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls_config)
        .proxy(ureq::Proxy::try_from_env())
        .timeout_global(Some(timeout))
        .user_agent(concat!("DozeWall/", env!("CARGO_PKG_VERSION")))
        .build();
    config.into()
}

/// 动态壁纸源注册中心：按协议分发拉取请求，并确保单源异常严格局部隔离。
pub struct SourceRegistry {
    providers: Vec<Box<dyn WallpaperSourceProvider>>,
}

impl Default for SourceRegistry {
    fn default() -> Self {
        Self::with_builtin_providers()
    }
}

impl SourceRegistry {
    /// 创建包含全部内置协议适配器（必应每日 4K + 通用公开 JSON 清单 + Wallhaven 公开接口）的注册中心。
    pub fn with_builtin_providers() -> Self {
        Self {
            providers: vec![
                Box::new(bing::BingUhdProvider::new(DEFAULT_FEED_TIMEOUT)),
                Box::new(json_feed::JsonFeedProvider::new(DEFAULT_FEED_TIMEOUT)),
                Box::new(wallhaven::WallhavenProvider::new(DEFAULT_FEED_TIMEOUT)),
            ],
        }
    }

    /// 供未来扩展模块注册新的社区壁纸站点适配器。
    pub fn register_provider(&mut self, provider: Box<dyn WallpaperSourceProvider>) {
        self.providers.push(provider);
    }

    /// 校验单个自定义源配置并试探性拉取首屏清单（用于“添加动态源”或“重试”按钮）。
    pub fn fetch_single(
        &self,
        config: &WallpaperSourceConfig,
        query: Option<&str>,
    ) -> Result<Vec<RemoteWallpaperItem>, SourceError> {
        let _ = validate_public_http_url(&config.url)?;
        let provider = self
            .providers
            .iter()
            .find(|p| p.supports(config.kind))
            .ok_or_else(|| SourceError::new(format!("未找到协议适配器: {:?}", config.kind)))?;
        provider.fetch_items(config, query)
    }

    /// 聚合拉取所有已启用的动态壁纸源；单源失败仅标记该源不可达，其余正常源照常展示。
    pub fn fetch_all_enabled(
        &self,
        sources: &[WallpaperSourceConfig],
        only_source_id: Option<&str>,
        query: Option<&str>,
    ) -> AggregatedCatalog {
        let mut items = Vec::new();
        let mut summaries = Vec::new();

        for src in sources {
            if !src.enabled {
                continue;
            }
            if let Some(target_id) = only_source_id
                && src.id != target_id
            {
                continue;
            }
            match self.fetch_single(src, query) {
                Ok(mut fetched) => {
                    let count = fetched.len();
                    items.append(&mut fetched);
                    summaries.push(SourceFetchSummary {
                        source_id: src.id.clone(),
                        source_name: src.name.clone(),
                        health: SourceHealth::Healthy { item_count: count },
                    });
                }
                Err(err) => {
                    summaries.push(SourceFetchSummary {
                        source_id: src.id.clone(),
                        source_name: src.name.clone(),
                        health: SourceHealth::Unreachable {
                            reason: err.message,
                        },
                    });
                }
            }
        }

        AggregatedCatalog { items, summaries }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_only_safe_http_or_https_urls() {
        assert!(validate_public_http_url("https://feeds.dozewall.app/curated.json").is_ok());
        assert!(validate_public_http_url("http://192.168.1.20:8080/feed.json").is_ok());
        assert!(validate_public_http_url("file:///etc/passwd").is_err());
        assert!(validate_public_http_url("javascript:alert(1)").is_err());
        assert!(validate_public_http_url("https://").is_err());
        assert!(validate_public_http_url("https://bad host.com/a.json").is_err());
    }

    #[test]
    fn http_agent_uses_native_tls_provider() {
        let agent = build_http_agent(DEFAULT_FEED_TIMEOUT);
        assert_eq!(
            agent.config().tls_config().provider(),
            ureq::tls::TlsProvider::NativeTls
        );
        assert!(matches!(
            agent.config().tls_config().root_certs(),
            ureq::tls::RootCerts::PlatformVerifier
        ));
    }
}
