//! `dozewall-updater`：高内聚、零后台占用的安全远程更新引擎。
//!
//! 设计约束：
//! - 严格仅由按需启动的 `dozewall-ui` 调用，常驻后台 `dozewalld` 绝不依赖本模块（保持 0 网络、~1.7 MB 常驻）；
//! - 强制仅允许 `https://` 清单与安装包地址，拒绝 `http://` 与 `file://`；
//! - 流式下载安装包到 `.part` 临时文件并实时计算 SHA-256 指纹，指纹不完全一致立刻销毁文件、绝不执行。

use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// 更新清单 JSON 最大允许体积（512 KiB）。
pub const MAX_MANIFEST_BYTES: u64 = 512 * 1024;

/// 安装包最大允许下载体积（64 MiB，DozeWall 安装包通常不足 3 MiB）。
pub const MAX_INSTALLER_BYTES: u64 = 64 * 1024 * 1024;

/// 更新检查与下载错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdaterError {
    pub message: String,
}

impl UpdaterError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for UpdaterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for UpdaterError {}

/// 云端发布清单 `latest.json` 结构（同时支持 Windows x86_64 与 macOS Apple Silicon 资产）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseManifest {
    pub version: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub published_at: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub release_url: String,
    #[serde(default)]
    pub windows_x86_64: Option<WindowsReleaseAssets>,
    #[serde(default)]
    pub macos_aarch64: Option<MacOsReleaseAssets>,
}

/// Windows x86_64 发行包资产信息（含安装版与绿色版 SHA-256 指纹）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowsReleaseAssets {
    pub installer_url: String,
    pub installer_sha256: String,
    #[serde(default)]
    pub installer_size_bytes: u64,
    #[serde(default)]
    pub portable_url: String,
    #[serde(default)]
    pub portable_sha256: String,
    #[serde(default)]
    pub portable_size_bytes: u64,
}

/// macOS Apple Silicon (arm64) 发行包资产信息（含 `.dmg` 安装镜像与 `.zip` 应用包指纹）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacOsReleaseAssets {
    pub dmg_url: String,
    pub dmg_sha256: String,
    #[serde(default)]
    pub dmg_size_bytes: u64,
    #[serde(default)]
    pub app_zip_url: String,
    #[serde(default)]
    pub app_zip_sha256: String,
    #[serde(default)]
    pub app_zip_size_bytes: u64,
}

/// 返回给管理界面的结构化更新检查结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub tag: String,
    pub update_available: bool,
    pub published_at: String,
    pub notes: String,
    pub release_url: String,
    pub installer_url: String,
    pub installer_sha256: String,
    pub installer_size_bytes: u64,
    pub is_installed_mode: bool,
}

/// 严格校验远程更新地址必须为 `https://`（杜绝中间人明文劫持与本地路径滥用）。
pub fn validate_https_update_url(raw: &str) -> Result<String, UpdaterError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(UpdaterError::new("更新地址不能为空"));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(UpdaterError::new("更新地址包含非法空白或控制字符"));
    }
    if !trimmed.to_ascii_lowercase().starts_with("https://") {
        return Err(UpdaterError::new("为保障安装安全，远程更新仅允许 https:// 加密地址"));
    }
    let host = trimmed[8..].split('/').next().unwrap_or("");
    if host.is_empty() || host.starts_with('.') {
        return Err(UpdaterError::new("更新地址缺少有效主机名"));
    }
    Ok(trimmed.to_string())
}

/// 校验 SHA-256 十六进制字符串合法性并统一转为小写。
pub fn normalize_sha256_hex(raw: &str) -> Result<String, UpdaterError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(UpdaterError::new("更新清单中的 SHA-256 校验码格式无效"));
    }
    Ok(trimmed)
}

/// 解析语义化主/次/修订版本号（兼容 `v0.5.0`、`0.5.1-mvp5` 等常见标签）。
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let cleaned = raw.trim().trim_start_matches(['v', 'V']);
    let core = cleaned.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

/// 判断候选版本是否严格高于当前版本。
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

