# DozeWall

轻量、低占用的跨平台动态壁纸软件（现阶段聚焦 Windows，支持 Windows 10/11 及 Windows 11 24H2+ 新分层桌面架构）。

- **双进程极致低占用**：
  - `dozewalld.exe`：纯原生 Rust 后台守护进程（常驻仅约 `1.7 MB`，视频解码隔离在受 Windows 作业对象托管的独立子进程中，锁屏或全屏游戏深度休眠时自动退出子进程，显存严格归零）。
  - `dozewall-ui.exe`：按需打开的现代桌面管理中心（系统原生 WebView2 渲染，**关闭窗口后界面进程立刻彻底退出，日常占用 0 MB**）。
- **高内聚低耦合扩展架构**：
  - 支持自由添加任意公开 **JSON 动态壁纸源** 与内置 Wallhaven 16:9 精选源；
  - 定时轮播等可选功能收拢于扩展中心，未启用时不显示入口、不运行、零后台负担。
- 架构设计蓝图：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- 架构评审与验收标准：[docs/ARCHITECTURE_REVIEW.md](docs/ARCHITECTURE_REVIEW.md)

---

## Windows 免安装使用指南（MVP 4 - 双进程图形管理中心 + 动态壁纸源）

无需安装 Rust 环境，在 GitHub 仓库右侧 **Releases** 下载最新 `dozewall-windows-x86_64.zip` 解压即可。

> **使用前注意**：如果电脑正在运行 Wallpaper Engine、Lively Wallpaper 等其他动态壁纸软件，请先退出它们，避免争抢系统桌面夹层。

### 方式一：打开图形管理中心（推荐）

1. 直接双击 `dozewall-ui.exe`（或双击 `dozewalld.exe` 首次自动拉起管理中心）；
2. 若顶部提示后台守护未运行，点击 **「一键启动后台」**；
3. 点击 **「+ 导入壁纸」** 选择本地图片（PNG/JPG/WebP）或动态视频（MP4/WebM），或切换到 **「发现壁纸」** 在线浏览下载，一键应用到任意物理显示器；
4. 选好壁纸后**直接关闭管理窗口**即可：管理界面进程会彻底退出（`0 MB`），壁纸由纯原生 `dozewalld.exe` 在系统托盘静默接管。

### 方式二：拖拽或命令行直接投递

把本地图片或 MP4 视频直接拖到 `dozewalld.exe` 上，或在命令行执行：

```powershell
# 默认静音播放（启用极简 D3D11 零拷贝直出引擎，并自动持久化保存配置）
.\dozewalld.exe "C:\你的视频路径\live_wallpaper.mp4"

# 静默恢复上次保存的各屏壁纸（开机自启默认参数）
.\dozewalld.exe --restore

# 指定音量、填充模式或单屏
.\dozewalld.exe "C:\你的视频路径\live_wallpaper.mp4" --volume 30 --fit --display 1
```

### 右下角系统托盘控制

- **左键双击托盘图标** 或 **右键 → 打开管理中心...**：按需拉起 `dozewall-ui.exe`；
- **右键菜单**：可随时暂停/恢复、查看实时内存与显存体检、切换遮挡暂停与游戏释放显存策略、重新校准桌面层，或彻底退出并恢复系统原桌面。

---

## 自定义动态壁纸源（公开 JSON 清单格式）

在管理中心 **「扩展中心 → 壁纸源与扩展」** 中，可以添加任意公开的 `https://` 或 `http://` JSON 清单地址（例如托管在 GitHub Pages、Cloudflare R2、个人网站或局域网 NAS）：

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
- 也兼容直接返回顶层 JSON 数组 `[ { ... } ]`；
- 任意外部源连接超时或格式异常时仅在源内提示错误，绝不影响本地壁纸与其他正常源。
