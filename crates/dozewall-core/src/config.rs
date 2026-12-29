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
/// - v1 -> v2：修复 v0.4.0 首次生成默认配置时 `show_tray_icon` 误落盘为 `false` 的问题；
/// - v2 -> v3：自动补充内置国内直连的「必应每日 4K 精选」官方源，并引入首次引导与远程更新偏好。
pub const CONFIG_SCHEMA_VERSION: u32 = 3;

/// 默认远程更新清单地址（指向 GitHub Releases 最新版自动生成的 `latest.json`）。
pub const DEFAULT_UPDATE_MANIFEST_URL: &str =
    "https://github.com/lufe12138/dozewall/releases/latest/download/latest.json";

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
    /// 缓存的文件 SHA-256 指纹（用于 WebDAV 多设备同步快速增量去重，不重复传输相同壁纸）。
    #[serde(default)]
    pub content_sha256: Option<String>,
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
    /// 微软必应每日 4K 超清官方壁纸接口（免 API Key、国内直连）。
    BingUhd,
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

/// 定时轮播范围模式：轮播全部本地壁纸库，或仅轮播用户勾选的精选清单。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaylistScope {
    /// 轮播「我的壁纸」中的全部可用壁纸（向下兼容老配置默认行为）。
    #[default]
    AllLibrary,
    /// 仅轮播用户在 `playlist_wallpaper_ids` 中主动勾选的壁纸。
    SelectedOnly,
}

/// 日夜 / 深浅色自动切换壁纸的触发模式（纯本地零联网、零定位隐私）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DayNightMode {
    /// 跟随操作系统深浅色外观自动切换（Windows 应用主题 / macOS 外观模式）。
    #[default]
    SystemTheme,
    /// 按本地时间段自动切换（如 07:00 日间 / 19:00 夜间）。
    Schedule,
}

/// 单条全局快捷键绑定配置（采用系统托管热键，绝不挂载全局键盘钩子）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyBinding {
    #[serde(default)]
    pub enabled: bool,
    /// 平台无关规范组合键文本（如 `"Ctrl+Alt+Shift+P"`）。
    #[serde(default)]
    pub shortcut: String,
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
    /// 轮播范围模式（全部本地库 或 仅轮播用户勾选的自选清单）。
    #[serde(default)]
    pub playlist_scope: PlaylistScope,
    /// 自选轮播清单中的本地壁纸库条目 ID 列表（仅当 `playlist_scope = SelectedOnly` 时生效）。
    #[serde(default)]
    pub playlist_wallpaper_ids: Vec<String>,
    /// 全局快捷键控制扩展是否启用（默认关闭，开启后仅注册系统托管热键）。
    #[serde(default)]
    pub hotkeys_enabled: bool,
    /// 快捷键：暂停 / 恢复动态壁纸。
    #[serde(default = "default_hotkey_toggle_pause")]
    pub hotkey_toggle_pause: HotkeyBinding,
    /// 快捷键：切换下一张本地壁纸。
    #[serde(default = "default_hotkey_next_wallpaper")]
    pub hotkey_next_wallpaper: HotkeyBinding,
    /// 快捷键：隐藏 / 显示桌面图标（仅 Windows 生效）。
    #[serde(default = "default_hotkey_toggle_icons")]
    pub hotkey_toggle_icons: HotkeyBinding,
    /// 日夜 / 深浅色自动切换壁纸扩展是否启用。
    #[serde(default)]
    pub daynight_enabled: bool,
    /// 日夜切换触发方式（跟随系统深浅色 或 按本地时间段）。
    #[serde(default)]
    pub daynight_mode: DayNightMode,
    /// 日间 / 浅色壁纸对应的本地库条目 ID。
    #[serde(default)]
    pub daynight_day_wallpaper_id: Option<String>,
    /// 夜间 / 深色壁纸对应的本地库条目 ID。
    #[serde(default)]
    pub daynight_night_wallpaper_id: Option<String>,
    /// 自定义时间段模式下的日间开始时间（自 00:00 起的分钟数，默认 07:00 = 420）。
    #[serde(default = "default_day_start_minutes")]
    pub daynight_day_start_minutes: u16,
    /// 自定义时间段模式下的夜间开始时间（自 00:00 起的分钟数，默认 19:00 = 1140）。
    #[serde(default = "default_night_start_minutes")]
    pub daynight_night_start_minutes: u16,
    /// 壁纸源与配置备份同步（WebDAV）扩展是否启用。
    #[serde(default)]
    pub sync_enabled: bool,
}

