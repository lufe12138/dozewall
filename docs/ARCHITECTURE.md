# DozeWall 架构设计蓝图（v0.6.4 生产基线）

> 相关工程文档：
> - 项目开发红线与协作总约：[AGENTS.md](../AGENTS.md)
> - 历史架构决策与实机排坑录：[docs/DECISIONS.md](DECISIONS.md)
> - 代码编写与前端界面规范：[docs/CODING_STANDARDS.md](CODING_STANDARDS.md)
> - 早期架构评审基线（2026-12-26 历史档案）：[docs/ARCHITECTURE_REVIEW.md](ARCHITECTURE_REVIEW.md)

DozeWall 是用纯 Rust（Edition 2024）打造的轻量、极低占用静态与动态壁纸引擎（现阶段聚焦 Windows 10/11，macOS 架构接口已预留）。核心设计理念是**“三进程按需隔离 + 后台零网络零 WebView + 系统原生硬件直出”**。

---

## 一、三进程运行时架构与内存预算

DozeWall 在运行时拆分为三个职责严格隔离的进程形态，确保用户关闭界面后日常占用接近于零：

```mermaid
flowchart TD
    UI["apps/dozewall-ui (dozewall-ui.exe)\n系统原生 WebView2 管理中心\n按需启动，关闭窗口即彻底退出 (0 MB)"]
    Net["联网业务模块 (仅链接至 dozewall-ui)\ndozewall-sources / dozewall-sync / dozewall-updater"]
    Daemon["apps/dozewalld (dozewalld.exe)\n常驻后台守护进程 (~1.7 MiB PWS)\n零网络 / 零 WebView / 纯 Win32 托盘"]
    Worker["dozewalld.exe --video-worker\n受 Windows Job Object 托管的独立解码子进程\nD3D11 零拷贝硬解，深度休眠即退出 (显存 0.0 MiB)"]

    UI --> Net
    UI <-->|"Windows 命名管道 \\.\pipe\dozewalld-v1 (JSON 行协议)"| Daemon
    Daemon <-->|"匿名管道控制流 + Job Object 强绑定"| Worker
```

### 实测资源基线（RTX 4060 Ti · `2560×1440` · `3830×1900` 4K 动态视频）

| 运行状态 | `dozewalld` 主守护专用工作集 | `video-worker` 子进程内存 | 显卡专用 / 共享显存 | `dozewall-ui` 管理界面 |
| :--- | :---: | :---: | :---: | :---: |
| **深度休眠（全屏游戏 / 锁屏）** | **1.7 MiB** | 已退出（0） | **0.0 / 0.0 MiB** | **0 MB（已退出）** |
| **4K 动态壁纸播放中（静音 D3D11 直出）** | **1.7 MiB** | 137.6 MiB（CPU ~0.3%） | 187.7 / 34.7 MiB | **0 MB（关窗即退）** |
| **单屏被普通窗口遮挡 ≥ 95%** | **1.7 MiB** | 冻结解码保帧（CPU ≈ 0%） | 保帧待命 | **0 MB（关窗即退）** |
| **静态图片壁纸（WIC 原生缩放）** | ~14 MiB（含 2K 位图） | 不启动（0） | **0.0 MiB** | **0 MB（关窗即退）** |

---

## 二、7 个 Workspace Crate 的职责与依赖边界

```mermaid
flowchart LR
    Core["crates/dozewall-core\n跨平台模型 / 调度 / 布局 / IPC / 配置"]
    Win["crates/dozewall-platform-win\n桌面挂载 / D3D11 / WIC / 探针 / 托盘 / 凭据"]
    Sources["crates/dozewall-sources\n壁纸源插件 / 必应 4K / Wallhaven / JSON / 下载器"]
    Sync["crates/dozewall-sync\nSHA-256 增量去重 WebDAV 同步引擎"]
    Updater["crates/dozewall-updater\nSHA-256 强校验按需远程更新"]
    Daemon["apps/dozewalld\n常驻守护 + 视频解码子进程入口"]
    UI["apps/dozewall-ui\n按需管理中心 + 原生 WebView2 宿主"]

    Win --> Core
    Sync --> Core
    Daemon --> Core
    Daemon --> Win
    UI --> Core
    UI --> Win
    UI --> Sources
    UI --> Sync
    UI --> Updater
```

