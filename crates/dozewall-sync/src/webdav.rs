//! WebDAV 协议传输层（参考 `kitty-tools` 的实践，兼容坚果云、Alist、Nextcloud、群晖/威联通 NAS）。
//!
//! 安全与可靠性约定：
//! - 密码不进 `Debug`/`Display` 与错误文本；
//! - 每次请求预先携带 `Authorization: Basic`（减少按次限流服务器的 401 往返次数）；
//! - 禁用自动 HTTP 重定向（避免 `PUT` 凭据和壁纸内容被跳往非预期主机，遇到 3xx 提示用户核对末尾 `/`）；
//! - 使用系统原生 TLS 证书库与系统代理，支持自建 NAS 安装自签名根证书后直接信任。

use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use sha2::{Digest, Sha256};
use ureq::SendBody;

use crate::SyncError;
use crate::bundle::{constant_time_eq, encode_hex_lower};

/// WebDAV 服务器连接账号（敏感密码自动脱敏，绝不打印到日志）。
#[derive(Clone)]
pub struct WebDavAccount {
    /// 标准化后的目录基地址（严格以 `/` 结尾）。
    pub base_url: String,
    pub username: String,
    pub password: String,
}

impl fmt::Debug for WebDavAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebDavAccount")
            .field("base_url", &self.base_url)
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

impl WebDavAccount {
    pub fn new(raw_url: &str, username: &str, password: &str) -> Result<Self, SyncError> {
        let base_url = normalize_webdav_folder_url(raw_url)?;
        let user = username.trim().to_string();
        if user.is_empty() {
            return Err(SyncError::new("请填写 WebDAV 用户名"));
        }
        if password.is_empty() {
            return Err(SyncError::new("请填写 WebDAV 密码（坚果云等网盘需填写应用专用密码）"));
        }
        Ok(Self {
            base_url,
            username: user,
            password: password.to_string(),
        })
    }

    fn basic_auth_header(&self) -> String {
        let raw = format!("{}:{}", self.username, self.password);
        format!("Basic {}", BASE64_STANDARD.encode(raw.as_bytes()))
    }

    pub fn resolve_url(&self, rel_path: &str) -> String {
        let trimmed = rel_path.trim_start_matches('/');
        let raw = if trimmed.is_empty() {
            self.base_url.clone()
        } else {
            format!("{}{trimmed}", self.base_url)
        };
        percent_encode_non_ascii_url(&raw)
    }
}