impl Default for ExtensionPreferences {
    fn default() -> Self {
        Self {
            playlist_enabled: false,
            playlist_interval_minutes: default_playlist_interval(),
            playlist_shuffle: true,
            playlist_scope: PlaylistScope::default(),
            playlist_wallpaper_ids: Vec::new(),
            hotkeys_enabled: false,
            hotkey_toggle_pause: default_hotkey_toggle_pause(),
            hotkey_next_wallpaper: default_hotkey_next_wallpaper(),
            hotkey_toggle_icons: default_hotkey_toggle_icons(),
            daynight_enabled: false,
            daynight_mode: DayNightMode::default(),
            daynight_day_wallpaper_id: None,
            daynight_night_wallpaper_id: None,
            daynight_day_start_minutes: default_day_start_minutes(),
            daynight_night_start_minutes: default_night_start_minutes(),
            sync_enabled: false,
        }
    }
}

/// 远程更新偏好设置（仅由按需打开的 `dozewall-ui` 读取与执行，常驻后台零网络占用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatePreferences {
    /// 打开管理中心时按需顺手检查新版本（每 24 小时最多检查一次，关闭窗口零后台轮询）。
    #[serde(default = "default_true")]
    pub auto_check_on_open: bool,
    /// 远程更新清单 `latest.json` 地址（默认 GitHub Releases，可替换为国内加速镜像地址）。
    #[serde(default = "default_update_manifest_url")]
    pub manifest_url: String,
    /// 上次自动检查更新的 Unix 秒级时间戳。
    #[serde(default)]
    pub last_checked_unix_secs: u64,
    /// 用户主动选择忽略的版本号（如 `"0.5.1"`）。
    #[serde(default)]
    pub skipped_version: Option<String>,
}

impl Default for UpdatePreferences {
    fn default() -> Self {
        Self {
            auto_check_on_open: true,
            manifest_url: default_update_manifest_url(),
            last_checked_unix_secs: 0,
            skipped_version: None,
        }
    }
}

/// WebDAV 多设备同步偏好设置（严格不包含密码：密码仅保存在操作系统凭据管理器中）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPreferences {
    /// WebDAV 服务器文件夹地址（如 `https://dav.jianguoyun.com/dav/DozeWall/`）。
    #[serde(default)]
    pub endpoint_url: String,
    /// WebDAV 登录用户名（如网盘账号邮箱）。
    #[serde(default)]
    pub username: String,
    /// 是否同步外观、省电策略与轮播偏好。
    #[serde(default = "default_true")]
    pub sync_settings: bool,
    /// 是否同步动态壁纸源订阅列表。
    #[serde(default = "default_true")]
    pub sync_sources: bool,
    /// 是否同步壁纸库元数据与增量去重壁纸文件。
    #[serde(default = "default_true")]
    pub sync_wallpapers: bool,
    /// 单份壁纸允许上传/下载同步的最大体积（MiB，`0` 表示不限制，默认 50 MiB 防网盘流量耗尽）。
    #[serde(default = "default_sync_max_file_mb")]
    pub max_file_size_mb: u32,
    /// 从云端拉取同步后，是否自动把云端记录的主屏壁纸应用到本机主屏（默认关闭，保护多设备独立桌面）。
    #[serde(default)]
    pub auto_apply_primary_wallpaper: bool,
    /// 打开管理界面时自动执行一次双向合并同步（带冷却保护，关闭窗口后零后台联网）。
    #[serde(default = "default_true")]
    pub auto_sync_on_open: bool,
    /// 本机修改设置、壁纸源或导入/删除壁纸后，防抖延时自动增量上传到云端。
    #[serde(default = "default_true")]
    pub auto_push_on_change: bool,
    /// 最近一次同步完成的 Unix 秒级时间戳。
    #[serde(default)]
    pub last_sync_unix_secs: u64,
    /// 最近一次同步结果摘要文本。
    #[serde(default)]
    pub last_sync_summary: String,
}