| 模块路径 | 核心职责 | 严禁越界事项 |
| :--- | :--- | :--- |
| `crates/dozewall-core` | 硬件屏幕身份 `DisplayId`、三级节能调度 `WallpaperCoordinator`、`ScreenSlot` 状态机、缩放裁切几何计算、`AppConfig` 原子落盘、本地 IPC 协议定义 | 严禁依赖 Win32/Cocoa/HTTP/UI 任何平台或网络库 |
| `crates/dozewall-platform-win` | Windows 10/11 & 24H2+ 桌面挂载、WIC 静态图、D3D11 零拷贝视频子进程、分屏网格遮挡/全屏游戏探测、纯 Win32 高分屏托盘菜单、命名管道通信、开机自启与系统凭据管理器 | 严禁引入浏览器内核或网络下载逻辑 |
| `crates/dozewall-sources` | `WallpaperSourceAdapter` 插件抽象、内置必应每日 4K、Wallhaven 精选、自定义公开 JSON 清单源、安全流式下载器 | 严禁逆向加密反爬站点；必须通过系统根证书库与代理联网 |
| `crates/dozewall-sync` | 兼容坚果云/Alist/Nextcloud/NAS 的 WebDAV 传输层、SHA-256 流式指纹去重、双向/上传/下载/防抖自动推送合并引擎 | 严禁持久化或打印密码；严禁跟随自动 HTTP 重定向 |
| `crates/dozewall-updater` | 拉取 `latest.json` 清单、语义化版本比对、流式下载安装器并强制 SHA-256 恒定时间比对、拉起 `/SILENT` 或向导安装 | 仅允许 HTTPS 更新源；仅由 UI 按需调用 |
| `apps/dozewalld` | 极简后台守护主循环、托盘事件、命名管道服务端、定时轮播、以及 `--video-worker` 子进程入口 | 严禁链接任何网络或 WebView 依赖 |
| `apps/dozewall-ui` | `tao + wry` 原生窗口宿主、安全本地媒体白名单流（支持 HTTP Range 视频首帧）、壁纸目录跨盘迁移、内置 `index.html/styles.css/app.js` 零构建前端 | 关闭窗口必须退出进程，不得驻留托盘 |

---

## 三、核心架构不变量与关键子系统

### 1. 稳定硬件屏幕身份与展示编号分离
- **持久化身份 `DisplayId`**：Windows 端通过 `QueryDisplayConfig` 提取物理显示器的 `monitorDevicePath`，作为 `AppConfig.displays` 的主键。调换主副屏、改变排列坐标、拔插扩展坞离线后重连，壁纸始终跟随物理设备且不被其他屏幕错位继承。
- **展示编号 `display_index`**：按主屏优先和物理坐标生成的 `1, 2, ...` 友好序号，仅供界面展示与命令行 `--display` 使用。

### 2. 每屏三类状态模型与单屏故障隔离
- 每块屏幕独立维护：**用户期望配置（`desired_wallpaper`）**、**目标节能态（`target_state`：`Playing` / `PausedKeepFrame` / `SuspendedZeroVram`）**、**实际资源态（`resource_state`：`Released` / `Loading` / `Ready` / `Failed`）**。
- 严格区分 **Explorer 重启（`TaskbarCreated` → 全量重建窗口）** 与 **显示拓扑变更（`WM_DISPLAYCHANGE` → 保留仍有效的窗口仅调位置）**。
- 单屏失败绝不阻断兄弟屏幕恢复；失败屏幕进入有限次指数退避（冷却 `1 → 2 → 4` 轮，上限 `3` 次），杜绝损坏素材引发死循环。

### 3. Windows 桌面夹层挂载与单屏窗口生命周期
- **双模式自动探测**（`desktop_host.rs`）：向 `Progman` 发送 `0x052C` 后，自动识别 Windows 11 24H2+ 新分层架构（携带 `dozewalld.exe.manifest` 启用分层子窗口挂入 `Progman` 且排在 `SHELLDLL_DefView` 正下方）或传统顶层 `WorkerW` 模式（Win10 / Win11 23H2）。
- **杜绝黑框遮挡底图**：进入 `SuspendedZeroVram`（全屏游戏/锁屏）、单屏清除壁纸或退出后台时，必须释放该屏渲染资源并**销毁承载子窗口**，保证露出系统原生底图。

