//! 跨平台配置持久化与目录规划（原子写入，防断电/异常崩溃损坏配置文件）。
//!
//! 配置文件位置：
//! - Windows: `%APPDATA%\DozeWall\config.json`（回退至 `%USERPROFILE%\.dozewall\config.json`）
//! - macOS:   `~/Library/Application Support/DozeWall/config.json`
//! - Linux:   `$XDG_CONFIG_HOME/dozewall/config.json` 或 `~/.config/dozewall/config.json`

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::{DisplayId, PowerPolicy, WallpaperAsset};

/// 当前配置文件结构版本号（便于未来无痛平滑迁移）。
///
/// - v1 -> v2：修复 v0.4.0 首次生成默认配置时 `show_tray_icon` 误落盘为 `false` 的问题。
pub const CONFIG_SCHEMA_VERSION: u32 = 2;

/// 界面主题模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    System,
    #[default]
    Light,
    Dark,
}

/// 界面强调色方案。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccentColor {
    #[default]
    Blue,
    Purple,
    Pink,
    Green,
    Amber,
    Slate,
}

/// 界面外观偏好。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiPreferences {
    #[serde(default)]
    pub theme: ThemeMode,
    #[serde(default)]
    pub accent: AccentColor,
    #[serde(default = "default_true")]
    pub show_tray_icon: bool,
}

impl Default for UiPreferences {
    fn default() -> Self {
        Self {
            theme: ThemeMode::default(),
            accent: AccentColor::default(),
            show_tray_icon: true,
        }
    }
}

/// 本地壁纸库条目（支持用户本地导入与从动态社区源下载入库的壁纸）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalWallpaperItem {
    pub id: String,
    pub title: String,
    /// `"video"` 或 `"image"`
    pub kind: String,
    pub path: PathBuf,
    /// 可选的静态缩略图路径（用于视频或远程下载封面快速预览）。
    #[serde(default)]
    pub thumbnail_path: Option<PathBuf>,
    #[serde(default)]
    pub resolution: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub fps_label: String,
    #[serde(default)]
    pub source_name: String,
    /// 若来自社区动态源，保留其原始条目 ID 以便发现页直接识别“已入库”。
    #[serde(default)]
    pub remote_item_id: Option<String>,
}

/// 动态壁纸源的协议适配类型（高内聚低耦合扩展点）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WallpaperSourceKind {
    /// 通用公开 JSON 清单地址（任何个人或社区均可按统一 JSON 格式发布壁纸源）。
    #[default]
    JsonFeed,
    /// Wallhaven 公开 REST API 适配器。
    Wallhaven,
}

/// 单个动态壁纸源订阅配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WallpaperSourceConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub kind: WallpaperSourceKind,
    pub url: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub builtin: bool,
}

/// 可选功能扩展开关与参数（未勾选的扩展不加载、不占用后台资源）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionPreferences {
    /// 定时轮播换壁纸扩展是否启用。
    #[serde(default)]
    pub playlist_enabled: bool,
    /// 轮播切换间隔（分钟，默认 30 分钟）。
    #[serde(default = "default_playlist_interval")]
    pub playlist_interval_minutes: u32,
    /// 是否随机顺序轮播。
    #[serde(default = "default_true")]
    pub playlist_shuffle: bool,
    /// 预留扩展位：全局快捷键控制。
    #[serde(default)]
    pub hotkeys_enabled: bool,
    /// 预留扩展位：日出日落自动切换深浅壁纸。
    #[serde(default)]
    pub daynight_enabled: bool,
    /// 预留扩展位：壁纸源与配置备份同步。
    #[serde(default)]
    pub sync_enabled: bool,
}

impl Default for ExtensionPreferences {
    fn default() -> Self {
        Self {
            playlist_enabled: false,
            playlist_interval_minutes: default_playlist_interval(),
            playlist_shuffle: true,
            hotkeys_enabled: false,
            daynight_enabled: false,
            sync_enabled: false,
        }
    }
}

