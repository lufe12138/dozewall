# DozeWall

轻量、低占用的跨平台动态壁纸软件（现阶段聚焦 Windows，支持 Windows 10/11 及 Windows 11 24H2+ 新分层桌面架构，无需打包第三方解码器即可直接调用显卡原生硬件播放视频壁纸）。

- 架构设计蓝图：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- 架构评审与验收标准：[docs/ARCHITECTURE_REVIEW.md](docs/ARCHITECTURE_REVIEW.md)

---

## Windows 免安装真机测试指南（MVP 2 - 静态高清图片 + MP4 显卡硬解动态壁纸）

无需在测试电脑上安装 Rust 开发环境，直接在 GitHub 仓库右侧 **Releases** 页面下载最新的 `dozewall-windows-x86_64.zip` 并解压即可测试。

> **测试前注意**：如果测试电脑正在运行 Wallpaper Engine、Lively Wallpaper 等其他动态壁纸软件，请先退出它们，避免多个程序同时争抢系统桌面夹层。

### 1. 打开终端进入解压目录

在解压后的文件夹空白处右键选择 **“在终端中打开”**（PowerShell 或命令提示符均可）。

### 2. 检测物理显示器与硬件身份识别

```powershell
.\dozewalld.exe
```

### 3. 挂载动态视频（MP4）或静态图片壁纸

```powershell
# 播放 MP4 动态视频壁纸（默认静音以省去音频解码与系统音量合成器开销，等比裁剪铺满并无缝循环）
.\dozewalld.exe "C:\你的视频路径\live_wallpaper.mp4"

# 播放带声音的动态视频壁纸（音量 0~100）
.\dozewalld.exe "C:\你的视频路径\live_wallpaper.mp4" --volume 30

# 按完整比例居中播放视频或显示图片（边缘留纯黑边）
.\dozewalld.exe "C:\你的视频路径\live_wallpaper.mp4" --fit

# 仅挂载到展示编号为 1 的屏幕上
.\dozewalld.exe "C:\你的图片或视频路径\wallpaper.mp4" --display 1
```

### 4. 真机重点观察项

1. **硬件解码与内存/CPU 占用**：播放 1080P 或 2K/4K MP4 视频时，打开任务管理器观察 `dozewalld.exe` 的 **内存占用**、**CPU 占用**（硬件解码下 CPU 预期极低）以及 **GPU 引擎（Video Decode）** 活动。
2. **无缝循环与比例裁剪**：观察视频播放到结尾处是否平滑循环，高分屏下画面是否清晰锐利（未锁定在低分辨率）。
3. **资源管理器重启自愈与干净退出**：重启“Windows 资源管理器”后观察视频壁纸是否自动恢复播放；在终端按 **`Ctrl + C`** 后视频是否立即停止、释放显存并干净恢复系统原本的桌面底图。
