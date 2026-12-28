//! macOS 免辅助功能权限的系统托管全局快捷键（Carbon `RegisterEventHotKey`）。
//!
//! 特点：
//! - 使用苹果官方系统托管热键接口，**不需要**申请敏感的「辅助功能」或「输入监控」系统权限；
//! - 不监听日常打字，零轮询、零 CPU 唤醒、关闭扩展后彻底注销；
//! - 仅注册 macOS 适用的「暂停/恢复壁纸」与「切换下一张壁纸」，忽略 Windows 专属的图标切换键。

use dozewall_core::config::ExtensionPreferences;
#[cfg(any(target_os = "macos", test))]
use dozewall_core::hotkeys::{HotkeyKey, ParsedHotkey};

/// 将跨平台主按键映射为 macOS ANSI 虚拟键码（`kVK_*`）。
#[cfg(any(target_os = "macos", test))]
pub(crate) fn hotkey_key_to_mac_vk(key: HotkeyKey) -> Option<u32> {
    let code = match key {
        HotkeyKey::Letter(c) => match c.to_ascii_uppercase() {
            'A' => 0x00,
            'S' => 0x01,
            'D' => 0x02,
            'F' => 0x03,
            'H' => 0x04,
            'G' => 0x05,
            'Z' => 0x06,
            'X' => 0x07,
            'C' => 0x08,
            'V' => 0x09,
            'B' => 0x0B,
            'Q' => 0x0C,
            'W' => 0x0D,
            'E' => 0x0E,
            'R' => 0x0F,
            'Y' => 0x10,
            'T' => 0x11,
            'O' => 0x1F,
            'U' => 0x20,
            'I' => 0x22,
            'P' => 0x23,
            'L' => 0x25,
            'J' => 0x26,
            'K' => 0x28,
            'N' => 0x2D,
            'M' => 0x2E,
            _ => return None,
        },
        HotkeyKey::Digit(d) => match d {
            '1' => 0x12,
            '2' => 0x13,
            '3' => 0x14,
            '4' => 0x15,
            '6' => 0x16,
            '5' => 0x17,
            '9' => 0x19,
            '7' => 0x1A,
            '8' => 0x1C,
            '0' => 0x1D,
            _ => return None,
        },
        HotkeyKey::Function(n) => match n {
            1 => 0x7A,
            2 => 0x78,
            3 => 0x63,
            4 => 0x76,
            5 => 0x60,
            6 => 0x61,
            7 => 0x62,
            8 => 0x64,
            9 => 0x65,
            10 => 0x6D,
            11 => 0x67,
            12 => 0x6F,
            _ => return None,
        },
        HotkeyKey::Space => 0x31,
        HotkeyKey::Left => 0x7B,
        HotkeyKey::Right => 0x7C,
        HotkeyKey::Down => 0x7D,
        HotkeyKey::Up => 0x7E,
    };
    Some(code)
}

/// 将修饰键组合换算为 macOS Carbon `cmdKey | shiftKey | optionKey | controlKey` 掩码。
#[cfg(any(target_os = "macos", test))]
pub(crate) fn hotkey_modifiers_to_mac_flags(parsed: ParsedHotkey) -> u32 {
    const CMD_KEY: u32 = 1 << 8;
    const SHIFT_KEY: u32 = 1 << 9;
    const OPTION_KEY: u32 = 1 << 11;
    const CONTROL_KEY: u32 = 1 << 12;

    let mut flags = 0u32;
    if parsed.meta {
        flags |= CMD_KEY;
    }
    if parsed.shift {
        flags |= SHIFT_KEY;
    }
    if parsed.alt {
        flags |= OPTION_KEY;
    }
    if parsed.ctrl {
        flags |= CONTROL_KEY;
    }
    flags
}

/// 按最新扩展配置同步注册 macOS 系统托管热键，返回冲突或无效提示列表。
pub fn sync_global_hotkeys(ext: &ExtensionPreferences) -> Vec<String> {
    #[cfg(target_os = "macos")]
    {
        mac_impl::sync_global_hotkeys(ext)
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = ext;
        Vec::new()
    }
}