/// 检测当前程序是否以标准安装形态运行（Windows Inno Setup 安装版，或 macOS `.app` 应用包）。
pub fn detect_is_installed_mode() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    if let Some(dir) = exe.parent() {
        #[cfg(target_os = "macos")]
        {
            let path_str = dir.to_string_lossy();
            if path_str.contains(".app/Contents/MacOS") {
                return true;
            }
        }
        if dir.join("unins000.exe").is_file() {
            return true;
        }
        let lowered = dir.to_string_lossy().to_ascii_lowercase();
        if lowered.contains(r"\programs\dozewall") || lowered.contains("/programs/dozewall") {
            return true;
        }
    }
    false
}

fn build_updater_agent(timeout: Duration) -> ureq::Agent {
    let tls_config = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls_config)
        .proxy(ureq::Proxy::try_from_env())
        .timeout_global(Some(timeout))
        .user_agent(concat!("DozeWall-Updater/", env!("CARGO_PKG_VERSION")))
        .build();
    config.into()
}

/// 拉取远端 `latest.json` 清单并与当前版本比对。
pub fn check_for_updates(
    manifest_url: &str,
    current_version: &str,
) -> Result<UpdateCheckResult, UpdaterError> {
    let url = validate_https_update_url(manifest_url)?;
    let agent = build_updater_agent(Duration::from_secs(12));
    let response = agent
        .get(&url)
        .call()
        .map_err(|e| UpdaterError::new(format!("无法连接更新服务器: {e}")))?;

    let mut body = String::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_MANIFEST_BYTES)
        .read_to_string(&mut body)
        .map_err(|e| UpdaterError::new(format!("读取更新清单失败: {e}")))?;

    parse_update_manifest(&body, current_version)
}

/// 解析已下载的更新清单 JSON（按当前平台提取对应安装包与 SHA-256 指纹）。
pub fn parse_update_manifest(
    raw_json: &str,
    current_version: &str,
) -> Result<UpdateCheckResult, UpdaterError> {
    parse_update_manifest_for_os(raw_json, current_version, cfg!(target_os = "macos"))
}

/// 按目标操作系统（macOS / Windows）解析更新清单（纯逻辑可跨平台单测）。
pub fn parse_update_manifest_for_os(
    raw_json: &str,
    current_version: &str,
    is_macos: bool,
) -> Result<UpdateCheckResult, UpdaterError> {
    let manifest: ReleaseManifest = serde_json::from_str(raw_json)
        .map_err(|e| UpdaterError::new(format!("更新清单 JSON 格式无效: {e}")))?;

    let (raw_url, raw_sha, installer_size_bytes) = if is_macos {
        let assets = manifest
            .macos_aarch64
            .ok_or_else(|| UpdaterError::new("更新清单暂未包含 macOS Apple Silicon (macos_aarch64) 安装包"))?;
        (assets.dmg_url, assets.dmg_sha256, assets.dmg_size_bytes)
    } else {
        let assets = manifest
            .windows_x86_64
            .ok_or_else(|| UpdaterError::new("更新清单缺少 windows_x86_64 安装包信息"))?;
        (assets.installer_url, assets.installer_sha256, assets.installer_size_bytes)
    };

    let installer_url = validate_https_update_url(&raw_url)?;
    let installer_sha256 = normalize_sha256_hex(&raw_sha)?;
    let update_available = is_newer_version(current_version, &manifest.version);

    Ok(UpdateCheckResult {
        current_version: current_version.trim_start_matches(['v', 'V']).to_string(),
        latest_version: manifest.version.trim_start_matches(['v', 'V']).to_string(),
        tag: manifest.tag,
        update_available,
        published_at: manifest.published_at,
        notes: manifest.notes,
        release_url: manifest.release_url,
        installer_url,
        installer_sha256,
        installer_size_bytes,
        is_installed_mode: detect_is_installed_mode(),
    })
}

/// 核验本地磁盘文件的 SHA-256 指纹是否与预期完全一致。
pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result<String, UpdaterError> {
    let expected = normalize_sha256_hex(expected_hex)?;
    let mut file =
        File::open(path).map_err(|e| UpdaterError::new(format!("打开待校验文件失败: {e}")))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 32 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| UpdaterError::new(format!("读取校验文件失败: {e}")))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let actual = encode_hex_lower(&hasher.finalize());
    if !constant_time_eq(actual.as_bytes(), expected.as_bytes()) {
        return Err(UpdaterError::new(
            "安装包 SHA-256 安全指纹不匹配（可能下载损坏或已被篡改），已自动终止安装",
        ));
    }
    Ok(actual)
}

