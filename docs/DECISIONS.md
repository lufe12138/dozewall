# DozeWall 架构决策记录与实机排坑录（ADR & Postmortems）

本文档按时间顺序沉淀 DozeWall 从 `v0.1.0` 到 `v0.6.4` 的核心架构决策（ADR）以及在真实 Windows 硬件上踩过并彻底解决的工程坑，避免后续演进重蹈覆辙。

---

## 第一部分：核心架构决策记录（ADR）

### ADR-001：三进程按需隔离与系统原生 WebView2 选型（`v0.1.0` → `v0.4.0`）
- **背景**：主流动态壁纸软件（如基于 .NET/Electron 的常驻界面）日常内存往往在 200～350 MB；而纯 Win32/自绘做完整壁纸画廊、搜索、主题切换与配置管理开发维护成本过高。
- **决策**：
  - 后台守护 `dozewalld.exe` 纯原生 Rust 实现，零界面框架；
  - 管理中心 `dozewall-ui.exe` 使用 `tao + wry` 调用 Windows 系统内置 WebView2 渲染（零打包 Chromium，二进制仅 ~2 MB），且采用**“关窗即彻底退出”**策略（日常 0 MB）；
  - 前后台通过本地 Windows 命名管道 `\\.\pipe\dozewalld-v1` 的轻量 JSON 行协议通信。
- **收益**：既拥有精致现代的明亮/深色双主题界面，又把关窗后的常驻内存压到 **`1.7 MiB`**。

### ADR-002：稳定硬件屏幕身份解耦与单屏故障隔离（`v0.1.0-mvp1`）
- **背景**：2026-12-26 架构评审（见 [ARCHITECTURE_REVIEW.md](ARCHITECTURE_REVIEW.md)）指出按坐标序号绑定壁纸会在切换主屏时导致壁纸乱跳，且单屏恢复失败会拖垮其余屏幕、清除壁纸可能残余黑框。
- **决策**：
  - 将 `DisplayId` 改为 `QueryDisplayConfig` 硬件路径 `monitorDevicePath`，展示序号 `display_index` 仅用于 UI/CLI；
  - 引入三类分离状态（用户配置 / 目标运行态 / 实际资源态）；
  - 区分 `TaskbarCreated` 与 `WM_DISPLAYCHANGE`，引入单屏隔离恢复、有限次指数退避与休眠/清除销毁单屏窗口机制。

### ADR-003：静音视频切换至 D3D11 零拷贝硬件直出（`v0.2.4-mvp2`）
- **背景**：`v0.2.2` 首次跑通 `IMFMediaEngine` + `DirectComposition` 播放 4K MP4 时，RTX 4060 Ti 实测内存 172.4 MiB、专用显存 252.3 MiB、共享显存 129.9 MiB，缓冲较重。
- **决策**：对默认静音动态壁纸新增自研 D3D11 零拷贝管线（`crates/dozewall-platform-win/src/d3d_video.rs`：`IMFSourceReader + ID3D11VideoProcessorBlt + DXGI SwapChain`）；仅当用户设置音量 > 0 时回退至 `IMFMediaEngine`。
- **实测收益**：相同 4K 视频下，系统专用内存降至 150.1 MiB，专用显存降至 187.7 MiB，**共享显存从 129.9 MiB 骤降至 24.1 MiB（下降 81%）**，CPU 仅 0.3%。

### ADR-004：Job Object 托管独立视频解码子进程（`v0.3.1-mvp3`）
- **背景**：在 `v0.3.0` 真机实测中，尽管休眠时已经释放了 D3D11 对象，但 Windows 显卡驱动 DLL 和 Media Foundation 堆仍滞留在 `dozewalld` 进程工作集中，休眠后主进程内存仍停在 145.8 MiB。
- **决策**：将视频解码引擎剥离为按需启动的子进程 `dozewalld.exe --video-worker`，并由主守护通过 Windows `Job Object (JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)` 强绑定；单屏进入全屏游戏/锁屏深度休眠时直接退出该屏子进程。
- **实测收益**：RTX 4060 Ti 实机验证主守护 `dozewalld` 常驻内存骤降至 **`1.7 MiB`**，深度休眠时子进程退出、**显存严格归零（`0.0 MiB`）**，且主进程异常退出绝不残留孤儿解码进程。

### ADR-005：`dozewalld` 零网络边界（`v0.4.0` → `v0.6.4`）
- **背景**：随着动态壁纸源、远程更新与 WebDAV 多设备同步加入，若将网络栈放进后台守护，会显著增加常驻内存、引入后台定时请求耗电并消耗网盘 API 配额。
- **决策**：`dozewalld` 保持 100% 离线纯本地引擎；`dozewall-sources`、`dozewall-sync`、`dozewall-updater` 全部仅链接进按需启动的 `dozewall-ui`。自动更新检查（24 小时冷却）与自动 WebDAV 同步（开界面 10 分钟冷却 + 改动 5 秒防抖）均只在管理窗口开启期间按需运行，关窗即零联网。

