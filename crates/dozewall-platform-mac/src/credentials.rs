//! macOS 系统钥匙串安全凭据封装（Keychain）。
//!
//! 密码严格存入当前用户登录钥匙串，绝不写入 `config.json` 或随同步清单上传。

use dozewall_core::traits::PlatformError;

/// WebDAV 同步在系统钥匙串中的固定服务标识名。
pub const WEBDAV_CREDENTIAL_TARGET: &str = "DozeWall:WebDAV";

#[cfg(target_os = "macos")]
const ACCOUNT_KEY: &str = "dozewall";

/// 将敏感密钥安全写入 macOS 钥匙串。
pub fn save_secret(target: &str, _username: &str, secret: &str) -> Result<(), PlatformError> {
    if target.trim().is_empty() {
        return Err(PlatformError::new("凭据目标标识不能为空"));
    }

    #[cfg(target_os = "macos")]
    {
        use std::process::Command;

        let status = Command::new("/usr/bin/security")
            .args([
                "add-generic-password",
                "-U",
                "-s",
                target,
                "-a",
                ACCOUNT_KEY,
                "-w",
                secret,
            ])
            .status()
            .map_err(|e| PlatformError::new(format!("调用 macOS 钥匙串失败: {e}")))?;
        if status.success() {
            Ok(())
        } else {
            Err(PlatformError::new("保存密码到 macOS 钥匙串失败"))
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = secret;
        Err(PlatformError::new("当前系统暂不支持 macOS 钥匙串"))
    }
}

/// 从 macOS 钥匙串读取密钥；未保存时返回 `Ok(None)`。
pub fn load_secret(target: &str) -> Result<Option<String>, PlatformError> {
    if target.trim().is_empty() {
        return Ok(None);
    }

    #[cfg(target_os = "macos")]
    {
        use std::process::Command;

        let output = Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", target, "-a", ACCOUNT_KEY, "-w"])
            .output()
            .map_err(|e| PlatformError::new(format!("读取 macOS 钥匙串失败: {e}")))?;
        if !output.status.success() {
            return Ok(None);
        }
        let s = String::from_utf8_lossy(&output.stdout)
            .trim_end_matches(['\r', '\n'])
            .to_string();
        if s.is_empty() { Ok(None) } else { Ok(Some(s)) }
    }

    #[cfg(not(target_os = "macos"))]
    {
        Ok(None)
    }
}

/// 从 macOS 钥匙串彻底删除密钥。
pub fn delete_secret(target: &str) -> Result<(), PlatformError> {
    if target.trim().is_empty() {
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        use std::process::Command;

        let _ = Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", target, "-a", ACCOUNT_KEY])
            .output();
    }
    Ok(())
}

/// 判断钥匙串中是否已存有非空密钥（绝不回传明文）。
pub fn has_secret(target: &str) -> bool {
    load_secret(target)
        .ok()
        .flatten()
        .is_some_and(|s| !s.is_empty())
}
