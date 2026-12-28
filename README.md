<div align="center">
  <img src="apps/dozewall-ui/assets/logo_1a.png" alt="DozeWall Logo" width="96" height="96" />

  <h1>DozeWall</h1>

  <p>
    <strong>轻量、极低占用的跨平台静态与动态壁纸引擎（纯 Rust 打造）</strong><br />
    关闭界面即归零 · 后台守护常驻仅约 1.7 MB · 全屏游戏显存彻底归零
  </p>

  <p>
    <a href="https://github.com/lufe12138/dozewall/releases/latest">
      <img src="https://img.shields.io/github/v/release/lufe12138/dozewall?style=flat-square&color=006BE6&label=Release" alt="Latest Release" />
    </a>
    <img src="https://img.shields.io/badge/Platform-Windows%2010%2F11%20%7C%20macOS%20Apple%20Silicon-0078D4?style=flat-square" alt="Platform Windows and macOS" />
    <img src="https://img.shields.io/badge/Built%20with-Rust%202024-DEA584?style=flat-square" alt="Rust" />
    <img src="https://img.shields.io/badge/Daemon%20RAM-~1.7%20MB-0E683D?style=flat-square" alt="Daemon RAM" />
    <a href="LICENSE">
      <img src="https://img.shields.io/badge/License-MITNC--1.1-5B6370?style=flat-square" alt="License MITNC-1.1" />
    </a>
  </p>

  <p>
    <a href="#界面预览">界面预览</a> ·
    <a href="#核心特点">核心特点</a> ·
    <a href="#实测资源占用">实测资源占用</a> ·
    <a href="#下载与安装">下载与安装</a> ·
    <a href="#自定义动态壁纸源">自定义壁纸源</a> ·
    <a href="#开源协议">开源协议</a>
  </p>
</div>

---

## 界面预览

DozeWall 提供**高亮纯白 / 沉静深色 / 跟随系统**与 **6 种强调色**切换，关闭管理窗口后界面进程彻底退出（`0 MB`），仅由系统托盘中的纯原生后台静默接管壁纸。

<table>
  <tr>
    <td width="50%" align="center">
      <img src="docs/screenshots/library-light.webp" alt="DozeWall 壁纸库 - 高亮纯白主题" />
      <br /><sub><b>我的壁纸（高亮纯白主题）</b> · 多屏独立分配与一键应用</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/screenshots/library-dark.webp" alt="DozeWall 壁纸库 - 沉静深色主题" />
      <br /><sub><b>我的壁纸（沉静深色主题）</b> · 沉浸观感与统一纯色侧栏</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/screenshots/power-sleep.webp" alt="DozeWall 智能休眠与显存体检" />
      <br /><sub><b>智能休眠与资源体检</b> · 实时展示主守护内存、解码子进程与休眠日志</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/screenshots/webdav-sync.webp" alt="DozeWall WebDAV 多设备云端同步" />
      <br /><sub><b>WebDAV 多设备同步</b> · 手动同步三操作 + 自动折叠脱敏 + 按需自动触发</sub>
    </td>
  </tr>
</table>

<sub>预览图中的示例壁纸素材来自 NASA / Wikimedia Commons 公有领域及 CC BY 4.0（Serhio Magpie）公开作品，仅用于界面效果演示。</sub>

---

## 核心特点

- **双进程极致低占用，关闭管理界面即归零**
  - `dozewalld.exe`（纯原生 Rust 后台守护）：无浏览器内核、无常驻网络库，常驻专用内存仅约 **`1.7 MB`**，只负责壁纸守护与智能休眠。
  - `dozewall-ui.exe`（按需管理中心）：基于 Windows 系统内置 WebView2 渲染，**关闭窗口立刻彻底退出（`0 MB`）**，不在后台偷跑内存。
- **D3D11 零拷贝硬件直出 + 独立进程显存隔离**
  - 动态视频采用 Windows 原生 `IMFSourceReader + VideoProcessorBlt` 显卡硬件零拷贝管线，4K 动态壁纸实测 CPU 仅约 `0.3%`。
  - 视频解码独立运行在受 Windows 作业对象（Job Object）托管的子进程中；与主进程彻底隔离，不污染常驻内存，异常退出自动回收不残留孤儿进程。