impl Default for SyncPreferences {
    fn default() -> Self {
        Self {
            endpoint_url: String::new(),
            username: String::new(),
            sync_settings: true,
            sync_sources: true,
            sync_wallpapers: true,
            max_file_size_mb: default_sync_max_file_mb(),
            auto_apply_primary_wallpaper: false,
            auto_sync_on_open: true,
            auto_push_on_change: true,
            last_sync_unix_secs: 0,
            last_sync_summary: String::new(),
        }
    }
}

/// Windows 本机桌面图标显隐偏好（仅本机生效，不参与跨设备 WebDAV 同步）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopIconPreferences {
    /// 是否保持隐藏 Windows 桌面图标（默认关闭）。
    #[serde(default)]
    pub hide_desktop_icons: bool,
    /// 是否启用「双击桌面空白处一键切换隐藏/显示桌面图标」（默认关闭，零额外监听开销）。
    #[serde(default)]
    pub double_click_toggle: bool,
    /// 退出 DozeWall 后台守护时，若图标由 DozeWall 隐藏，则自动恢复显示（默认开启）。
    #[serde(default = "default_true")]
    pub restore_on_exit: bool,
}

impl Default for DesktopIconPreferences {
    fn default() -> Self {
        Self {
            hide_desktop_icons: false,
            double_click_toggle: false,
            restore_on_exit: true,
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
    /// Windows 本机桌面图标显隐与双击切换偏好（不参与跨设备同步）。
    #[serde(default)]
    pub desktop_icons: DesktopIconPreferences,
    /// Windows 本机偏好：设置静态壁纸时是否顺便同步写入系统原生桌面壁纸，并在退出后台时自动还原（默认关闭，不参与跨设备同步）。
    #[serde(default)]
    pub sync_static_to_system_wallpaper: bool,
    /// 登录系统时是否静默自启后台。
    #[serde(default)]
    pub autostart_enabled: bool,
    /// 用户是否已完成（或跳过）首次启动轻引导。
    #[serde(default)]
    pub onboarding_completed: bool,
    /// 远程更新检查偏好与镜像地址。
    #[serde(default)]
    pub updates: UpdatePreferences,
    /// 用户自定义的壁纸存储目录（未设置时默认使用系统数据目录下的 `wallpapers/`）。
    #[serde(default)]
    pub custom_wallpapers_dir: Option<PathBuf>,
    /// WebDAV 多设备同步配置（不含任何密码）。
    #[serde(default)]
    pub sync: SyncPreferences,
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
            desktop_icons: DesktopIconPreferences::default(),
            sync_static_to_system_wallpaper: false,
            autostart_enabled: false,
            onboarding_completed: false,
            updates: UpdatePreferences::default(),
            custom_wallpapers_dir: None,
            sync: SyncPreferences::default(),
            local_library: Vec::new(),
            sources: default_sources(),
            extensions: ExtensionPreferences::default(),
        }
    }
}