/// 将 URL 中的非 ASCII 字节（例如中文 WebDAV 文件夹名）转为百分号编码，保留已有 ASCII 与 `%XX`。
fn percent_encode_non_ascii_url(url: &str) -> String {
    if url.is_ascii() {
        return url.to_string();
    }
    let mut out = String::with_capacity(url.len() + 16);
    for &b in url.as_bytes() {
        if b.is_ascii() {
            out.push(b as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

/// 将底层网络/TLS 传输异常翻译为可读中文，同时保留原始错误细节以便准确排障。
fn format_transport_error(context: &str, err: &ureq::Error) -> SyncError {
    let reason = match err {
        ureq::Error::Timeout(_) => format!("请求超时，请检查网络、代理或服务器是否可达（{err}）"),
        ureq::Error::HostNotFound => {
            format!("无法解析服务器域名，请检查 WebDAV 地址拼写或网络连接（{err}）")
        }
        ureq::Error::ConnectionFailed => {
            format!("无法连接到服务器，请确认地址、端口及服务已开启（{err}）")
        }
        ureq::Error::Tls(_) => format!("HTTPS 证书校验失败（{err}）"),
        ureq::Error::BadUri(_) => format!("WebDAV 地址格式无效（{err}）"),
        _ => err.to_string(),
    };
    SyncError::new(format!("{context}：{reason}"))
}

/// 校验并规范化 WebDAV 文件夹地址（允许 `https://` 与局域网 `http://` NAS，自动补齐末尾 `/`）。
pub fn normalize_webdav_folder_url(raw: &str) -> Result<String, SyncError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SyncError::new("请填写 WebDAV 服务器文件夹地址"));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(SyncError::new("WebDAV 地址包含非法空白或控制字符"));
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return Err(SyncError::new(
            "WebDAV 地址必须以 https:// 或 http://（局域网 NAS）开头",
        ));
    }
    let after_scheme = if lower.starts_with("https://") {
        &trimmed[8..]
    } else {
        &trimmed[7..]
    };
    let host = after_scheme.split('/').next().unwrap_or("");
    if host.is_empty() || host.starts_with('.') {
        return Err(SyncError::new("WebDAV 地址缺少有效服务器主机名"));
    }
    if trimmed.ends_with('/') {
        Ok(trimmed.to_string())
    } else {
        Ok(format!("{trimmed}/"))
    }
}

/// 将 WebDAV HTTP 状态码翻译为用户一眼看懂的中文提示（借鉴 `kitty-tools` 分类）。
pub fn map_webdav_status_error(status: u16, context: &str) -> SyncError {
    let detail = match status {
        401 => "用户名或密码不对（坚果云、Nextcloud 等网盘需在网页端单独生成第三方应用专用密码）"
            .to_string(),
        403 => "服务器拒绝读写该文件夹，请检查账号权限或目录是否只读".to_string(),
        404 => "服务器上不存在该同步文件夹，请检查路径拼写或先在网盘根目录创建 DozeWall 目录"
            .to_string(),
        405 => "服务器不允许该 WebDAV 操作，请确认填写的是 WebDAV 地址而非普通网页链接".to_string(),
        409 => "父级目录尚未创建（HTTP 409），请先在网盘中创建对应上级文件夹".to_string(),
        412 => "云端文件已被其他设备更新，请重新同步".to_string(),
        429 | 503 => "网盘请求过于频繁或限流（HTTP 429/503），请稍后再试".to_string(),
        507 => "WebDAV 网盘剩余空间不足（HTTP 507）".to_string(),
        300..=399 => format!("服务器返回跳转（HTTP {status}），请检查 WebDAV 文件夹地址是否完整或末尾带 /"),
        _ => format!("服务器返回异常状态码（HTTP {status}）"),
    };
    SyncError::new(format!("{context}：{detail}"))
}

/// 轻量 WebDAV 客户端（短请求 30s 超时，文件流式上传/下载 180s 超时）。
pub struct WebDavClient {
    account: WebDavAccount,
    meta_agent: ureq::Agent,
    transfer_agent: ureq::Agent,
}

impl WebDavClient {
    pub fn new(account: WebDavAccount) -> Self {
        Self {
            account,
            meta_agent: build_webdav_agent(Duration::from_secs(30)),
            transfer_agent: build_webdav_agent(Duration::from_secs(180)),
        }
    }

    /// 测试 WebDAV 凭据和目录连通性；若目标子目录尚未创建则自动尝试 `MKCOL` 创建。
    pub fn test_connection(&self) -> Result<(), SyncError> {
        let auth = self.account.basic_auth_header();
        let target_url = self.account.resolve_url("");
        let propfind_body =
            r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/></d:prop></d:propfind>"#;
        let req = ureq::http::Request::builder()
            .method("PROPFIND")
            .uri(&target_url)
            .header("Authorization", &auth)
            .header("Depth", "0")
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(propfind_body)
            .map_err(|e| SyncError::new(format!("构造 WebDAV 请求失败: {e}")))?;

        let resp = self
            .meta_agent
            .run(req)
            .map_err(|e| format_transport_error("连接 WebDAV 服务器失败", &e))?;
        let status = resp.status().as_u16();
        match status {
            200..=299 => Ok(()),
            404 => {
                // 目标目录尚未建立，严格尝试创建该同步目录（不把 405/301 误判为成功）
                self.create_collection_strict("")?;
                Ok(())
            }
            300..=399 => {
                let location = resp
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(loc) = location {
                    Err(SyncError::new(format!(
                        "WebDAV 连接验证失败：服务器返回跳转（HTTP {status} -> {loc}），请核对并填写跳转后的完整地址"
                    )))
                } else {
                    Err(map_webdav_status_error(status, "WebDAV 连接验证失败"))
                }
            }
            other => Err(map_webdav_status_error(other, "WebDAV 连接验证失败")),
        }
    }

    /// 严格新建目录（仅 2xx 视为成功，避免把非 WebDAV 站点的 405 误判为“目录已存在”）。
    fn create_collection_strict(&self, rel_dir: &str) -> Result<(), SyncError> {
        let mut url = self.account.resolve_url(rel_dir);
        if !url.ends_with('/') {
            url.push('/');
        }
        let req = ureq::http::Request::builder()
            .method("MKCOL")
            .uri(&url)
            .header("Authorization", self.account.basic_auth_header())
            .body(())
            .map_err(|e| SyncError::new(format!("构造创建目录请求失败: {e}")))?;

        let resp = self
            .meta_agent
            .run(req)
            .map_err(|e| format_transport_error("创建 WebDAV 目录失败", &e))?;
        let status = resp.status().as_u16();
        match status {
            200..=299 => Ok(()),
            other => Err(map_webdav_status_error(other, "创建云端同步目录失败")),
        }
    }

    /// 确保目标集合目录存在（`MKCOL`，已存在返回 405/301 时视为成功）。
    pub fn ensure_collection(&self, rel_dir: &str) -> Result<(), SyncError> {
        let mut url = self.account.resolve_url(rel_dir);
        if !url.ends_with('/') {
            url.push('/');
        }
        let req = ureq::http::Request::builder()
            .method("MKCOL")
            .uri(&url)
            .header("Authorization", self.account.basic_auth_header())
            .body(())
            .map_err(|e| SyncError::new(format!("构造创建目录请求失败: {e}")))?;

        let resp = self
            .meta_agent
            .run(req)
            .map_err(|e| format_transport_error("创建 WebDAV 目录失败", &e))?;
        let status = resp.status().as_u16();
        match status {
            200..=299 | 405 | 301 => Ok(()),
            other => Err(map_webdav_status_error(other, "创建云端同步目录失败")),
        }
    }

    /// 判断远端文件是否已存在（用于按内容指纹去重跳过重复上传）。
    pub fn exists(&self, rel_path: &str) -> Result<bool, SyncError> {
        let url = self.account.resolve_url(rel_path);
        let req = ureq::http::Request::builder()
            .method("HEAD")
            .uri(&url)
            .header("Authorization", self.account.basic_auth_header())
            .body(())
            .map_err(|e| SyncError::new(format!("构造 HEAD 请求失败: {e}")))?;

        let resp = self
            .meta_agent
            .run(req)
            .map_err(|e| format_transport_error("检查云端文件状态失败", &e))?;
        let status = resp.status().as_u16();
        match status {
            200..=299 => Ok(true),
            404 => Ok(false),
            other => Err(map_webdav_status_error(other, "检查云端文件存在性失败")),
        }
    }

    /// 读取远端小文件（如同步清单 JSON）；不存在（404）返回 `Ok(None)`。
    pub fn get_bytes(&self, rel_path: &str, max_bytes: u64) -> Result<Option<Vec<u8>>, SyncError> {
        let url = self.account.resolve_url(rel_path);
        let req = ureq::http::Request::builder()
            .method("GET")
            .uri(&url)
            .header("Authorization", self.account.basic_auth_header())
            .body(())
            .map_err(|e| SyncError::new(format!("构造读取请求失败: {e}")))?;

        let resp = self
            .meta_agent
            .run(req)
            .map_err(|e| format_transport_error("读取云端同步清单失败", &e))?;
        let status = resp.status().as_u16();
        match status {
            200..=299 => {
                let mut out = Vec::new();
                resp.into_body()
                    .into_reader()
                    .take(max_bytes + 1)
                    .read_to_end(&mut out)
                    .map_err(|e| SyncError::new(format!("读取云端响应内容失败: {e}")))?;
                if out.len() as u64 > max_bytes {
                    return Err(SyncError::new("云端同步清单超出体积上限"));
                }
                Ok(Some(out))
            }
            404 => Ok(None),
            other => Err(map_webdav_status_error(other, "读取云端数据失败")),
        }
    }

    /// 上传字节数组到远端指定路径（用于写入同步清单 JSON）。
    pub fn put_bytes(
        &self,
        rel_path: &str,
        data: &[u8],
        content_type: &str,
    ) -> Result<(), SyncError> {
        let url = self.account.resolve_url(rel_path);
        let req = ureq::http::Request::builder()
            .method("PUT")
            .uri(&url)
            .header("Authorization", self.account.basic_auth_header())
            .header("Content-Type", content_type)
            .body(data)
            .map_err(|e| SyncError::new(format!("构造上传请求失败: {e}")))?;

        let resp = self
            .meta_agent
            .run(req)
            .map_err(|e| format_transport_error("上传云端同步清单失败", &e))?;
        let status = resp.status().as_u16();
        match status {
            200..=299 => Ok(()),
            other => Err(map_webdav_status_error(other, "写入云端同步清单失败")),
        }
    }

    /// 流式上传本地大体积壁纸文件到 WebDAV（不一次性读入内存，保持低占用）。
    pub fn upload_file_stream(
        &self,
        rel_path: &str,
        local_path: &Path,
        content_type: &str,
    ) -> Result<u64, SyncError> {
        let file = File::open(local_path)
            .map_err(|e| SyncError::new(format!("打开待上传壁纸失败 ({}): {e}", local_path.display())))?;
        let len = file
            .metadata()
            .map_err(|e| SyncError::new(format!("读取壁纸体积失败: {e}")))?
            .len();

        let url = self.account.resolve_url(rel_path);
        let req = ureq::http::Request::builder()
            .method("PUT")
            .uri(&url)
            .header("Authorization", self.account.basic_auth_header())
            .header("Content-Type", content_type)
            .header("Content-Length", len.to_string())
            .body(SendBody::from_owned_reader(file))
            .map_err(|e| SyncError::new(format!("构造流式上传请求失败: {e}")))?;

        let resp = self
            .transfer_agent
            .run(req)
            .map_err(|e| format_transport_error("上传壁纸到 WebDAV 失败", &e))?;
        let status = resp.status().as_u16();
        match status {
            200..=299 => Ok(len),
            other => Err(map_webdav_status_error(other, "上传壁纸文件失败")),
        }
    }

    /// 流式下载云端壁纸文件到 `.part` 临时文件并核对 SHA-256 指纹后原子落盘。
    pub fn download_file_verified(
        &self,
        rel_path: &str,
        dest_path: &Path,
        expected_sha256: &str,
        max_bytes: u64,
    ) -> Result<u64, SyncError> {
        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| SyncError::new(format!("创建壁纸存储目录失败: {e}")))?;
        }

        let url = self.account.resolve_url(rel_path);
        let req = ureq::http::Request::builder()
            .method("GET")
            .uri(&url)
            .header("Authorization", self.account.basic_auth_header())
            .body(())
            .map_err(|e| SyncError::new(format!("构造下载请求失败: {e}")))?;

        let resp = self
            .transfer_agent
            .run(req)
            .map_err(|e| format_transport_error("从 WebDAV 下载壁纸失败", &e))?;
        let status = resp.status().as_u16();
        if !(200..=299).contains(&status) {
            return Err(map_webdav_status_error(status, "下载云端壁纸失败"));
        }

        let part_path = dest_path.with_extension("part");
        let mut out = File::create(&part_path)
            .map_err(|e| SyncError::new(format!("创建下载临时文件失败: {e}")))?;
        let mut reader = resp.into_body().into_reader();
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 32 * 1024];
        let mut written = 0u64;

        loop {
            let n = reader.read(&mut buf).map_err(|e| {
                let _ = fs::remove_file(&part_path);
                SyncError::new(format!("读取云端壁纸数据流失败: {e}"))
            })?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if max_bytes > 0 && written > max_bytes {
                let _ = fs::remove_file(&part_path);
                return Err(SyncError::new("云端壁纸超过单文件体积上限，已中止下载"));
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n]).map_err(|e| {
                let _ = fs::remove_file(&part_path);
                SyncError::new(format!("写入壁纸文件失败: {e}"))
            })?;
        }
        out.flush().map_err(|e| {
            let _ = fs::remove_file(&part_path);
            SyncError::new(format!("刷盘壁纸文件失败: {e}"))
        })?;
        drop(out);

        let actual_sha = encode_hex_lower(&hasher.finalize());
        if !expected_sha256.is_empty()
            && !constant_time_eq(
                actual_sha.as_bytes(),
                expected_sha256.to_ascii_lowercase().as_bytes(),
            )
        {
            let _ = fs::remove_file(&part_path);
            return Err(SyncError::new("下载的云端壁纸校验指纹不一致，已自动丢弃"));
        }

        if dest_path.exists() {
            let _ = fs::remove_file(dest_path);
        }
        fs::rename(&part_path, dest_path).map_err(|e| {
            let _ = fs::remove_file(&part_path);
            SyncError::new(format!("保存同步壁纸文件失败: {e}"))
        })?;

        Ok(written)
    }
}