- **智能遮挡暂停 & 全屏游戏 / 锁屏显存归零**
  - 按物理显示器硬件身份独立判定：单屏被普通窗口覆盖 ≥ 95% 自动冻结解码；全屏游戏、锁屏或开启系统省电模式时直接退出该屏解码子进程，**显存 100% 归还系统**，相邻未遮挡副屏不受影响。
- **兼容 Windows 10 / 11 及 Windows 11 24H2+ 桌面架构**
  - 自动探测系统桌面层级，同时支持传统顶层 `WorkerW` 与 Windows 11 24H2+ 新分层桌面结构，支持一键重新校准与退出后无痕恢复原系统壁纸。
- **原生高分屏托盘浮窗菜单**
  - 纯 Win32 抗锯齿绘制，实时同步软件明亮/深色主题与 6 种强调色，弹出零延迟、关闭即销毁，支持快速暂停、查看资源体检与一键退出。
- **开放动态壁纸源 & 自定义存储目录**
  - 内置 **必应每日 4K 精选**（国内直连免 Key）与 **Wallhaven 精选 16:9**，支持在扩展中心添加任意公开 **JSON 动态壁纸源**。
  - 支持自定义壁纸存储目录并自动跨盘迁移已有壁纸，封面预览缓存独立存放，避免占用 C 盘空间。
- **WebDAV 多设备配置与壁纸同步（关窗零后台联网）**
  - 兼容**坚果云、Alist、Nextcloud、群晖 / 威联通 NAS**，支持 **双向同步 / 上传到云端 / 从云端下载** 三大手动操作，以及 **打开界面自动合并（10 分钟冷却）+ 改动 5 秒延时自动上传** 双开关。
  - 壁纸按 **SHA-256 指纹** 增量去重并支持单文件体积上限保护；密码加密存入 **Windows 凭据管理器**（绝不写入配置文件），保存后服务器信息自动折叠并脱敏隐藏。
- **安全按需远程更新**
  - 独立更新引擎仅在打开管理中心时按需检查，安装包下载前强制核验 **SHA-256** 指纹，支持自定义国内镜像清单地址与安装版一键静默升级（升级完成自动重新打开管理中心）。

---

## 实测资源占用

> 测试环境：Windows 11 · `2560×1440` 显示器 · NVIDIA GeForce RTX 4060 Ti · 4K 动态视频壁纸（`3830×1900`）

| 运行场景 | 后台守护 `dozewalld` 内存 | 视频解码子进程 | 显卡显存占用 | 管理界面 `dozewall-ui` |
| :--- | :---: | :---: | :---: | :---: |
| **管理窗口关闭（静态壁纸 / 深度休眠 / 全屏游戏）** | **1.7 MiB** | 已退出（0） | **0.0 MiB** | **0 MB（已退出）** |
| **4K 动态壁纸播放中（D3D11 硬件零拷贝直出）** | **1.7 MiB** | 137.6 MiB（CPU ~0.3%） | 187.7 MiB | **0 MB（关窗即退）** |
| **桌面被窗口遮挡 ≥ 95%** | **1.7 MiB** | 自动冻结保帧（CPU ≈ 0%） | 保帧待命 | **0 MB（关窗即退）** |

### macOS Apple Silicon（M 系列芯片实测）

> 测试环境：macOS · Apple Silicon (`arm64`) · `2560×1440` 显示器 · Apple VideoToolbox 硬件零拷贝

| 运行场景 | 后台守护 `dozewalld` 内存（活动监视器口径） | 独立二进制体积 | 管理界面 `dozewall-ui` |
| :--- | :---: | :---: | :---: |
| **空载待机（含顶部菜单栏，不占 Dock）** | **6.3 ～ 11.8 MiB** | `1.1 MB`（DMG 整体仅 `3.1 MB`） | **0 MB（关窗即退）** |
| **2K 静态壁纸挂载中（CALayer 硬件合成）** | **15.6 MiB** | 同上 | **0 MB（关窗即退）** |
| **1080p 动态视频播放中（AVPlayerLayer 硬解）** | **16.4 MiB** | 同上 | **0 MB（关窗即退）** |