fn default_sync_max_file_mb() -> u32 {
    50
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

fn default_day_start_minutes() -> u16 {
    7 * 60
}

fn default_night_start_minutes() -> u16 {
    19 * 60
}

fn default_hotkey_toggle_pause() -> HotkeyBinding {
    HotkeyBinding {
        enabled: true,
        shortcut: "Ctrl+Alt+Shift+P".to_string(),
    }
}

fn default_hotkey_next_wallpaper() -> HotkeyBinding {
    HotkeyBinding {
        enabled: true,
        shortcut: "Ctrl+Alt+Shift+N".to_string(),
    }
}

fn default_hotkey_toggle_icons() -> HotkeyBinding {
    HotkeyBinding {
        enabled: true,
        shortcut: "Ctrl+Alt+Shift+D".to_string(),
    }
}

fn default_update_manifest_url() -> String {
    DEFAULT_UPDATE_MANIFEST_URL.to_string()
}

/// 构造内置「必应每日 4K 精选」官方动态壁纸源配置。
pub fn builtin_bing_uhd_source() -> WallpaperSourceConfig {
    WallpaperSourceConfig {
        id: "src-bing-uhd".to_string(),
        name: "必应每日 4K 精选".to_string(),
        kind: WallpaperSourceKind::BingUhd,
        url: "https://cn.bing.com/HPImageArchive.aspx?format=js&idx=0&n=8&uhd=1&mkt=zh-CN"
            .to_string(),
        enabled: true,
        builtin: true,
    }
}

/// 内置默认动态壁纸源（用户可自由开关，也可随时添加任意第三方公开 JSON 清单地址）。
pub fn default_sources() -> Vec<WallpaperSourceConfig> {
    vec![
        builtin_bing_uhd_source(),
        WallpaperSourceConfig {
            id: "src-wallhaven".to_string(),
            name: "Wallhaven 精选 16:9".to_string(),
            kind: WallpaperSourceKind::Wallhaven,
            url: "https://wallhaven.cc/api/v1/search?purity=100&sorting=toplist&ratios=16x9"
                .to_string(),
            enabled: true,
            builtin: true,
        },
    ]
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

/// 远程更新安装包临时下载目录。
pub fn updates_download_dir() -> PathBuf {
    app_data_dir().join("updates")
}

/// 持久化滚动运行日志与导出诊断报告目录。
pub fn logs_dir() -> PathBuf {
    app_data_dir().join("logs")
}

impl AppConfig {
    /// 返回当前生效的壁纸存储目录（若用户自定义了有效路径则优先使用，否则回退默认目录）。
    pub fn effective_wallpapers_dir(&self) -> PathBuf {
        self.custom_wallpapers_dir
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
            .cloned()
            .unwrap_or_else(wallpapers_download_dir)
    }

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
        }
        if cfg.schema_version < 3 {
            if !cfg
                .sources
                .iter()
                .any(|s| s.id == "src-bing-uhd" || s.kind == WallpaperSourceKind::BingUhd)
            {
                cfg.sources.insert(0, builtin_bing_uhd_source());
            }
            if !cfg.displays.is_empty() || !cfg.local_library.is_empty() {
                cfg.onboarding_completed = true;
            }
            cfg.schema_version = CONFIG_SCHEMA_VERSION;
        }
        if cfg.updates.manifest_url.trim().is_empty() {
            cfg.updates.manifest_url = default_update_manifest_url();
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
            content_sha256: Some("abc123".to_string()),
        });

        cfg.custom_wallpapers_dir = Some(PathBuf::from("D:/MyWallpapers"));
        cfg.sync.endpoint_url = "https://dav.jianguoyun.com/dav/DozeWall/".to_string();
        cfg.sync.username = "user@example.com".to_string();
        cfg.desktop_icons = DesktopIconPreferences {
            hide_desktop_icons: true,
            double_click_toggle: true,
            restore_on_exit: false,
        };

        cfg.save_to_path(&path).expect("save config");
        let raw_json = fs::read_to_string(&path).expect("read json");
        assert!(!raw_json.contains("password"), "config.json 严禁出现明文密码字段");

        let loaded = AppConfig::load_from_path(&path).expect("load config");
        assert_eq!(loaded, cfg);
        assert_eq!(loaded.effective_wallpapers_dir(), PathBuf::from("D:/MyWallpapers"));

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
        assert!(!migrated.desktop_icons.hide_desktop_icons);
        assert!(!migrated.desktop_icons.double_click_toggle);
        assert!(migrated.desktop_icons.restore_on_exit);
        assert!(!migrated.sync_static_to_system_wallpaper);
        assert_eq!(migrated.extensions.daynight_mode, DayNightMode::SystemTheme);
        assert_eq!(migrated.extensions.playlist_scope, PlaylistScope::AllLibrary);
        assert!(migrated.extensions.playlist_wallpaper_ids.is_empty());
        assert_eq!(migrated.extensions.daynight_day_start_minutes, 420);
        assert_eq!(migrated.extensions.daynight_night_start_minutes, 1140);
        assert_eq!(
            migrated.extensions.hotkey_toggle_pause.shortcut,
            "Ctrl+Alt+Shift+P"
        );
        assert!(migrated.sync.auto_sync_on_open);
        assert!(migrated.sync.auto_push_on_change);

        // v3 下用户主动关闭托盘图标应严格保留，且自动补充必应每日 4K 源
        assert!(migrated
            .sources
            .iter()
            .any(|s| s.kind == WallpaperSourceKind::BingUhd));
        let mut v3_cfg = migrated;
        v3_cfg.ui.show_tray_icon = false;
        v3_cfg.save_to_path(&path).expect("save v3");
        let reloaded = AppConfig::load_from_path(&path).expect("reload v3");
        assert!(!reloaded.ui.show_tray_icon);
        assert_eq!(
            reloaded
                .sources
                .iter()
                .filter(|s| s.kind == WallpaperSourceKind::BingUhd)
                .count(),
            1
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