/// 注销全部已注册的 macOS 热键并卸载事件处理器。
pub fn unregister_all_global_hotkeys() {
    #[cfg(target_os = "macos")]
    {
        mac_impl::unregister_all_global_hotkeys();
    }
}

#[cfg(target_os = "macos")]
mod mac_impl {
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::ffi::c_void;

    use dozewall_core::config::ExtensionPreferences;
    use dozewall_core::hotkeys::{HotkeyAction, ParsedHotkey};

    use super::{hotkey_key_to_mac_vk, hotkey_modifiers_to_mac_flags};
    use crate::runtime::{MacDesktopEvent, post_mac_event};

    const EVENT_CLASS_KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
    const EVENT_HOTKEY_PRESSED: u32 = 5;
    const EVENT_PARAM_DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");
    const TYPE_EVENT_HOTKEY_ID: u32 = u32::from_be_bytes(*b"hkid");
    const DOZEWALL_HOTKEY_SIGNATURE: u32 = u32::from_be_bytes(*b"DWHK");
    const EVENT_NOT_HANDLED_ERR: i32 = -9874;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct EventTypeSpec {
        event_class: u32,
        event_kind: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct EventHotKeyID {
        signature: u32,
        id: u32,
    }

    type EventHandlerProc = unsafe extern "C" fn(
        next_handler: *mut c_void,
        event: *mut c_void,
        user_data: *mut c_void,
    ) -> i32;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        fn GetApplicationEventTarget() -> *mut c_void;
        fn InstallEventHandler(
            in_target: *mut c_void,
            in_handler: EventHandlerProc,
            in_num_types: usize,
            in_list: *const EventTypeSpec,
            in_user_data: *mut c_void,
            out_ref: *mut *mut c_void,
        ) -> i32;
        fn RemoveEventHandler(in_handler_ref: *mut c_void) -> i32;
        fn GetEventParameter(
            in_event: *mut c_void,
            in_name: u32,
            in_desired_type: u32,
            out_actual_type: *mut u32,
            in_buffer_size: usize,
            out_actual_size: *mut usize,
            out_data: *mut c_void,
        ) -> i32;
        fn RegisterEventHotKey(
            in_hot_key_code: u32,
            in_hot_key_modifiers: u32,
            in_hot_key_id: EventHotKeyID,
            in_target: *mut c_void,
            in_options: u32,
            out_ref: *mut *mut c_void,
        ) -> i32;
        fn UnregisterEventHotKey(in_hot_key: *mut c_void) -> i32;
    }

    struct CarbonHotkeyState {
        handler_ref: *mut c_void,
        hotkey_refs: Vec<*mut c_void>,
    }

    impl CarbonHotkeyState {
        const fn new() -> Self {
            Self {
                handler_ref: std::ptr::null_mut(),
                hotkey_refs: Vec::new(),
            }
        }
    }

    thread_local! {
        static CARBON_STATE: RefCell<CarbonHotkeyState> = const { RefCell::new(CarbonHotkeyState::new()) };
    }

    unsafe extern "C" fn carbon_hotkey_handler(
        _next_handler: *mut c_void,
        event: *mut c_void,
        _user_data: *mut c_void,
    ) -> i32 {
        let mut hk_id = EventHotKeyID::default();
        let status = unsafe {
            GetEventParameter(
                event,
                EVENT_PARAM_DIRECT_OBJECT,
                TYPE_EVENT_HOTKEY_ID,
                std::ptr::null_mut(),
                std::mem::size_of::<EventHotKeyID>(),
                std::ptr::null_mut(),
                (&raw mut hk_id).cast::<c_void>(),
            )
        };
        if status == 0
            && hk_id.signature == DOZEWALL_HOTKEY_SIGNATURE
            && let Some(action) = HotkeyAction::from_numeric_id(hk_id.id)
        {
            post_mac_event(MacDesktopEvent::HotkeyPressed(action));
            return 0;
        }
        EVENT_NOT_HANDLED_ERR
    }