---

## 下载与安装

无需安装 Rust 环境，直接在 GitHub 右侧 [**Releases**](https://github.com/lufe12138/dozewall/releases/latest) 下载对应系统的最新版本：

### Windows 10 / 11（x86_64）

- **推荐安装版**：`DozeWall-Setup-x86_64.exe`
  - 免管理员权限安装至当前用户目录，自动创建快捷方式与可选开机自启，支持软件内一键静默更新与干净卸载。
- **免安装绿色版**：`dozewall-windows-x86_64.zip`
  - 解压后双击 `dozewall-ui.exe` 即可使用，同样支持检查更新与向导升级。

> **Windows 使用提示**：如果电脑正在运行 Wallpaper Engine、Lively Wallpaper 等其他动态壁纸软件，建议先退出它们，避免同时争抢 Windows 桌面夹层。

### macOS Apple Silicon（M1 / M2 / M3 / M4 系列）

- **推荐安装镜像**：`DozeWall-macos-arm64.dmg`（仅约 `3.1 MB`）
  - 双击打开镜像，将 `DozeWall.app` 拖入「应用程序」文件夹即可使用；
  - 同样提供免挂载归档 `DozeWall-macos-arm64.zip`。
- **首次打开提示处理**：本项目为个人开源发布，暂未购买苹果商业公证签名。如果系统提示“无法验证开发者”或“已损坏”，在终端运行一次下方命令清除下载隔离标记后即可正常打开：

```bash
xattr -cr /Applications/DozeWall.app
```

- **原生体验特点**：后台守护自动以菜单栏模式（`Accessory`）运行，不占 Dock 也不进 `Cmd+Tab`；窗口遮挡与全屏休眠**无需申请“屏幕录制”权限**；WebDAV 密码直接安全存入 macOS 系统钥匙串。

### 方式一：图形管理中心（推荐）

1. 双击桌面 **DozeWall** 快捷方式或 `dozewall-ui.exe`（自动拉起同版本后台守护并挂载右下角托盘图标）；
2. 首次启动通过 3 步轻引导快速确认显示器、开启开机静默自启与全屏游戏释放显存；
3. 应用壁纸后直接关闭管理窗口：界面进程立即彻底退出（`0 MB`），由纯原生后台守护在托盘静默运行。

### 方式二：拖拽或命令行直接投递

把本地图片或 MP4 视频拖到 `dozewalld.exe` 上，或在终端执行：

```powershell
# 默认静音播放（D3D11 零拷贝直出，并自动持久化当前屏幕配置）
.\dozewalld.exe "C:\你的视频路径\live_wallpaper.mp4"

# 静默恢复上次保存的各屏壁纸（开机自启默认参数）
.\dozewalld.exe --restore

# 指定音量、完整适应模式或目标显示器编号
.\dozewalld.exe "C:\你的视频路径\live_wallpaper.mp4" --volume 30 --fit --display 1
```

### 系统托盘快捷控制

- **左键双击托盘图标** 或 **右键 → 打开管理中心...**：按需打开 `dozewall-ui.exe`；
- **右键菜单**：一键暂停 / 恢复播放、查看实时内存与显存体检、切换省电与游戏释放策略、重新校准桌面层，或彻底退出并恢复原系统桌面。

---

## 自定义动态壁纸源

在管理中心 **「扩展中心 → 壁纸源与扩展」** 中，可以添加任意公开的 `https://` 或 `http://` JSON 清单地址（支持托管在 GitHub Pages、Cloudflare R2、个人站点或局域网 NAS）：

```json
{
  "version": 1,
  "items": [
    {
      "id": "aurora-4k",
      "title": "极光峡湾 4K",
      "kind": "video",
      "url": "https://example.com/wallpapers/aurora.mp4",
      "thumbnail_url": "https://example.com/wallpapers/aurora.webp",
      "resolution": "3840×2160",
      "size_bytes": 14200000,
      "fps": "60 FPS",
      "category": "nature",
      "author": "作者署名",
      "license": "CC0"
    }
  ]
}
```

- `kind` 支持 `"video"` 或 `"image"`；`category` 支持 `"nature"` / `"night"` / `"abstract"`；
- 同样兼容直接返回顶层 JSON 数组 `[ { ... } ]`；
- 单个动态源连接超时或返回异常时仅在源内提示，不影响本地壁纸库与其他正常源。

---

## 项目架构与路线图

核心逻辑与平台适配严格分层，高内聚低耦合，便于后续扩展 macOS 平台与按需插件：

- `crates/dozewall-core`：跨平台核心调度器、屏幕身份绑定、布局算法、IPC 协议与持久化配置
- `crates/dozewall-platform-win`：Windows 桌面夹层挂载（WorkerW / 24H2+）、D3D11 独立解码子进程、遮挡/游戏探测、系统凭据库与原生高分屏托盘菜单
- `crates/dozewall-platform-mac`：macOS Apple Silicon 原生桌面层挂载（`NSWindow` + `kCGDesktopWindowLevel`）、`AVQueuePlayer`/`AVPlayerLooper` VideoToolbox 硬解、免录屏权限遮挡探测、原生菜单栏、钥匙串与 `LaunchAgents` 自启
- `crates/dozewall-sources`：壁纸源插件抽象、内置必应 UHD 4K / Wallhaven / 自定义 JSON 源与安全流式下载器
- `crates/dozewall-sync`：SHA-256 增量去重 WebDAV 同步引擎（仅由 UI 按需调用，零后台常驻）
- `crates/dozewall-updater`：SHA-256 强制校验的按需远程更新引擎
- `apps/dozewalld`：纯原生极简后台守护进程（~1.7 MB，零网络依赖）
- `apps/dozewall-ui`：按需启动、关窗即退的现代桌面管理中心

深入设计文档：[工程协作总约 (AGENTS.md)](AGENTS.md) · [架构设计蓝图 (ARCHITECTURE.md)](docs/ARCHITECTURE.md) · [历史决策与排坑录 (DECISIONS.md)](docs/DECISIONS.md) · [代码与界面规范 (CODING_STANDARDS.md)](docs/CODING_STANDARDS.md) · [早期架构评审 (ARCHITECTURE_REVIEW.md)](docs/ARCHITECTURE_REVIEW.md)

### 开发进度

- [x] Windows 10 / 11（含 24H2+）桌面挂载与无痕退出恢复
- [x] D3D11 硬件零拷贝直出 + 作业对象隔离视频解码子进程（深度休眠显存严格归零）
- [x] 原生高分屏托盘菜单 + 明亮/深色双主题按需管理中心（关窗 0 MB）
- [x] 必应每日 4K / Wallhaven / 自定义 JSON 动态壁纸源
- [x] 自定义壁纸存储目录 + WebDAV 多设备同步（手动三操作 + 按需自动同步 + 折叠脱敏）
- [x] Inno Setup 免管理员安装器 + SHA-256 校验软件内静默更新
- [x] macOS Apple Silicon 平台适配（`NSWindow` 桌面层 + `AVPlayerLayer` 苹果硬件零拷贝 + 原生菜单栏 + `.app`/`.dmg` 自动打包）

---

## 开源协议

本项目采用 **[MIT + No Capture License (MITNC-1.1)](LICENSE)**（`SPDX-License-Identifier: LicenseRef-MITNC-1.1`），完整条款见根目录 [LICENSE](LICENSE) 文件。

- **对普通个人、开源社区与常规商业用户**：可免费使用、复制、修改、分发及商用（需保留版权声明与完整协议文本），与传统 MIT 协议保持一致；
- **No Capture 限制条款**：明确保留文本与数据挖掘（TDM）权利，禁止存在“不对称封锁公众科研/安全研究，或仅向受邀/VIP 群体封闭提供前沿能力”行为的 AI 实体及其爬虫/训练管线抓取或训练本项目内容；
- **合规说明**：因包含针对特定行为主体的排除条款，MITNC-1.1 属于 **源码可用协议（Source-Available License）**，不属于 OSI 定义的传统标准开源协议。
