# DozeWall 代码编写与界面开发规范

本规范沉淀自 DozeWall 从 `v0.1.0` 到 `v0.6.4` 的工程实践，配合根目录 [AGENTS.md](../AGENTS.md) 一起使用。

---

## 一、通用工程准则

1. **KISS / YAGNI / DRY / SOLID**：
   - 优先最小可行改动，不为“以后也许会用到”的假想场景提前堆砌抽象层。
   - 重复出现的真实逻辑应抽取成高内聚辅助函数（如 `format_transport_error`、`hydrateSyncFormInputs`），但禁止把两个语义不同的路径强行揉成一个开关参数。
2. **严禁测试污染正式代码**：
   - 不允许在正式模块里增加仅供测试调用的构造方法、重载、字段、特性开关或隐藏入口。
   - 单元测试统一写在 `#[cfg(test)] mod tests` 内，测试涉及网络协议或文件系统时优先使用本地回环 `TcpListener` 与带进程 ID 隔离的临时目录，并在测试结束时清理临时文件。
3. **显式、可操作的错误处理**：
   - 面向用户的错误消息必须使用通俗简体中文解释原因与建议动作，同时保留底层关键诊断信息（如 HTTP 状态码、跳转 `Location`、原始传输错误），禁止吞掉错误或只返回模糊的“操作失败”。

---

## 二、Rust 后端与跨平台编码规范

### 1. 模块边界与依赖卫生
- **零网络红线**：`crates/dozewall-core` 与 `apps/dozewalld` 不得引入 `ureq`、`wry`、`tao` 或任意网络/UI 依赖；每次新增依赖前先确认目标 crate 是否会被 `dozewalld` 传递依赖。
- **跨平台编译纪律**：`crates/dozewall-platform-win` 对非 Windows 目标必须提供干净的 `#[cfg(not(target_os = "windows"))]` 桩实现，确保在 macOS/Linux 上也能执行完整的 `cargo test --workspace` 与 `cargo clippy --workspace --all-targets -- -D warnings`。

### 2. 配置演化与持久化安全
- `AppConfig` 及其所有子结构体新增字段时，**必须**添加 `#[serde(default)]` 或 `#[serde(default = "default_...")]`，确保旧版 `config.json` 升级后反序列化不报错且默认值符合预期。
- 若曾因遗漏默认值导致旧 schema 写入错误状态（如 v1 `show_tray_icon` 历史问题），必须通过递增 `CONFIG_SCHEMA_VERSION` 并在 `AppConfig::load_from_path` 中做幂等迁移修复，同时补充迁移单元测试。
- 配置文件落盘必须采用“写临时文件 → 刷盘 → 原子替换”策略，防止断电或崩溃导致配置损坏。

