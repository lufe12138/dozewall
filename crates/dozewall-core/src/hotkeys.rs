//! 跨平台全局快捷键标准动作、组合键解析与合法性校验（零平台依赖）。
//!
//! 规范组合键采用平台无关标准记法（如 `"Ctrl+Alt+Shift+P"`）：
//! - 必须至少包含 `Ctrl` / `Alt` / `Meta` 之一作为主键修饰符，绝不允许注册裸字母/空格劫持正常打字；
//! - Windows 与 macOS 平台层各自将 [`ParsedHotkey`] 映射为系统原生内核托管热键，不挂全局键盘钩子。

use std::fmt;

/// 全局快捷键支持的固定动作类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HotkeyAction {
    /// 一键暂停 / 恢复动态壁纸播放。
    TogglePause,
    /// 从本地壁纸库切换下一张壁纸。
    NextWallpaper,
    /// 一键隐藏 / 显示桌面图标（仅 Windows 生效）。
    ToggleDesktopIcons,
}

impl HotkeyAction {
    /// 返回面向中文用户的动作名称（用于冲突报错与运行日志）。
    pub fn label(self) -> &'static str {
        match self {
            Self::TogglePause => "暂停 / 恢复壁纸",
            Self::NextWallpaper => "切换下一张壁纸",
            Self::ToggleDesktopIcons => "隐藏 / 显示桌面图标",
        }
    }

    /// 跨平台唯一数字编号（供 Win32 `RegisterHotKey` 与 Carbon `EventHotKeyID` 复用）。
    pub fn numeric_id(self) -> u32 {
        match self {
            Self::TogglePause => 1,
            Self::NextWallpaper => 2,
            Self::ToggleDesktopIcons => 3,
        }
    }

    /// 从数字编号还原动作枚举。
    pub fn from_numeric_id(id: u32) -> Option<Self> {
        match id {
            1 => Some(Self::TogglePause),
            2 => Some(Self::NextWallpaper),
            3 => Some(Self::ToggleDesktopIcons),
            _ => None,
        }
    }
}

/// 支持绑定为全局热键的主按键集合。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HotkeyKey {
    Letter(char),
    Digit(char),
    Function(u8),
    Space,
    Up,
    Down,
    Left,
    Right,
}

impl HotkeyKey {
    pub fn canonical_name(self) -> String {
        match self {
            Self::Letter(c) | Self::Digit(c) => c.to_string(),
            Self::Function(n) => format!("F{n}"),
            Self::Space => "Space".to_string(),
            Self::Up => "Up".to_string(),
            Self::Down => "Down".to_string(),
            Self::Left => "Left".to_string(),
            Self::Right => "Right".to_string(),
        }
    }
}

/// 解析并校验通过后的跨平台组合键。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ParsedHotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
    pub key: HotkeyKey,
}

impl ParsedHotkey {
    /// 解析标准组合键字符串（如 `"Ctrl+Alt+Shift+P"`、`"Cmd+Option+N"`）。
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("快捷键不能为空".to_string());
        }

        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut meta = false;
        let mut key: Option<HotkeyKey> = None;

        for token in trimmed.split('+').map(str::trim).filter(|s| !s.is_empty()) {
            let upper = token.to_ascii_uppercase();
            match upper.as_str() {
                "CTRL" | "CONTROL" => ctrl = true,
                "ALT" | "OPTION" | "OPT" => alt = true,
                "SHIFT" => shift = true,
                "META" | "CMD" | "COMMAND" | "WIN" | "SUPER" => meta = true,
                _ => {
                    if key.is_some() {
                        return Err(format!("组合键不能包含多个主按键: {raw}"));
                    }
                    key = Some(parse_main_key(&upper)?);
                }
            }
        }

        let Some(main_key) = key else {
            return Err(format!("组合键缺少主按键（例如 P / N / F8）: {raw}"));
        };

        if !ctrl && !alt && !meta {
            return Err("为避免干扰日常打字，快捷键必须包含 Ctrl、Alt/Option 或 Cmd/Win 中的至少一个修饰键".to_string());
        }

        Ok(Self {
            ctrl,
            alt,
            shift,
            meta,
            key: main_key,
        })
    }

    /// 输出统一规范的组合键字符串（按 `Ctrl+Alt+Shift+Meta+Key` 排序，便于去重比对）。
    pub fn to_canonical_string(self) -> String {
        let mut parts: Vec<String> = Vec::with_capacity(5);
        if self.ctrl {
            parts.push("Ctrl".to_string());
        }
        if self.alt {
            parts.push("Alt".to_string());
        }
        if self.shift {
            parts.push("Shift".to_string());
        }
        if self.meta {
            parts.push("Meta".to_string());
        }
        parts.push(self.key.canonical_name());
        parts.join("+")
    }
}

impl fmt::Display for ParsedHotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_canonical_string())
    }
}

fn parse_main_key(upper: &str) -> Result<HotkeyKey, String> {
    if upper.len() == 1 {
        let ch = upper.chars().next().unwrap();
        if ch.is_ascii_uppercase() {
            return Ok(HotkeyKey::Letter(ch));
        }
        if ch.is_ascii_digit() {
            return Ok(HotkeyKey::Digit(ch));
        }
    }
    if let Some(num_str) = upper.strip_prefix('F')
        && let Ok(num) = num_str.parse::<u8>()
        && (1..=12).contains(&num)
    {
        return Ok(HotkeyKey::Function(num));
    }
    match upper {
        "SPACE" => Ok(HotkeyKey::Space),
        "UP" | "ARROWUP" => Ok(HotkeyKey::Up),
        "DOWN" | "ARROWDOWN" => Ok(HotkeyKey::Down),
        "LEFT" | "ARROWLEFT" => Ok(HotkeyKey::Left),
        "RIGHT" | "ARROWRIGHT" => Ok(HotkeyKey::Right),
        _ => Err(format!("不支持的主按键: {upper}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_normalizes_valid_shortcuts() {
        let parsed = ParsedHotkey::parse("shift + option + ctrl + p").expect("parse");
        assert_eq!(parsed.to_canonical_string(), "Ctrl+Alt+Shift+P");
        assert_eq!(parsed.key, HotkeyKey::Letter('P'));

        let fn_key = ParsedHotkey::parse("Cmd+F9").expect("parse fn");
        assert_eq!(fn_key.to_canonical_string(), "Meta+F9");
        assert_eq!(fn_key.key, HotkeyKey::Function(9));

        let arrow = ParsedHotkey::parse("Ctrl+Alt+ArrowRight").expect("parse arrow");
        assert_eq!(arrow.to_canonical_string(), "Ctrl+Alt+Right");
    }

    #[test]
    fn rejects_bare_keys_and_shift_only_shortcuts() {
        assert!(ParsedHotkey::parse("P").is_err());
        assert!(ParsedHotkey::parse("Shift+P").is_err());
        assert!(ParsedHotkey::parse("Ctrl+Alt").is_err());
        assert!(ParsedHotkey::parse("Ctrl+A+B").is_err());
        assert!(ParsedHotkey::parse("Ctrl+F13").is_err());
    }

    #[test]
    fn roundtrips_hotkey_action_numeric_ids() {
        for action in [
            HotkeyAction::TogglePause,
            HotkeyAction::NextWallpaper,
            HotkeyAction::ToggleDesktopIcons,
        ] {
            assert_eq!(HotkeyAction::from_numeric_id(action.numeric_id()), Some(action));
        }
        assert_eq!(HotkeyAction::from_numeric_id(99), None);
    }
}