/// 流式下载新版安装程序、实时上报进度、并执行严格 SHA-256 指纹核验后原子落盘。
pub fn download_and_verify_installer<F>(
    installer_url: &str,
    expected_sha256: &str,
    version: &str,
    updates_dir: &Path,
    mut on_progress: F,
) -> Result<PathBuf, UpdaterError>
where
    F: FnMut(u64, Option<u64>),
{
    let url = validate_https_update_url(installer_url)?;
    let expected = normalize_sha256_hex(expected_sha256)?;
    fs::create_dir_all(updates_dir)
        .map_err(|e| UpdaterError::new(format!("创建更新临时目录失败: {e}")))?;

    let safe_ver = sanitize_version_for_filename(version);
    let filename = if cfg!(target_os = "macos") || url.to_ascii_lowercase().ends_with(".dmg") {
        format!("DozeWall-{safe_ver}-macos-arm64.dmg")
    } else if url.to_ascii_lowercase().ends_with(".zip") {
        format!("DozeWall-{safe_ver}.zip")
    } else {
        format!("DozeWall-Setup-{safe_ver}.exe")
    };
    let final_path = updates_dir.join(&filename);
    let part_path = updates_dir.join(format!("{filename}.part"));

    // 若本地已缓存同版本安装包且 SHA-256 完全匹配，免重复下载直接复用
    if final_path.is_file() && verify_file_sha256(&final_path, &expected).is_ok() {
        let size = fs::metadata(&final_path).map(|m| m.len()).unwrap_or(1);
        on_progress(size, Some(size));
        return Ok(final_path);
    }

    let agent = build_updater_agent(Duration::from_secs(180));
    let response = agent
        .get(&url)
        .call()
        .map_err(|e| UpdaterError::new(format!("下载新版安装包失败: {e}")))?;

    let total_len = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());
    if let Some(len) = total_len
        && len > MAX_INSTALLER_BYTES
    {
        return Err(UpdaterError::new("安装包体积超过 64 MB 安全上限，已中止下载"));
    }

    let mut file = File::create(&part_path)
        .map_err(|e| UpdaterError::new(format!("创建更新临时文件失败: {e}")))?;
    let mut reader = response.into_body().into_reader();
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 32 * 1024];
    let mut written: u64 = 0;

    loop {
        let n = reader.read(&mut buf).map_err(|e| {
            let _ = fs::remove_file(&part_path);
            UpdaterError::new(format!("下载安装包数据流中断: {e}"))
        })?;
        if n == 0 {
            break;
        }
        written += n as u64;
        if written > MAX_INSTALLER_BYTES {
            let _ = fs::remove_file(&part_path);
            return Err(UpdaterError::new("安装包流超过 64 MB 安全上限，已中止"));
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n]).map_err(|e| {
            let _ = fs::remove_file(&part_path);
            UpdaterError::new(format!("写入更新安装包失败: {e}"))
        })?;
        on_progress(written, total_len);
    }

    file.flush().map_err(|e| {
        let _ = fs::remove_file(&part_path);
        UpdaterError::new(format!("刷盘更新安装包失败: {e}"))
    })?;
    drop(file);

    let actual = encode_hex_lower(&hasher.finalize());
    if !constant_time_eq(actual.as_bytes(), expected.as_bytes()) {
        let _ = fs::remove_file(&part_path);
        return Err(UpdaterError::new(
            "下载的安装包 SHA-256 指纹校验失败（文件损坏或被篡改），已自动删除临时文件",
        ));
    }

    if final_path.exists() {
        let _ = fs::remove_file(&final_path);
    }
    fs::rename(&part_path, &final_path).map_err(|e| {
        let _ = fs::remove_file(&part_path);
        UpdaterError::new(format!("保存已校验安装包失败: {e}"))
    })?;

    Ok(final_path)
}