/// DozeWall 持久化主配置（由 `dozewalld` 与 `dozewall-ui` 共享读写）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// 按物理显示器硬件身份绑定的壁纸配置。
    #[serde(default)]
    pub displays: BTreeMap<DisplayId, WallpaperAsset>,
    /// 遮挡暂停、游戏释放显存与电池省电策略。
    #[serde(default)]
    pub power_policy: PowerPolicy,
    /// 外观主题与托盘偏好。
    #[serde(default)]
    pub ui: UiPreferences,
    /// 登录系统时是否静默自启后台守护。
    #[serde(default)]
    pub autostart_enabled: bool,
    /// 用户本地壁纸库索引。
    #[serde(default)]
    pub local_library: Vec<LocalWallpaperItem>,
    /// 已订阅的动态壁纸源列表。
    #[serde(default = "default_sources")]
    pub sources: Vec<WallpaperSourceConfig>,
    /// 按需启停的可选功能扩展配置。
    #[serde(default)]
    pub extensions: ExtensionPreferences,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            displays: BTreeMap::new(),
            power_policy: PowerPolicy::default(),
            ui: UiPreferences::default(),
            autostart_enabled: false,
            local_library: Vec::new(),
            sources: default_sources(),
            extensions: ExtensionPreferences::default(),
        }
    }
}

fn default_schema_version() -> u32 {
    CONFIG_SCHEMA_VERSION
}

fn default_true() -> bool {
    true
}

fn default_playlist_interval() -> u32 {
    30
}

/// 内置默认动态壁纸源（用户可自由开关，也可随时添加任意第三方公开 JSON 清单地址）。
pub fn default_sources() -> Vec<WallpaperSourceConfig> {
    vec![WallpaperSourceConfig {
        id: "src-wallhaven".to_string(),
        name: "Wallhaven 精选 16:9".to_string(),
        kind: WallpaperSourceKind::Wallhaven,
        url: "https://wallhaven.cc/api/v1/search?purity=100&sorting=toplist&ratios=16x9"
            .to_string(),
        enabled: true,
        builtin: true,
    }]
}

/// 返回当前系统下的 DozeWall 数据根目录。
pub fn app_data_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata).join("DozeWall");
        }
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            return PathBuf::from(profile).join(".dozewall");
        }
        PathBuf::from("DozeWall")
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("DozeWall");
        }
        PathBuf::from("DozeWall")
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            return PathBuf::from(xdg).join("dozewall");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(".config").join("dozewall");
        }
        PathBuf::from("dozewall")
    }
}

/// 默认配置文件路径。
pub fn default_config_path() -> PathBuf {
    app_data_dir().join("config.json")
}

/// 下载壁纸保存目录。
pub fn wallpapers_download_dir() -> PathBuf {
    app_data_dir().join("wallpapers")
}

/// 远程缩略图缓存目录。
pub fn thumbnail_cache_dir() -> PathBuf {
    app_data_dir().join("cache")
}