    pub(super) fn unregister_all_global_hotkeys() {
        CARBON_STATE.with(|cell| {
            let mut state = cell.borrow_mut();
            for hk_ref in state.hotkey_refs.drain(..) {
                if !hk_ref.is_null() {
                    unsafe {
                        let _ = UnregisterEventHotKey(hk_ref);
                    }
                }
            }
            if !state.handler_ref.is_null() {
                unsafe {
                    let _ = RemoveEventHandler(state.handler_ref);
                }
                state.handler_ref = std::ptr::null_mut();
            }
        });
    }

    pub(super) fn sync_global_hotkeys(ext: &ExtensionPreferences) -> Vec<String> {
        unregister_all_global_hotkeys();
        if !ext.hotkeys_enabled {
            return Vec::new();
        }

        let target = unsafe { GetApplicationEventTarget() };
        if target.is_null() {
            return vec!["macOS 应用事件目标未就绪，暂无法注册全局快捷键".to_string()];
        }

        let spec = EventTypeSpec {
            event_class: EVENT_CLASS_KEYBOARD,
            event_kind: EVENT_HOTKEY_PRESSED,
        };
        let mut handler_ref: *mut c_void = std::ptr::null_mut();
        let install_status = unsafe {
            InstallEventHandler(
                target,
                carbon_hotkey_handler,
                1,
                &raw const spec,
                std::ptr::null_mut(),
                &raw mut handler_ref,
            )
        };
        if install_status != 0 || handler_ref.is_null() {
            return vec![format!(
                "安装 macOS 全局热键处理器失败 (OSStatus={install_status})"
            )];
        }

        let entries = [
            (HotkeyAction::TogglePause, &ext.hotkey_toggle_pause),
            (HotkeyAction::NextWallpaper, &ext.hotkey_next_wallpaper),
        ];

        let mut errors = Vec::new();
        let mut seen_combos: HashSet<String> = HashSet::new();
        let mut hotkey_refs = Vec::new();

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
            let Some(vk) = hotkey_key_to_mac_vk(parsed.key) else {
                errors.push(format!(
                    "「{}」使用了当前 macOS 不支持的按键: {canonical}",
                    action.label()
                ));
                continue;
            };
            let mods = hotkey_modifiers_to_mac_flags(parsed);
            let hk_id = EventHotKeyID {
                signature: DOZEWALL_HOTKEY_SIGNATURE,
                id: action.numeric_id(),
            };
            let mut hk_ref: *mut c_void = std::ptr::null_mut();
            let status = unsafe {
                RegisterEventHotKey(vk, mods, hk_id, target, 0, &raw mut hk_ref)
            };
            if status == 0 && !hk_ref.is_null() {
                hotkey_refs.push(hk_ref);
            } else {
                errors.push(format!(
                    "「{}」({canonical}) 注册失败或已被其他软件占用 (OSStatus={status})",
                    action.label()
                ));
            }
        }

        if hotkey_refs.is_empty() {
            unsafe {
                let _ = RemoveEventHandler(handler_ref);
            }
            return errors;
        }

        CARBON_STATE.with(|cell| {
            let mut state = cell.borrow_mut();
            state.handler_ref = handler_ref;
            state.hotkey_refs = hotkey_refs;
        });

        errors
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_hotkey_keys_and_modifiers_to_macos_carbon_codes() {
        let p = ParsedHotkey::parse("Ctrl+Alt+Shift+P").unwrap();
        assert_eq!(hotkey_key_to_mac_vk(p.key), Some(0x23));
        assert_eq!(
            hotkey_modifiers_to_mac_flags(p),
            (1 << 12) | (1 << 11) | (1 << 9)
        );
        assert_eq!(hotkey_key_to_mac_vk(HotkeyKey::Letter('N')), Some(0x2D));
        assert_eq!(hotkey_key_to_mac_vk(HotkeyKey::Space), Some(0x31));
        assert_eq!(hotkey_key_to_mac_vk(HotkeyKey::Function(12)), Some(0x6F));
    }
}
