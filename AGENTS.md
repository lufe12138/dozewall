# DozeWall 工程开发与协作规范（AGENTS.md）

本文件是 **DozeWall** 仓库的最高优先级工程约束，面向所有人类开发者与 AI 编程助手。修改代码、设计新功能、修 Bug 或发版前必须先遵守本文件中的红线与约定；更详尽的架构图、历史决策与编码细则见 `docs/` 目录：

- 系统架构蓝图：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- 历史决策与实机排坑录（ADR）：[docs/DECISIONS.md](docs/DECISIONS.md)
- 代码编写与界面规范：[docs/CODING_STANDARDS.md](docs/CODING_STANDARDS.md)
- 早期架构评审基线：[docs/ARCHITECTURE_REVIEW.md](docs/ARCHITECTURE_REVIEW.md)

---

## 1. 不可妥协的架构红线（Non-Negotiable Invariants）

1. **后台守护 `dozewalld` 必须保持零网络、零浏览器内核、极低常驻内存（~1.7 MiB）**
   - `apps/dozewalld` 与 `crates/dozewall-core` **严禁**引入 HTTP 客户端、TLS、WebView 或远程业务依赖。
   - 所有联网能力（动态壁纸源 `dozewall-sources`、WebDAV 同步 `dozewall-sync`、远程更新 `dozewall-updater`）只能由按需运行的 `apps/dozewall-ui` 调用。
2. **管理界面 `dozewall-ui` 必须“关窗即彻底退出（0 MB）”**
   - 严禁改成“关闭窗口隐藏到后台常驻”。用户关闭管理窗口时必须退出 `dozewall-ui` 进程，由 `dozewalld` 在系统托盘接管壁纸。
3. **动态视频解码必须隔离在受 Job Object 托管的独立子进程**
   - 严禁把 D3D11 / Media Foundation 解码设备直接塞回常驻的 `dozewalld` 主进程（否则显存与驱动工作集在休眠后难以回落至 `1.7 MiB`）。
   - 视频解码必须通过 `dozewalld --video-worker` 子进程承载，并绑定 Windows `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`；全屏游戏或锁屏深度休眠时直接退出该屏子进程，确保显存严格归零且绝不残留孤儿进程。
4. **敏感凭据绝不落明文配置与日志**
   - WebDAV 密码或任何 Token **严禁**序列化进 `config.json`、`dozewall-sync.json`、IPC 日志、错误信息或 `Debug` 输出；必须走系统凭据库（`crates/dozewall-platform-win/src/credentials.rs`），`Debug` 实现必须脱敏为 `[REDACTED]`。
   - 已保存的 WebDAV 配置在界面中默认折叠并脱敏展示（隐藏完整路径与完整邮箱）。
5. **系统托盘菜单保持纯原生绘制**
   - 托盘右键菜单由 `crates/dozewall-platform-win/src/tray_menu.rs` 纯 Win32 高分屏抗锯齿绘制，关闭即销毁，严禁为托盘菜单常驻 WebView。
6. **HTTP / TLS 与 WebDAV 客户端强制配置**
   - `ureq 3.x` 必须启用 `features = ["native-tls-no-default", "win-system-proxy", ...]`，并显式配置：
     - `TlsProvider::NativeTls` + `RootCerts::PlatformVerifier`（复用系统根证书库）
     - `Proxy::try_from_env()`（自动识别系统代理）
   - WebDAV 客户端还必须配置 `.allow_non_standard_methods(true)`（否则 `PROPFIND` / `MKCOL` 会被 `ureq-proto` 拒绝）与 `.max_redirects(0)`（防止 Basic Auth 凭据跨主机泄露）。
7. **Windows 安装器编码与升级行为约定**
   - `installer/dozewall.iss` **必须保留 UTF-8 BOM（`0xEF 0xBB 0xBF`）**，否则英文版 GitHub Actions Windows Runner 编译出的中文安装界面会乱码。
   - `/SILENT`（软件内静默更新）完成后自动重开 `dozewall-ui.exe`；`/VERYSILENT`（无人值守部署）不弹出界面。
   - Windows 可执行文件嵌入多尺寸 `.ico` 时，必须确保 `apps/dozewalld/dozewalld.exe.manifest`（DPI 感知与 Win11 24H2 分层窗口清单）不被 `winresource` 覆盖丢失。
8. **严禁测试污染正式代码**
   - 禁止为了迁就测试在正式代码中添加仅供测试使用的构造方法、字段、开关或入口；临时调试代码提交前必须清理干净。
9. **协议元数据保持 MITNC-1.1**
   - 根 `Cargo.toml` 使用 `license-file = "LICENSE"`，各成员 crate 使用 `license-file.workspace = true`；不要改回 `license = "MIT"`。

---

## 2. 仓库模块边界与依赖方向