### 3. 网络请求与安全编码
- **TLS 与代理**：所有 `ureq 3.x` 客户端必须使用 `TlsProvider::NativeTls` + `RootCerts::PlatformVerifier` + `Proxy::try_from_env()`，确保兼容企业代理、系统代理与自建 NAS 安装的系统受信任自签名证书。
- **URL 与路径防注入**：
  - 外部下载 URL 必须校验协议白名单（更新器强制 `https://`；动态源与局域网 WebDAV 允许 `https://` / `http://`），拒绝 `file://`、`ftp://` 与控制字符。
  - 从远端文件名或 ID 拼接本地保存路径时，必须做路径穿越净化（剔除 `..`、`/`、`\` 与非法字符），防止写出目标目录之外。
  - HTTP 请求包含非 ASCII 路径（例如中文 WebDAV 目录名）时，保留给用户展示的原始 UTF-8 URL，仅在实际构造请求 URI 时对非 ASCII 字节做百分号编码。
- **凭据脱敏**：
  - 任何承载密码、Token 或认证头的结构体必须手工实现 `fmt::Debug`，将敏感字段替换为 `"[REDACTED]"`。
  - 任何自动重定向（3xx）在携带 `Authorization` 头的客户端（如 WebDAV）必须设 `.max_redirects(0)`。
- **完整性校验**：下载可执行安装器或同步壁纸文件必须流式落盘到 `.part` 临时文件、边写边算 SHA-256、用恒定时间比对校验通过后再原子重命名；校验失败立即删除 `.part`。

### 4. `unsafe` 与 Win32 资源管理
- 将 Win32 / COM / D3D11 的 `unsafe` 调用收口在 `crates/dozewall-platform-win` 内部最小私有函数中，对外暴露纯安全 Rust 接口。
- 所有 Win32 句柄（`HWND`、`HICON`、`HBITMAP`、`HANDLE`）与凭据缓冲（`CredFree`）必须采用 RAII 守卫或明确配对释放，确保异常返回路径不泄漏句柄。
- D3D11 与视频线程退出时，必须先发停止信号并 `join` 解码线程，再按“SwapChain / VideoProcessor → DeviceContext → Device → 窗口”的逆序释放，且核心解码运行在 Job Object 子进程中兜底回收。

---

## 三、原生 WebView 前端规范（`apps/dozewall-ui/ui/`）

DozeWall 管理界面采用**零构建工具、零外部框架**的纯原生 HTML / CSS / ES2020 JS，编译时直接嵌入单文件二进制，保持体积小、启动快、零依赖脆弱性。

### 1. 状态与表单数据流规范（核心避坑点）
- **渲染与输入解耦**：`render*()` 函数只负责把 `state` 同步到展示型 DOM、按钮禁用态、开关与徽章，**绝对禁止**在 `render*()` 中覆盖用户正在输入或未保存的文本输入框 `.value`。
- **显式回填原则**：仅通过独立的 `hydrate*()` 函数在 `bootstrap()` 首次加载、以及用户点击「保存」/「恢复默认」/「同步成功」等显式提交动作**成功后**回填表单。
- **先取值后改状态**：任何点击按钮触发异步请求的处理器，必须**先读取输入框当前值保存到局部变量**，再设置 `loading = true` 并调用 `render*()`。
- **不提前清空输入与密码保护**：
  - 「测试连接」或任何操作失败时，必须完整保留地址、账号和密码输入，方便用户核对报错并修改重测；
  - 仅在「保存配置」或「同步成功」后清空敏感密码框；
  - 已保存的服务器信息默认折叠，并在摘要中做隐私脱敏（仅展示主机名与掩码用户名，隐藏完整路径与邮箱）。

### 2. 安全、主题与交互规范
- **XSS 防护**：拼接 `innerHTML` 时，所有动态文本（壁纸标题、文件名、显示器名、错误文案、远端源数据）必须经过 `escapeHtml()`；纯文本更新优先直接用 `.textContent`。
- **双主题视觉令牌**：新增样式一律使用 `styles.css` 顶部的语义 CSS 变量（`--bg-canvas`、`--bg-plate`、`--bg-elevated`、`--text-primary`、`--border-divider`、`--accent`、`--green`、`--red` 等），严禁硬编码浅色/深色专属像素色值导致另一主题下对比度失衡。
- **报错持久可读**：涉及网络配置、同步失败等需要用户核对细节的反馈，不能只靠 2 秒消失的底部 Toast；必须在对应操作卡片内提供常驻、支持鼠标选中复制（`user-select: text`）的状态提示栏。
- **自动同步防循环**：自动上传防抖钩子只响应白名单用户写操作（主题/省电/源/壁纸库变更），绝不响应同步本身或界面刷新事件；静默自动同步失败时记录在同步页状态栏，不弹窗打扰日常使用。

---

## 四、测试、Git 提交与发版规范

### 1. 测试要求
- 核心调度逻辑（多屏身份、故障隔离、退避、状态机）必须有纯内存模拟单元测试。
- 涉及网络协议栈（如 WebDAV `PROPFIND` / `MKCOL` / `PUT` / `HEAD` / `GET`）必须有本地回环 HTTP/1.1 真实套接字集成测试，避免底层库默认行为变化（如非标准方法拦截）漏测到真机。
- 每次提交前必须全部通过：
  1. `node --check apps/dozewall-ui/ui/app.js`
  2. `cargo test --workspace --locked`
  3. `cargo clippy --workspace --all-targets -- -D warnings`
  4. `cargo clippy --workspace --target x86_64-pc-windows-msvc -- -D warnings`

### 2. Git 提交与语义化发版
- 提交信息采用 Conventional Commits 风格：`feat(scope): ...`、`fix(scope): ...`、`perf(scope): ...`、`docs: ...`、`refactor(scope): ...`。
- 禁止把 `.oil-ui/` 原型缓存、临时抓图脚本或系统垃圾文件提交进仓库。
- 发版（`vX.Y.Z`）遵循标准闭环：更新 `Cargo.toml` 版本 → 更新 `.github/workflows/release.yml` 中 `latest.json` 说明 → `cargo test --workspace` 同步 `Cargo.lock` → 全套检查 → 推 `main` 与带注释标签 `vX.Y.Z` → 等待 GitHub Actions 全绿 → 实测拉取线上 `latest.json` 与 Release 资产核验生效。