### 4. 视频播放双引擎与子进程隔离
- **静音动态壁纸（默认主路径）**：使用 D3D11 零拷贝直出（`d3d_video.rs`：`IMFSourceReader + ID3D11VideoProcessorBlt + DXGI SwapChain`），运行在 `video_worker.rs` 启动的独立 `dozewalld.exe --video-worker` 子进程内，实测比默认 MediaEngine 节省约 80% 共享显存且退出即由内核 100% 回收显存。
- **有声视频回退路径**：当用户为某屏开启音量（`volume_percent > 0`）时，自动使用 `IMFMediaEngine + DirectComposition`（`mf_video.rs`）以支持硬件音画同步播放，同样受独立子进程隔离保护。

### 5. 原生高分屏托盘菜单（`tray_menu.rs`）
- 纯 Win32 离屏 DIB 渲染 + 距离场（SDF）抗锯齿圆角阴影 + Per-Monitor V2 HiDPI 缩放，点击托盘即时创建、失焦或点击菜单项立即销毁，零常驻负担；实时同步 `config.ui` 的明亮/深色外观与 6 种强调色。

### 6. 存储分离、凭据安全与 WebDAV 多设备同步
- **目录职责分离**：用户下载/导入/同步的壁纸正文存放在可自定义位置的 `wallpapers/` 目录（支持在 UI 中一键更换目录并自动跨盘迁移，实时更新 `local_library` 与 `displays` 路径）；缩略图封面与临时下载缓存独立留在 `%APPDATA%\DozeWall\cache\`，不参与云端同步。
- **零明文密码**：WebDAV 密码只保存在操作系统凭据管理器（Windows Credential Manager，目标名 `DozeWall:WebDAV`；macOS 预留 Keychain），`config.json` 与云端 `dozewall-sync.json` 永不存储密码。
- **同步策略矩阵**：
  - 手动三大操作：**双向同步（`bidirectional`）**、**上传到云端（`push_only`）**、**从云端下载（`pull_only`）**；
  - 界面期按需自动同步（可独立开关，关窗即停）：**打开管理界面自动双向同步（10 分钟冷却）** 与 **本机改动后 5 秒防抖自动增量上传（`auto_push`，保留本机最新设置并与云端壁纸/源清单并集融合）**。

### 7. 远程更新与 Windows 安装交付
- **安装器**：Inno Setup 6（`installer/dozewall.iss`，保留 UTF-8 BOM）免管理员权限安装到当前用户目录。
- **安全更新**：`dozewall-updater` 打开管理中心时最多每 24 小时按需检查一次 `latest.json`（支持自定义镜像地址），下载安装包后先流式核验 SHA-256，校验通过后优雅关闭 `dozewalld` 并拉起 `/SILENT` 覆盖安装，安装完成后自动重开 `dozewall-ui.exe`（`/VERYSILENT` 保持无头）。

---

## 四、Windows 与 macOS 双平台实现对照表

| 核心接口 / 能力 | Windows 实现（`dozewall-platform-win`） | macOS Apple Silicon 实现（`dozewall-platform-mac`） |
| :--- | :--- | :--- |
| 稳定屏幕身份 `DisplayId` | `QueryDisplayConfig` `monitorDevicePath` | `CGDisplayCreateUUIDFromDisplayID` (`mac-uuid:...`) |
| 桌面图层挂载 `DesktopLayerHost` | `Progman` / `WorkerW` 24H2 双模式 | 无边框 `NSWindow`（`kCGDesktopWindowLevel + 1`，全 Space 固定 + 鼠标穿透） |
| 视频/静态渲染 `WallpaperRenderer` | WIC / D3D11 零拷贝隔离解码子进程 | `NSImage` + `CALayer` / `AVQueuePlayer + AVPlayerLooper + AVPlayerLayer`（VideoToolbox 硬解） |
| 遮挡与休眠探测 `EnvironmentProbe` | `EnumWindows` 分屏网格 + 全屏游戏 + 节电/锁屏 | 免录屏权限 `CGWindowListCopyWindowInfo` 分屏网格 + 锁屏通知 + `isLowPowerModeEnabled` |
| 本地进程通信 | Windows Named Pipe（`\\.\pipe\dozewalld-v1`） | Unix Domain Socket（`~/Library/Application Support/DozeWall/dozewalld-v1.sock`）+ 主队列唤醒 |
| 系统凭据存储 | Windows Credential Manager (`CredWriteW` / `CredReadW`) | macOS Keychain（`/usr/bin/security` 登录钥匙串） |
| 托盘与自启 | 纯 Win32 托盘浮窗 + `HKCU\...\Run` | 原生 `NSStatusBar` + `NSMenu`（`Accessory` 无 Dock）+ `~/Library/LaunchAgents/` |