```text
apps/dozewalld            ──► dozewall-core + dozewall-platform-win / dozewall-platform-mac（零网络、零 WebView）
apps/dozewall-ui          ──► dozewall-core + 平台适配 crate +                              （按需启动、关窗即退）
                              dozewall-sources, dozewall-sync, dozewall-updater
crates/dozewall-core      ──► 纯跨平台模型/调度/配置/IPC（零平台 API、零网络）
crates/dozewall-platform-win ──► dozewall-core + Win32 / D3D11 / WIC / MF / 凭据库
crates/dozewall-platform-mac ──► dozewall-core + AppKit / CoreGraphics / AVFoundation / 钥匙串 / LaunchAgents
crates/dozewall-sources   ──► 壁纸源 Trait + 必应 UHD / Wallhaven / JSON 源 + 流式下载器
crates/dozewall-sync      ──► dozewall-core + SHA-256 去重 WebDAV 同步引擎
crates/dozewall-updater   ──► SHA-256 强校验跨平台远程更新引擎（Windows .exe + macOS .dmg）
```

- **新增前端界面代码**：位于 `apps/dozewall-ui/ui/`（纯原生 `index.html` / `styles.css` / `app.js`，零 Node 构建步骤，通过 `include_str!` 编译进单文件二进制）。
- **新增动态壁纸源**：在 `crates/dozewall-sources/src/` 实现 `WallpaperSourceAdapter` 并在 `crates/dozewall-core/src/config.rs` 注册枚举；**严禁逆向或绕过加密反爬站点**，只接入公开 API 或合规开放清单。
- **配置结构演进**：修改 `AppConfig` 及子结构体时，新增字段必须带 `#[serde(default)]`（或明确默认值函数），保证老版本 `config.json` 无损平滑升级，并补充反序列化兼容测试。

---

## 3. 核心工程原则与前端避坑要点

- **工程原则**：严格遵循 **KISS / YAGNI / DRY / SOLID**。优先最小可行改动，不为假想需求提前抽象；职责单一、错误路径显式处理。
- **前端表单数据流红线（`apps/dozewall-ui/ui/app.js`）**：
  - `render*()` 函数只负责把状态渲染为视觉元素，**严禁**在每次重渲染时用已保存配置覆写用户正在输入或未保存的 `<input>` 值。
  - 输入框回填只能由专门的 `hydrate*()` 函数在 `bootstrap()` 及显式保存成功后调用；按钮点击事件必须先读取输入框内容，再更新 loading 状态并触发重渲染。
  - 测试失败或同步失败时**绝不清空用户输入**，并在页面卡片内常驻显示完整可复制的报错文本；仅在保存或同步成功后清空敏感密码框。
- **多屏身份与状态模型**：
  - 永远使用稳定硬件 `DisplayId`（Windows 下为 `QueryDisplayConfig` `monitorDevicePath`）作为持久化键，绝不按易变的屏幕编号 `display_index` 存储配置。
  - 单屏加载或恢复失败必须隔离，不能中断兄弟屏幕；失败重试必须带有限次数指数退避。
- **中文交互文案规范**：
  - 面向用户的报错、状态提示和说明全部使用通俗简体中文，并尽量保留底层关键原因（例如 HTTP 状态码或原始传输错误）以便精准排障。

---

## 4. 提交与发版前强制验证清单

所有代码改动在提交前必须全部通过以下检查（按改动范围执行对应项，Rust 改动必跑全套）：

```bash
# 1. 前端脚本语法检查（改动 ui/app.js 时必跑）
node --check apps/dozewall-ui/ui/app.js

# 2. 更新并校验锁定依赖测试（Cargo.toml 改版本后先跑一次不带 --locked 刷新 Cargo.lock）
cargo test --workspace --locked

# 3. 本机目标与 Windows MSVC 交叉静态检查（零警告）
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --target x86_64-pc-windows-msvc -- -D warnings

# 4. 若改动了 installer/dozewall.iss，确认 UTF-8 BOM (ef bb bf) 仍存在
head -c 3 installer/dozewall.iss | xxd
```

### 发版流程要点

1. 同步更新根 `Cargo.toml` 的 `workspace.package.version` 与 `.github/workflows/release.yml` 中的 `latest.json` `notes` 文案；
2. 运行 `cargo test --workspace` 同步 `Cargo.lock`，再执行完整验证清单；
3. 提交 `main` 并打带注释的语义化标签 `vX.Y.Z`（如 `git tag -a v0.6.4 -m "..."`）推送触发 GitHub Actions；
4. 等待 Actions 构建全绿后，核验 GitHub Release 双平台资产（`DozeWall-Setup-x86_64.exe`、`dozewall-windows-x86_64.zip`、`DozeWall-macos-arm64.dmg`、`DozeWall-macos-arm64.zip`、`latest.json`、`SHA256SUMS.txt`）与线上 `latest.json` 版本号无误后再通知用户升级。