/// 启动已通过 SHA-256 核验的新版安装程序或镜像。
///
/// - Windows：`silent = true` 静默覆盖安装并自动重开界面；`silent = false` 弹出图形安装向导；
/// - macOS：通过 `/usr/bin/open` 挂载并打开已校验的 `.dmg` 安装镜像，方便用户直接拖入“应用程序”覆盖升级。
pub fn launch_verified_installer(installer_path: &Path, silent: bool) -> Result<(), UpdaterError> {
    if !installer_path.is_file() {
        return Err(UpdaterError::new("待执行的安装程序不存在"));
    }

    #[cfg(target_os = "windows")]
    {
        let mut cmd = std::process::Command::new(installer_path);
        if silent {
            cmd.args(["/SP-", "/SILENT", "/CLOSEAPPLICATIONS", "/NORESTART"]);
        } else {
            cmd.args(["/SP-", "/CLOSEAPPLICATIONS"]);
        }
        cmd.spawn()
            .map_err(|e| UpdaterError::new(format!("拉起新版安装程序失败: {e}")))?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        let _ = silent;
        std::process::Command::new("/usr/bin/open")
            .arg(installer_path)
            .spawn()
            .map_err(|e| UpdaterError::new(format!("打开 macOS 安装镜像失败: {e}")))?;
        Ok(())
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = silent;
        Err(UpdaterError::new("当前操作系统暂不支持自动拉起安装程序"))
    }
}

fn sanitize_version_for_filename(raw: &str) -> String {
    let out: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-' || *c == '_')
        .take(32)
        .collect();
    if out.is_empty() {
        "latest".to_string()
    } else {
        out
    }
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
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
    use super::*;

    #[test]
    fn compares_semver_versions_cleanly() {
        assert!(is_newer_version("0.4.3", "0.5.0"));
        assert!(is_newer_version("v0.5.0", "v0.5.1-mvp5"));
        assert!(is_newer_version("0.5.9", "0.5.10"));
        assert!(!is_newer_version("0.5.0", "0.5.0"));
        assert!(!is_newer_version("0.5.1", "0.5.0"));
    }

    #[test]
    fn enforces_https_only_for_remote_updates() {
        assert!(validate_https_update_url("https://github.com/lufe12138/dozewall/releases/latest/download/latest.json").is_ok());
        assert!(validate_https_update_url("http://example.com/latest.json").is_err());
        assert!(validate_https_update_url("file:///C:/temp/evil.exe").is_err());
    }

    #[test]
    fn parses_release_manifest_and_detects_available_update() {
        let win_sha = "a".repeat(64);
        let mac_sha = "b".repeat(64);
        let raw = format!(
            r#"{{
                "version": "0.7.0",
                "tag": "v0.7.0",
                "published_at": "2026-12-28T00:00:00Z",
                "notes": "支持 Windows 与 macOS Apple Silicon 双平台",
                "release_url": "https://github.com/lufe12138/dozewall/releases/tag/v0.7.0",
                "windows_x86_64": {{
                    "installer_url": "https://github.com/lufe12138/dozewall/releases/download/v0.7.0/DozeWall-Setup-x86_64.exe",
                    "installer_sha256": "{win_sha}",
                    "installer_size_bytes": 3200000
                }},
                "macos_aarch64": {{
                    "dmg_url": "https://github.com/lufe12138/dozewall/releases/download/v0.7.0/DozeWall-macos-arm64.dmg",
                    "dmg_sha256": "{mac_sha}",
                    "dmg_size_bytes": 2400000
                }}
            }}"#
        );
        let win_res = parse_update_manifest_for_os(&raw, "0.6.4", false).expect("parse win");
        assert!(win_res.update_available);
        assert_eq!(win_res.latest_version, "0.7.0");
        assert_eq!(win_res.installer_sha256, win_sha);

        let mac_res = parse_update_manifest_for_os(&raw, "0.6.4", true).expect("parse mac");
        assert!(mac_res.update_available);
        assert_eq!(mac_res.latest_version, "0.7.0");
        assert_eq!(mac_res.installer_sha256, mac_sha);
        assert!(mac_res.installer_url.ends_with(".dmg"));

        let same = parse_update_manifest(&raw, "0.7.0").expect("parse same");
        assert!(!same.update_available);
    }

    #[test]
    fn verifies_sha256_and_rejects_tampered_payload() {
        let dir = std::env::temp_dir().join(format!("dozewall-upd-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let file = dir.join("setup.exe");
        fs::write(&file, b"dozewall-verified-binary").expect("write test file");

        let mut hasher = Sha256::new();
        hasher.update(b"dozewall-verified-binary");
        let good_hex = encode_hex_lower(&hasher.finalize());
        assert!(verify_file_sha256(&file, &good_hex).is_ok());

        let bad_hex = "0".repeat(64);
        assert!(verify_file_sha256(&file, &bad_hex).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