fn build_webdav_agent(timeout: Duration) -> ureq::Agent {
    let tls_config = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls_config)
        .proxy(ureq::Proxy::try_from_env())
        .allow_non_standard_methods(true)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .user_agent(concat!("DozeWall-Sync/", env!("CARGO_PKG_VERSION")))
        .build();
    config.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_folder_url_and_redacts_password_in_debug() {
        assert_eq!(
            normalize_webdav_folder_url("https://dav.jianguoyun.com/dav/DozeWall").unwrap(),
            "https://dav.jianguoyun.com/dav/DozeWall/"
        );
        assert!(normalize_webdav_folder_url("ftp://nas.local/wall").is_err());

        let acc = WebDavAccount::new(
            "https://dav.jianguoyun.com/dav/DozeWall",
            "alice@example.com",
            "super-secret-token-123",
        )
        .unwrap();
        let dbg = format!("{acc:?}");
        assert!(!dbg.contains("super-secret-token-123"));
        assert!(dbg.contains("[REDACTED]"));
        assert_eq!(
            acc.resolve_url("wallpapers/demo.mp4"),
            "https://dav.jianguoyun.com/dav/DozeWall/wallpapers/demo.mp4"
        );
    }

    #[test]
    fn maps_common_webdav_errors_to_helpful_messages() {
        let e401 = map_webdav_status_error(401, "测试").message;
        assert!(e401.contains("应用专用密码"));
        let e405 = map_webdav_status_error(405, "测试").message;
        assert!(e405.contains("非普通网页链接"));
        let e507 = map_webdav_status_error(507, "上传").message;
        assert!(e507.contains("空间不足"));
    }

    #[test]
    fn percent_encodes_non_ascii_webdav_paths() {
        let acc = WebDavAccount::new(
            "https://dav.jianguoyun.com/dav/我的壁纸",
            "alice@example.com",
            "token",
        )
        .unwrap();
        assert_eq!(acc.base_url, "https://dav.jianguoyun.com/dav/我的壁纸/");
        assert_eq!(
            acc.resolve_url(""),
            "https://dav.jianguoyun.com/dav/%E6%88%91%E7%9A%84%E5%A3%81%E7%BA%B8/"
        );
        assert_eq!(
            acc.resolve_url("manifest.json"),
            "https://dav.jianguoyun.com/dav/%E6%88%91%E7%9A%84%E5%A3%81%E7%BA%B8/manifest.json"
        );
    }

    /// 启动一个真实本地 HTTP/1.1 模拟 WebDAV 服务器，端到端验证 PROPFIND/MKCOL/PUT/HEAD/GET 协议帧。
    fn spawn_mock_webdav_server<F>(max_requests: usize, handler: F) -> (String, std::thread::JoinHandle<Vec<String>>)
    where
        F: Fn(&str, &str, &str, &[u8]) -> (u16, &'static str, Vec<u8>) + Send + 'static,
    {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let handle = std::thread::spawn(move || {
            let mut seen_methods = Vec::new();
            for _ in 0..max_requests {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                    break;
                }
                let parts: Vec<&str> = req_line.split_whitespace().collect();
                let method = parts.first().copied().unwrap_or("").to_string();
                let path = parts.get(1).copied().unwrap_or("/").to_string();
                seen_methods.push(format!("{method} {path}"));

                let mut content_len: usize = 0;
                let mut auth_header = String::new();
                loop {
                    let mut line = String::new();
                    let n = reader.read_line(&mut line).unwrap_or(0);
                    if n == 0 || line == "\r\n" || line == "\n" {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        let key = k.trim().to_ascii_lowercase();
                        let val = v.trim();
                        if key == "content-length" {
                            content_len = val.parse().unwrap_or(0);
                        } else if key == "authorization" {
                            auth_header = val.to_string();
                        }
                    }
                }
                let mut body = vec![0u8; content_len];
                if content_len > 0 {
                    let _ = std::io::Read::read_exact(&mut reader, &mut body);
                }

                let (status, reason, resp_body) = handler(&method, &path, &auth_header, &body);
                let header = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp_body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                if !resp_body.is_empty() {
                    let _ = stream.write_all(&resp_body);
                }
                let _ = stream.flush();
            }
            seen_methods
        });
        (format!("http://127.0.0.1:{}/dav/DozeWall/", addr.port()), handle)
    }

    #[test]
    fn real_http11_webdav_roundtrip_supports_propfind_mkcol_put_head_get_and_streams() {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        let store: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
        let folder_created = Arc::new(Mutex::new(false));
        let store_srv = Arc::clone(&store);
        let folder_srv = Arc::clone(&folder_created);

        // 依次覆盖：PROPFIND(404) -> MKCOL(201) -> MKCOL subdir(405) -> PUT manifest -> HEAD -> GET -> PUT file stream -> GET verified
        let (base_url, server) = spawn_mock_webdav_server(8, move |method, path, auth, body| {
            assert!(auth.starts_with("Basic "), "missing Basic auth header");
            match method {
                "PROPFIND" => {
                    let exists = *folder_srv.lock().unwrap();
                    if exists {
                        (207, "Multi-Status", b"<d:multistatus/>".to_vec())
                    } else {
                        (404, "Not Found", Vec::new())
                    }
                }
                "MKCOL" => {
                    if path.ends_with("/wallpapers/") {
                        (405, "Method Not Allowed", Vec::new())
                    } else {
                        *folder_srv.lock().unwrap() = true;
                        (201, "Created", Vec::new())
                    }
                }
                "PUT" => {
                    store_srv
                        .lock()
                        .unwrap()
                        .insert(path.to_string(), body.to_vec());
                    (201, "Created", Vec::new())
                }
                "HEAD" => {
                    if store_srv.lock().unwrap().contains_key(path) {
                        (200, "OK", Vec::new())
                    } else {
                        (404, "Not Found", Vec::new())
                    }
                }
                "GET" => {
                    if let Some(data) = store_srv.lock().unwrap().get(path) {
                        (200, "OK", data.clone())
                    } else {
                        (404, "Not Found", Vec::new())
                    }
                }
                _ => (405, "Method Not Allowed", Vec::new()),
            }
        });

        let account = WebDavAccount::new(&base_url, "tester", "app-pass").unwrap();
        let client = WebDavClient::new(account);

        // 1. PROPFIND 返回 404 时自动发 MKCOL 创建目录并成功
        client.test_connection().expect("PROPFIND -> MKCOL should succeed");
        // 2. 子目录已存在（405）视为幂等成功
        client.ensure_collection("wallpapers").expect("existing subdir MKCOL 405 ok");
        // 3. 清单 PUT / HEAD / GET 全链路
        client
            .put_bytes("manifest.json", br#"{"version":1}"#, "application/json")
            .expect("PUT manifest");
        assert!(client.exists("manifest.json").expect("HEAD manifest"));
        assert_eq!(
            client.get_bytes("manifest.json", 1024).expect("GET manifest"),
            Some(br#"{"version":1}"#.to_vec())
        );

        // 4. 文件流式上传与 SHA-256 校验下载
        let tmp_dir = std::env::temp_dir().join(format!(
            "dozewall-webdav-test-{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&tmp_dir);
        let src_file = tmp_dir.join("src.jpg");
        let dst_file = tmp_dir.join("dst.jpg");
        let payload = b"fake-4k-wallpaper-binary-bytes-dozewall";
        fs::write(&src_file, payload).unwrap();
        let expected_sha = encode_hex_lower(&Sha256::digest(payload));

        let uploaded = client
            .upload_file_stream("wallpapers/sample.jpg", &src_file, "image/jpeg")
            .expect("streaming PUT");
        assert_eq!(uploaded, payload.len() as u64);

        let downloaded = client
            .download_file_verified("wallpapers/sample.jpg", &dst_file, &expected_sha, 1024)
            .expect("verified GET");
        assert_eq!(downloaded, payload.len() as u64);
        assert_eq!(fs::read(&dst_file).unwrap(), payload);

        let _ = fs::remove_dir_all(&tmp_dir);
        let methods = server.join().expect("server thread");
        assert_eq!(methods[0], "PROPFIND /dav/DozeWall/");
        assert_eq!(methods[1], "MKCOL /dav/DozeWall/");
    }

    #[test]
    fn test_connection_rejects_non_webdav_405_without_false_positive() {
        let (base_url, server) = spawn_mock_webdav_server(1, |method, _path, _auth, _body| {
            assert_eq!(method, "PROPFIND");
            (405, "Method Not Allowed", Vec::new())
        });
        let account = WebDavAccount::new(&base_url, "tester", "app-pass").unwrap();
        let client = WebDavClient::new(account);
        let err = client.test_connection().unwrap_err();
        assert!(err.message.contains("非普通网页链接"));
        let _ = server.join();
    }
}
