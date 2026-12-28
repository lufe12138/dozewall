//! Windows 系统托管全局快捷键（`RegisterHotKey` + `MOD_NOREPEAT`）。
//!
//! 特点：
//! - 绝不挂载全局键盘钩子（`WH_KEYBOARD_LL`），不监听、不记录日常打字，零 CPU 唤醒、零游戏延迟；
//! - 扩展关闭时全部注销，严格 0 占用、0 冲突；
//! - 若组合键已被其他软件或系统占用，准确回传冲突描述供管理界面清晰提示。

use dozewall_core::config::ExtensionPreferences;
#[cfg(any(target_os = "windows", test))]
use dozewall_core::hotkeys::{HotkeyKey, ParsedHotkey};

/// 将平台无关按键映射为 Win32 虚拟键码（VK_*）。
#[cfg(any(target_os = "windows", test))]
pub(crate) fn hotkey_key_to_win_vk(key: HotkeyKey) -> u32 {
    match key {
        HotkeyKey::Letter(c) => c.to_ascii_uppercase() as u32,
        HotkeyKey::Digit(c) => c as u32,
        HotkeyKey::Function(n) => 0x70 + u32::from(n.saturating_sub(1)),
        HotkeyKey::Space => 0x20,
        HotkeyKey::Left => 0x25,
        HotkeyKey::Up => 0x26,
        HotkeyKey::Right => 0x27,
        HotkeyKey::Down => 0x28,
    }
}

/// 将修饰键组合换算为 Win32 `MOD_*` 掩码（自动附带 `MOD_NOREPEAT` 防按住连发）。
#[cfg(any(target_os = "windows", test))]
pub(crate) fn hotkey_modifiers_to_win_flags(parsed: ParsedHotkey) -> u32 {
    const MOD_ALT_RAW: u32 = 0x0001;
    const MOD_CONTROL_RAW: u32 = 0x0002;
    const MOD_SHIFT_RAW: u32 = 0x0004;
    const MOD_WIN_RAW: u32 = 0x0008;
    const MOD_NOREPEAT_RAW: u32 = 0x4000;

    let mut flags = MOD_NOREPEAT_RAW;
    if parsed.alt {
        flags |= MOD_ALT_RAW;
    }
    if parsed.ctrl {
        flags |= MOD_CONTROL_RAW;
    }
    if parsed.shift {
        flags |= MOD_SHIFT_RAW;
    }
    if parsed.meta {
        flags |= MOD_WIN_RAW;
    }
    flags
}

/// 按最新扩展配置同步注册 Windows 全局热键，返回冲突或格式错误提示列表（空表示全部正常）。
pub fn sync_global_hotkeys(ext: &ExtensionPreferences) -> Vec<String> {
    #[cfg(target_os = "windows")]
    {
        win_impl::sync_global_hotkeys(ext)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = ext;
        Vec::new()
    }
}

/// 注销当前进程已登记的所有 Windows 全局热键。
pub fn unregister_all_global_hotkeys() {
    #[cfg(target_os = "windows")]
    {
        win_impl::unregister_all_global_hotkeys();
    }
}

#[cfg(target_os = "windows")]
mod win_impl {
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::ffi::c_void;

    use dozewall_core::config::ExtensionPreferences;
    use dozewall_core::hotkeys::{HotkeyAction, ParsedHotkey};
    use windows::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, GetLastError, HWND};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey,
    };
    use windows::Win32::UI::WindowsAndMessaging::IsWindow;

    use super::{hotkey_key_to_win_vk, hotkey_modifiers_to_win_flags};
    use crate::runtime::watcher_hwnd_raw;

    thread_local! {
        static REGISTERED_IDS: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn unregister_all_global_hotkeys() {
        let raw_hwnd = watcher_hwnd_raw();
        let hwnd = if raw_hwnd != 0 {
            let h = HWND(raw_hwnd as *mut c_void);
            if unsafe { IsWindow(Some(h)).as_bool() } {
                Some(h)
            } else {
                None
            }
        } else {
            None
        };

        REGISTERED_IDS.with(|cell| {
            let mut ids = cell.borrow_mut();
            for id in ids.drain(..) {
                unsafe {
                    let _ = UnregisterHotKey(hwnd, id);
                }
            }
        });
    }

    pub(super) fn sync_global_hotkeys(ext: &ExtensionPreferences) -> Vec<String> {
        unregister_all_global_hotkeys();
        if !ext.hotkeys_enabled {
            return Vec::new();
        }

        let raw_hwnd = watcher_hwnd_raw();
        if raw_hwnd == 0 {
            return vec!["后台消息窗口尚未就绪，暂无法注册全局快捷键".to_string()];
        }
        let hwnd = HWND(raw_hwnd as *mut c_void);
        if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
            return vec!["后台消息窗口句柄无效，暂无法注册全局快捷键".to_string()];
        }

        let entries = [
            (HotkeyAction::TogglePause, &ext.hotkey_toggle_pause),
            (HotkeyAction::NextWallpaper, &ext.hotkey_next_wallpaper),
            (HotkeyAction::ToggleDesktopIcons, &ext.hotkey_toggle_icons),
        ];

        let mut errors = Vec::new();
        let mut seen_combos: HashSet<String> = HashSet::new();
        let mut active_ids = Vec::new();

        for (action, binding) in entries {
            if !binding.enabled {
                continue;
            }
            let parsed = match ParsedHotkey::parse(&binding.shortcut) {
                Ok(p) => p,
                Err(reason) => {
                    errors.push(format!("「{}」快捷键配置无效：{reason}", action.label()));
                    continue;
                }
            };
            let canonical = parsed.to_canonical_string();
            if !seen_combos.insert(canonical.clone()) {
                errors.push(format!(
                    "「{}」({canonical}) 与另一条 DozeWall 快捷键重复，请修改其中一项",
                    action.label()
                ));
                continue;
            }

            let id = action.numeric_id() as i32;
            let mods = HOT_KEY_MODIFIERS(hotkey_modifiers_to_win_flags(parsed));
            let vk = hotkey_key_to_win_vk(parsed.key);
            let res = unsafe { RegisterHotKey(Some(hwnd), id, mods, vk) };
            match res {
                Ok(()) => active_ids.push(id),
                Err(_) => {
                    let code = unsafe { GetLastError() };
                    if code == ERROR_HOTKEY_ALREADY_REGISTERED {
                        errors.push(format!(
                            "「{}」({canonical}) 已被系统或其他软件占用，请换一个组合键",
                            action.label()
                        ));
                    } else {
                        errors.push(format!(
                            "注册「{}」({canonical}) 失败 (Win32 error={})",
                            action.label(),
                            code.0
                        ));
                    }
                }
            }
        }

        REGISTERED_IDS.with(|cell| {
            *cell.borrow_mut() = active_ids;
        });

        errors
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_hotkey_keys_and_modifiers_to_win32_constants() {
        let p = ParsedHotkey::parse("Ctrl+Alt+Shift+P").unwrap();
        assert_eq!(hotkey_key_to_win_vk(p.key), b'P' as u32);
        assert_eq!(
            hotkey_modifiers_to_win_flags(p),
            0x0001 | 0x0002 | 0x0004 | 0x4000
        );
        assert_eq!(hotkey_key_to_win_vk(HotkeyKey::Function(1)), 0x70);
        assert_eq!(hotkey_key_to_win_vk(HotkeyKey::Function(12)), 0x7B);
        assert_eq!(hotkey_key_to_win_vk(HotkeyKey::Right), 0x27);
    }
}
