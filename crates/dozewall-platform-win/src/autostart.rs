//! Windows 登录静默自启配置（操作当前用户注册表 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`，无需管理员权限）。
//!
//! 仅注册纯原生常驻守护程序 `dozewalld.exe --restore`，开机后绝不弹出管理界面窗口，确保日常零界面内存占用。

use std::path::Path;

use dozewall_core::traits::PlatformError;

#[cfg(target_os = "windows")]
const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(target_os = "windows")]
const RUN_VALUE_NAME: &str = "DozeWall";

/// 查询当前用户是否已配置开机静默自启。
pub fn is_autostart_enabled() -> bool {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows::Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW,
            RegQueryValueExW,
        };
        use windows::core::{HSTRING, PCWSTR};

        let subkey = HSTRING::from(RUN_SUBKEY);
        let value = HSTRING::from(RUN_VALUE_NAME);
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &raw mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let mut value_type = REG_VALUE_TYPE(0);
        let mut data_len = 0u32;
        let exists = RegQueryValueExW(
            hkey,
            PCWSTR(value.as_ptr()),
            None,
            Some(&raw mut value_type),
            None,
            Some(&raw mut data_len),
        )
        .is_ok()
            && data_len > 0;
        let _ = RegCloseKey(hkey);
        exists
    }

    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// 启用或取消当前用户的登录静默自启。
pub fn set_autostart_enabled(enabled: bool, daemon_exe: &Path) -> Result<(), PlatformError> {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
        use windows::Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
            RegOpenKeyExW, RegSetValueExW,
        };
        use windows::core::{HSTRING, PCWSTR};

        let subkey = HSTRING::from(RUN_SUBKEY);
        let value = HSTRING::from(RUN_VALUE_NAME);
        let mut hkey = HKEY::default();
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &raw mut hkey,
        )
        .ok()
        .map_err(|e| PlatformError::new(format!("打开系统自启注册表项失败: {e}")))?;

        let result = if enabled {
            let cmd = format!("\"{}\" --restore", daemon_exe.display());
            let mut wide: Vec<u16> = cmd.encode_utf16().collect();
            wide.push(0);
            let bytes = std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2);
            RegSetValueExW(hkey, PCWSTR(value.as_ptr()), Some(0), REG_SZ, Some(bytes))
                .ok()
                .map_err(|e| PlatformError::new(format!("写入开机自启配置失败: {e}")))
        } else {
            let err = RegDeleteValueW(hkey, PCWSTR(value.as_ptr()));
            if err == ERROR_SUCCESS || err == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(PlatformError::new(format!(
                    "取消开机自启配置失败: {:?}",
                    err
                )))
            }
        };

        let _ = RegCloseKey(hkey);
        result
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (enabled, daemon_exe);
        Ok(())
    }
}