### ADR-006：纯原生 Win32 高分屏托盘菜单（`v0.4.3-mvp4`）
- **背景**：系统原生 `TrackPopupMenu` 样式陈旧、与软件现代视觉脱节，而用 WebView 做托盘菜单会破坏 0 MB 关窗即退原则。
- **决策**：在 `crates/dozewall-platform-win/src/tray_menu.rs` 中用纯 Win32 离屏位图 + 距离场抗锯齿圆角绘制高分屏主题浮窗菜单，实时同步明亮/深色外观与 6 种强调色，弹出零延迟、失焦即销毁。

### ADR-007：壁纸源合规筛选准则（`v0.5.0`）
- **背景**：曾评估是否集成第三方壁纸站 `haowallpaper.com`，实测发现其接口返回体经过加密混淆（反爬机制）。
- **决策**：坚持不逆向、不绕过加密反爬站点，仅接入官方/公开合规源：内置 **必应每日 4K 精选（国内直连）** 与 **Wallhaven 公开 API**，并开放标准化公开 **JSON 清单协议** 供用户与社区自由扩展。

### ADR-008：封面缓存与壁纸存储分离 + SHA-256 增量 WebDAV 同步（`v0.6.0` / `v0.6.4`）
- **背景**：用户希望自定义壁纸保存盘符并跨多台设备同步，同时担心缩略图缓存同步冲突、密码泄露与信息暴露。
- **决策**：
  - 壁纸正文存入可自定义的 `wallpapers/` 目录（支持自动跨盘迁移），封面缓存留在 `%APPDATA%\DozeWall\cache\` 不参与同步（另一台设备按需自动重新生成）；
  - 壁纸按 SHA-256 指纹命名去重，支持单文件体积上限（默认 50 MB）防刷爆网盘月流量；
  - 密码仅存 Windows 凭据管理器，已保存的服务器配置卡片在界面中默认折叠并脱敏隐藏路径与邮箱；
  - 自动上传采用专用 `auto_push` 模式：保留本机最新设置，同时与云端壁纸/源清单并集融合，既不会把刚改完的本机开关覆盖回去，也不会丢失另一台设备新增的壁纸。

### ADR-009：免管理员 Inno Setup 安装器与 SHA-256 静默更新（`v0.5.0` / `v0.6.1`）
- **背景**：普通用户不希望每次升级都手动解压覆盖并重新配置开机自启，也不希望无故触发 UAC 管理员提权弹窗。
- **决策**：采用 Inno Setup 6（`PrivilegesRequired=lowest`）打包单用户安装器，GitHub Actions 自动生成 `DozeWall-Setup-x86_64.exe`、`dozewall-windows-x86_64.zip`、`SHA256SUMS.txt` 与 `latest.json`；安装器区分 `/SILENT`（软件内静默更新后自动重开管理中心）与 `/VERYSILENT`（静默部署不弹窗口）。

### ADR-010：协议切换为 MITNC-1.1（`v0.6.4+`）
- **背景**：项目希望保持对个人、开源社区和常规商业用户的自由使用权限，同时防范存在不对称科研封锁或 VIP 封闭门禁的 AI 实体抓取代码训练。
- **决策**：根目录引入完整 [MITNC-1.1](../LICENSE)（`LicenseRef-MITNC-1.1`），Cargo 工作区统一改为 `license-file = "LICENSE"`（兼容 Cargo 元数据规范），并在 README 中如实标明其源码可用（Source-Available）属性。

### ADR-011：macOS Apple Silicon 原生适配与双平台发行（`v0.7.0`）
- **背景**：项目完成 Windows 稳定闭环后启动 macOS 适配，目标聚焦 Apple Silicon（M 系列芯片），延续零浏览器打包、极低内存与免敏感权限原则。
- **决策**：
  - 新增 `crates/dozewall-platform-mac`，复用工作区已有的 `objc2 0.6 / 0.3.2` 绑定，零第三方重型解码库；
  - 桌面窗口层级取 `kCGDesktopWindowLevel + 1`（实测严格位于系统壁纸之上、桌面图标层 `DesktopIconWindow` 之下 19 级）；
  - 视频使用苹果原生 `AVQueuePlayer + AVPlayerLooper + AVPlayerLayer`（关闭防息屏锁），实测播放 1080p H.264 视频整进程 `phys_footprint` 仅 `16.4 MB`（苹果由系统级 `VTDecoderXPCService` 自动隔离硬件解码，无需自建额外视频子进程）；
  - `dozewall-ui` 在 macOS 自动注册标准 Edit 菜单确保 WKWebView 输入框支持 `Cmd+C/V/A`；
  - `scripts/build-macos-bundle.sh` 仅靠系统自带 `sips / iconutil / codesign / ditto / hdiutil` 输出 `3.1 MB` 的 `.dmg` 镜像并接入双平台 GitHub Actions 自动发布。

---

## 第二部分：实机排坑录（Hard-Won Bug Postmortems）

以下每一条均在真实 Windows 环境下踩中并定位修复，新增或重构相关模块时必须对照复查：

| 编号 | 现象与版本 | 根本原因 | 固化防线 |
| :--- | :--- | :--- | :--- |
| **PM-01** | `v0.2.1` 视频报错 `hr=0x80070002` 无法播放 | 传入字节流后误重复调用 `IMFMediaEngine::Load()` 清空了源，且路径编码未完整传 UTF-16 | 移除冗余 `Load()` 调用并规范宽字符路径；静音路径默认走 D3D11 零拷贝 |
| **PM-02** | `v0.3.0` 全屏游戏休眠后内存仍居高不下（145.8 MiB） | D3D11 / Media Foundation 驱动堆留在主进程内无法完全归还操作系统 | 剥离 `dozewalld --video-worker` 独立子进程 + Job Object，休眠直接退出子进程，主进程稳定 `1.7 MiB` |
| **PM-03** | `v0.4.1` 拉取 Wallhaven 报 `provider Rustls requires feature: rustls` | `ureq 3.x` 未开启 rustls 时默认仍尝试 Rustls Provider | 显式设置 `.tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls)...)` |
| **PM-04** | `v0.4.2` 报 `native-tls: unable to find any user-specified roots` | `ureq 3.x` 配置 `NativeTls` 时未指定 `RootCerts::PlatformVerifier` 且未接入系统代理 | 所有网络 crate 统一配置 `NativeTls + RootCerts::PlatformVerifier + Proxy::try_from_env()` 并开启 `win-system-proxy` |
| **PM-05** | `v0.4.1` 升级后托盘图标消失 | `UiPreferences` 派生了 `#[derive(Default)]` 导致 `show_tray_icon` 默认为 `false` 写进了旧配置 | 手写 `Default`（`show_tray_icon: true`），引入 `schema_version` v1→v2 迁移测试 |
| **PM-06** | `v0.4.2` 任务栏与 `.exe` 文件缺少应用图标、旧版守护滞留 | 未嵌入多尺寸 `.ico`、未同时设 `with_taskbar_icon`（64×64）与 `with_window_icon`（32×32），且 UI 启动未校验守护版本 | `winresource` 嵌入 5 尺寸 `dozewall.ico`（保留 `dozewalld.exe.manifest`），UI 启动自动检测并平滑升级旧版守护 |
| **PM-07** | `v0.6.1` 软件内静默更新后管理界面没有自动重开 | `installer/dozewall.iss` 的 `[Run]` 条目对 `dozewall-ui.exe` 加了 `skipifsilent` | 增加 Pascal 条件 `ShouldReopenUiAfterSilentUpdate`：`/SILENT` 自动重开 UI，仅 `/VERYSILENT` 保持无头 |
| **PM-08** | `v0.6.2` 填完 WebDAV 地址点「测试连接」地址被清空并报缺地址 | 点击按钮使输入框失焦，处理器在读取 `.value` 前先调用了 `renderSyncView()`，后者用空配置覆写了非聚焦输入框 | 彻底禁止 `render*()` 写输入框 `.value`；改为 `hydrate*()` 按需回填，点击先读值再更新态，页内常驻报错条 |
| **PM-09** | `v0.6.2` 审查发现非 WebDAV 网站可能假报连接成功 | `PROPFIND` 返回 405 时误跳入 `ensure_collection`，而 `ensure_collection` 把 `MKCOL 405` 当作“目录已存在”放行 | 拆出严格新建目录 `create_collection_strict`（仅 2xx 成功），`PROPFIND 405` 直接准确报错 |
| **PM-10** | `v0.6.3` WebDAV 测试报错 `PROPFIND not valid for HTTP version HTTP/1.1` | `ureq 3.6`（`ureq-proto`）默认关闭非标准 HTTP 方法，拦截了 `PROPFIND` 与 `MKCOL` | WebDAV 客户端启用 `.allow_non_standard_methods(true)`，并固化真实本地 HTTP/1.1 套接字全流程自动测试 |
| **PM-11** | 第三方透明顶栏工具（如 `deskglaze`）点击桌面后透明度变化 | Windows 顶栏监听活动窗口切换：点击桌面夹层时系统焦点切回桌面壳层窗口，属桌面层与第三方顶栏联动行为 | 保持承载子窗口 `WS_EX_NOACTIVATE` / 透传点击，不抢夺桌面焦点 |
| **PM-12** | `v0.7.6` Win11 24H2+/26H2 + AMD Radeon 780M 核显播 4K 视频卡顿、显存飙至 548 MB | `video_worker.rs` 早期保守写了 `!placement.needs_layered_child`，导致所有 Win11 24H2+ 机器绕过 D3D11 零拷贝、强制落入重型 `IMFMediaEngine`；且 `d3d_video.rs` 沿用 15.6ms 粗颗粒 `Condvar::wait_timeout`，同时回退告警仅打 `eprintln!` 丢失 | 全版本 Windows（含 24H2+ 分层子窗口）默认启用 D3D11 零拷贝（失败自动回退并写入持久 `WARN` 日志），帧率节拍升级为 Win10/11 单进程 `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`，显式关闭 AMD VideoProcessor 反交错/帧率变换后处理，诊断日志如实记录实际引擎 |