impl AppConfig {
    /// 从指定路径读取配置文件；若文件不存在则返回默认配置。
    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("读取配置文件失败 ({}): {e}", path.display()))?;
        let mut cfg: AppConfig = serde_json::from_str(&raw)
            .map_err(|e| format!("解析配置文件失败 ({}): {e}", path.display()))?;
        if cfg.schema_version < 2 {
            cfg.ui.show_tray_icon = true;
            cfg.schema_version = CONFIG_SCHEMA_VERSION;
        }
        Ok(cfg)
    }

    /// 以原子写入方式（写临时文件后重命名覆盖）保存配置文件，杜绝写入半截导致配置损坏。
    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建配置目录失败 ({}): {e}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("序列化配置失败: {e}"))?;
        let tmp_path = path.with_extension("json.tmp");
        fs::write(&tmp_path, json.as_bytes())
            .map_err(|e| format!("写入临时配置文件失败 ({}): {e}", tmp_path.display()))?;

        // Windows 上 rename 遇到目标文件已存在可能报错，先尝试 rename，失败则移除旧文件后重试
        if let Err(first_err) = fs::rename(&tmp_path, path) {
            if path.exists() {
                let _ = fs::remove_file(path);
                fs::rename(&tmp_path, path).map_err(|e| {
                    let _ = fs::remove_file(&tmp_path);
                    format!("覆盖配置文件失败 ({}): {e} (初始错误: {first_err})", path.display())
                })?;
            } else {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!("保存配置文件失败 ({}): {first_err}", path.display()));
            }
        }
        Ok(())
    }

    /// 读取默认路径配置（损坏或读取失败时回退默认配置避免阻断启动）。
    pub fn load_default_or_fallback() -> Self {
        Self::load_from_path(&default_config_path()).unwrap_or_default()
    }

    /// 保存到默认配置路径。
    pub fn save_default(&self) -> Result<(), String> {
        self.save_to_path(&default_config_path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ScaleMode, WallpaperKind};

    #[test]
    fn saves_and_reloads_app_config_atomically() {
        let dir = std::env::temp_dir().join(format!(
            "dozewall-cfg-test-{}",
            std::process::id()
        ));
        let path = dir.join("config.json");
        let _ = fs::remove_dir_all(&dir);

        let mut cfg = AppConfig::default();
        cfg.ui.theme = ThemeMode::Dark;
        cfg.ui.accent = AccentColor::Purple;
        cfg.autostart_enabled = true;
        cfg.extensions.playlist_enabled = true;
        cfg.extensions.playlist_interval_minutes = 60;
        cfg.displays.insert(
            DisplayId::new("win-path:monitor-1"),
            WallpaperAsset {
                path: PathBuf::from("C:/wall/demo.mp4"),
                kind: WallpaperKind::Video { volume_percent: 0 },
                scale_mode: ScaleMode::Fill,
            },
        );
        cfg.local_library.push(LocalWallpaperItem {
            id: "wp-1".to_string(),
            title: "Demo".to_string(),
            kind: "video".to_string(),
            path: PathBuf::from("C:/wall/demo.mp4"),
            thumbnail_path: None,
            resolution: "3840x2160".to_string(),
            size_bytes: 12_345_678,
            fps_label: "60 FPS".to_string(),
            source_name: "本地导入".to_string(),
            remote_item_id: None,
        });

        cfg.save_to_path(&path).expect("save config");
        let loaded = AppConfig::load_from_path(&path).expect("load config");
        assert_eq!(loaded, cfg);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_config_returns_sensible_defaults() {
        let path = std::env::temp_dir().join("dozewall-nonexistent-config-99999.json");
        let _ = fs::remove_file(&path);
        let cfg = AppConfig::load_from_path(&path).expect("load default");
        assert_eq!(cfg.schema_version, CONFIG_SCHEMA_VERSION);
        assert!(cfg.ui.show_tray_icon);
        assert!(!cfg.sources.is_empty());
        assert!(!cfg.extensions.playlist_enabled);
    }

    #[test]
    fn migrates_v1_tray_icon_default_and_preserves_v2_explicit_choice() {
        let dir = std::env::temp_dir().join(format!("dozewall-cfg-mig-{}", std::process::id()));
        let path = dir.join("config.json");
        let _ = fs::create_dir_all(&dir);

        // 模拟 v0.4.0 (schema v1) 误写为 false 的配置文件
        fs::write(
            &path,
            r#"{"schema_version":1,"ui":{"theme":"light","accent":"blue","show_tray_icon":false}}"#,
        )
        .expect("write v1");
        let migrated = AppConfig::load_from_path(&path).expect("load v1");
        assert_eq!(migrated.schema_version, CONFIG_SCHEMA_VERSION);
        assert!(migrated.ui.show_tray_icon);

        // v2 下用户主动关闭托盘图标应严格保留
        let mut v2_cfg = migrated;
        v2_cfg.ui.show_tray_icon = false;
        v2_cfg.save_to_path(&path).expect("save v2");
        let reloaded = AppConfig::load_from_path(&path).expect("reload v2");
        assert!(!reloaded.ui.show_tray_icon);

        let _ = fs::remove_dir_all(&dir);
    }
}
