# DozeWall

轻量、低占用的跨平台壁纸软件（现阶段聚焦 Windows，支持 Windows 10/11 及 Windows 11 24H2+ 新分层桌面架构）。

- 架构设计蓝图：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- 架构评审与验收标准：[docs/ARCHITECTURE_REVIEW.md](docs/ARCHITECTURE_REVIEW.md)

---

## Windows 免安装真机测试指南（MVP 1.2）

无需在测试电脑上安装 Rust 开发环境，直接在 GitHub 仓库右侧 **Releases** 页面下载最新的 `dozewall-windows-x86_64.zip` 并解压即可测试。

> **测试前注意**：如果测试电脑正在运行 Wallpaper Engine、Lively Wallpaper 等其他动态壁纸软件，请先退出它们，避免多个程序同时争抢系统桌面夹层。

### 1. 打开终端进入解压目录

在解压后的文件夹空白处右键选择 **“在终端中打开”**（PowerShell 或命令提示符均可）。

### 2. 检测物理显示器与硬件身份识别

```powershell
.\dozewalld.exe
```

检查输出的屏幕数量、真实物理像素分辨率（高分屏开启 150%/200% 缩放时也应输出不打折的物理分辨率）以及 `win-path:...` 硬件身份。

### 3. 挂载静态壁纸到桌面图标后方

```powershell
# 默认按等比居中裁剪铺满全部显示器（支持 JPG / PNG / BMP / WebP）
.\dozewalld.exe "C:\你的图片路径\wallpaper.jpg"

# 按完整比例居中显示（边缘留纯黑边）
.\dozewalld.exe "C:\你的图片路径\wallpaper.png" --fit

# 仅挂载到展示编号为 1 的屏幕上
.\dozewalld.exe "C:\你的图片路径\wallpaper.jpg" --display 1
```

### 4. 真机重点观察项

1. **桌面图层与鼠标操作**：终端会显示当前自动识别到的挂载模式（`Windows 11 24H2+ 分层子窗口模式` 或 `传统顶层 WorkerW 模式`）。观察壁纸是否位于桌面图标正后方，桌面框选图标、右键菜单是否正常，`Alt + Tab` 是否不会出现壁纸窗口。
2. **多屏硬件绑定（如有双屏）**：在 Windows 显示设置中切换主副屏或左右拖动改变屏幕排列，观察每块物理屏幕是否稳稳保留各自的壁纸。
3. **资源管理器重启自愈**：在任务管理器中右键 **“Windows 资源管理器”** 点击 **“重新启动”**，观察桌面恢复后壁纸是否自动重新挂载。
4. **内存基线与干净卸载**：记录任务管理器中 `dozewalld.exe` 的内存与 CPU 占用；在终端按 **`Ctrl + C`**，观察自定义壁纸是否立即卸载并干净恢复为你原本的系统桌面底图（不留黑色残影）。
