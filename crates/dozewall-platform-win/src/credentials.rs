//! 操作系统安全凭据保险箱封装（Windows 凭据管理器 / macOS 钥匙串）。
//!
//! - Windows 使用系统原生 `CredWriteW` / `CredReadW` / `CredDeleteW` 将 WebDAV 应用专用密码加密存入当前用户的 Windows 凭据管理器；
//! - 密码绝不以明文落盘到 `config.json`，也绝不随同步清单上传至远端 WebDAV 服务器。

use dozewall_core::traits::PlatformError;

/// WebDAV 同步在系统凭据管理器中的固定目标标识名。
pub const WEBDAV_CREDENTIAL_TARGET: &str = "DozeWall:WebDAV";

/// 将敏感密钥安全写入操作系统凭据保险箱。
pub fn save_secret(target: &str, username: &str, secret: &str) -> Result<(), PlatformError> {
    if target.trim().is_empty() {
        return Err(PlatformError::new("凭据目标标识不能为空"));
    }

    #[cfg(target_os = "windows")]
    {
        win_impl::save_secret_win(target, username, secret)
    }

    #[cfg(target_os = "macos")]
    {
        mac_impl::save_secret_mac(target, username, secret)
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (username, secret);
        Err(PlatformError::new("当前系统暂不支持系统凭据保险箱"))
    }
}

/// 从操作系统凭据保险箱读取密钥；若尚未保存返回 `Ok(None)`。
pub fn load_secret(target: &str) -> Result<Option<String>, PlatformError> {
    if target.trim().is_empty() {
        return Ok(None);
    }

    #[cfg(target_os = "windows")]
    {
        win_impl::load_secret_win(target)
    }

    #[cfg(target_os = "macos")]
    {
        mac_impl::load_secret_mac(target)
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Ok(None)
    }
}

/// 从操作系统凭据保险箱彻底删除密钥。
pub fn delete_secret(target: &str) -> Result<(), PlatformError> {
    if target.trim().is_empty() {
        return Ok(());
    }

    #[cfg(target_os = "windows")]
    {
        win_impl::delete_secret_win(target)
    }

    #[cfg(target_os = "macos")]
    {
        mac_impl::delete_secret_mac(target)
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Ok(())
    }
}

/// 判断系统凭据保险箱中是否已存有非空密钥（用于前端展示“已安全保存”状态，绝不回传密码明文）。
pub fn has_secret(target: &str) -> bool {
    load_secret(target)
        .ok()
        .flatten()
        .is_some_and(|s| !s.is_empty())
}

#[cfg(target_os = "windows")]
mod win_impl {
    use std::ffi::c_void;

    use dozewall_core::traits::PlatformError;
    use windows::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError};
    use windows::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
        CredReadW, CredWriteW,
    };
    use windows::core::{PCWSTR, PWSTR};

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub(super) fn save_secret_win(
        target: &str,
        username: &str,
        secret: &str,
    ) -> Result<(), PlatformError> {
        let mut target_w = to_wide_null(target);
        let mut user_w = to_wide_null(username);
        let mut secret_bytes = secret.as_bytes().to_vec();
        if secret_bytes.len() > 512 * 1024 {
            return Err(PlatformError::new("密码长度超出系统凭据管理器上限"));
        }

        let cred = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target_w.as_mut_ptr()),
            CredentialBlobSize: secret_bytes.len() as u32,
            CredentialBlob: secret_bytes.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR(user_w.as_mut_ptr()),
            ..Default::default()
        };

        unsafe {
            CredWriteW(&raw const cred, 0)
                .map_err(|e| PlatformError::new(format!("写入 Windows 凭据管理器失败: {e}")))?;
        }
        Ok(())
    }

    pub(super) fn load_secret_win(target: &str) -> Result<Option<String>, PlatformError> {
        let target_w = to_wide_null(target);
        let mut cred_ptr: *mut CREDENTIALW = std::ptr::null_mut();

        unsafe {
            if let Err(err) = CredReadW(
                PCWSTR(target_w.as_ptr()),
                CRED_TYPE_GENERIC,
                None,
                &raw mut cred_ptr,
            ) {
                if GetLastError() == ERROR_NOT_FOUND {
                    return Ok(None);
                }
                return Err(PlatformError::new(format!(
                    "读取 Windows 凭据管理器失败: {err}"
                )));
            }

            if cred_ptr.is_null() {
                return Ok(None);
            }

            let cred = &*cred_ptr;
            let secret = if !cred.CredentialBlob.is_null() && cred.CredentialBlobSize > 0 {
                let bytes = std::slice::from_raw_parts(
                    cred.CredentialBlob,
                    cred.CredentialBlobSize as usize,
                );
                String::from_utf8(bytes.to_vec()).ok()
            } else {
                None
            };

            CredFree(cred_ptr.cast::<c_void>());
            Ok(secret)
        }
    }

    pub(super) fn delete_secret_win(target: &str) -> Result<(), PlatformError> {
        let target_w = to_wide_null(target);
        unsafe {
            if let Err(err) = CredDeleteW(PCWSTR(target_w.as_ptr()), CRED_TYPE_GENERIC, None)
                && GetLastError() != ERROR_NOT_FOUND
            {
                return Err(PlatformError::new(format!(
                    "删除 Windows 凭据失败: {err}"
                )));
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod mac_impl {
    use std::process::Command;

    use dozewall_core::traits::PlatformError;

    const ACCOUNT_KEY: &str = "dozewall";

    pub(super) fn save_secret_mac(
        target: &str,
        _username: &str,
        secret: &str,
    ) -> Result<(), PlatformError> {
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

    pub(super) fn load_secret_mac(target: &str) -> Result<Option<String>, PlatformError> {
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

    pub(super) fn delete_secret_mac(target: &str) -> Result<(), PlatformError> {
        let _ = Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", target, "-a", ACCOUNT_KEY])
            .output();
        Ok(())
    }
}
