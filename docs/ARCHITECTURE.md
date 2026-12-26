# DozeWall 架构设计蓝图

参阅 [2026-12-26 架构评审与改进建议](ARCHITECTURE_REVIEW.md)，了解评审发现的问题、验收标准及分阶段落地要求。本蓝图已根据评审意见同步更新至 **MVP 1.1 架构基线**。

> **核心目标与分层内存预算**：用 Rust 打造一款支持 Windows 与 macOS（现阶段聚焦 Windows）的静态图片与动态视频壁纸软件。
> - **后台守护程序空载与单屏 1080p 基线**：控制在 **15～30 MiB** 以内；
> - **多屏高分屏预算（按物理像素线性核算）**：静态壁纸每块屏幕仅保留一张与屏幕物理像素等大的 32 位画面缓冲（原图解码缩放后即刻释放，例如单屏 1080p 为 `7.91 MiB`、单屏 4K 为 `31.64 MiB`、双屏 4K 合计 `63.28 MiB`）；
> - **遮挡与游戏零打扰**：被普通最大化窗口遮挡时 **CPU / GPU 解码占用降至近 0%**；运行全屏游戏或锁屏时**彻底释放画面缓冲并销毁承载窗口**。

---

## 一、从成熟壁纸软件汲取的架构经验与避坑结论

| 参考软件 | 核心架构特点 | 值得吸收的优点 | 必须避开的缺陷 |
| :--- | :--- | :--- | :--- |
| **Wallpaper Engine**（Windows 商业标杆） | 控制界面（`ui32.exe`）与壁纸播放后台（`wallpaper64.exe`）**拆成两个独立程序** | 关闭选壁纸窗口后，界面程序彻底退出，后台零界面内存包袱 | 闭源且深度绑定 Windows，未考虑跨平台抽象 |
| **Lively Wallpaper**（Windows 开源标杆） | 主程序常驻 `.NET / WinUI` 界面框架 + 独立子进程调用 `mpv` 或浏览器内核播放 | 成熟的 **Windows 11 24H2 桌面图层兼容**与**分屏网格遮挡暂停算法** | 主界面常驻后台 + 外挂通用播放器，常态总内存高达 **300～350 MB** |
| **Plash / Aerial**（macOS 动态壁纸代表） | 利用 macOS 桌面级窗口（`kCGDesktopWindowLevel`）+ 系统原生 `AVFoundation` 硬件播放 | 直接复用系统自带芯片解码视频，极度省电、安装包极小 | 仅面向 macOS，网页模式下同样存在浏览器内存膨胀问题 |

### 核心架构决策

1. **前后台彻底分家（双进程隔离）**
   - **后台守护程序（`dozewalld`）**：开机自启，不加载任何图形界面框架，只保留屏幕右下角系统托盘图标与壁纸播放调度器。
   - **管理界面程序（`dozewall-ui`）**：平时**完全不运行**（占用为 `0 MB`）。仅当用户点击托盘“更换壁纸 / 设置”时按需拉起；关闭窗口的瞬间**直接退出进程**。
2. **第一阶段严控壁纸格式，拒绝内置浏览器内核**
   - 只支持 **静态图片** 与 **视频动态壁纸（MP4 等主流硬解格式）**，从根源上砍掉内置浏览器所需的 150～300 MB 基础内存开销。
3. **跨平台“上层统一指挥，底层各用系统原生硬解”**
   - 不打包 50～80 MB 的第三方解码库（如 FFmpeg / libmpv），底层直接调用操作系统自带的显卡硬件媒体引擎：
     - **Windows（当前阶段）**：静态图采用内置 `WIC` 流式高清缩放；动态视频采用 `IMFMediaEngine` + `DirectComposition`。
     - **macOS（未来扩展）**：`AVFoundation (AVQueuePlayer + AVPlayerLooper)` + `CoreAnimation / Metal`。

---

## 二、整体分层与职责边界

```mermaid
flowchart TD
    UI["apps/dozewall-ui<br/>按需运行的管理界面（关窗即退，常态 0 MB）"] <-->|"本地进程通信"| Daemon

    subgraph Daemon["常驻后台进程 apps/dozewalld"]
        Events["系统消息循环与命令入口<br/>区分 TaskbarCreated 与 WM_DISPLAYCHANGE"]
        subgraph Core["跨平台核心层 crates/dozewall-core"]
            Coordinator["WallpaperCoordinator<br/>单屏故障隔离 / 退避重试调度器"]
            Slots["ScreenSlot 三类状态模型<br/>用户配置 / 目标运行态 / 实际资源态"]
            Layout["缩放与居中裁剪几何计算"]
            Coordinator --> Slots
            Coordinator --> Layout
        end
        subgraph Win["Windows 适配层 crates/dozewall-platform-win"]
            Host["WinDesktopLayerHost<br/>CCD 硬件屏幕身份 + 24H2 双模式单屏挂载/销毁"]
            Renderer["WinMediaRenderer<br/>WIC 原生缩放（阶段一）/ MediaEngine 硬解（阶段二）"]
            Probe["WinEnvironmentProbe<br/>分屏网格遮挡 + 电源与锁屏探测"]
        end
        Events --> Coordinator
        Coordinator --> Host
        Coordinator --> Renderer
        Coordinator --> Probe
    end
```

### 关键架构不变量（MVP 1.1 强化）

1. **稳定硬件设备身份与展示编号严格分离**
   - **稳定设备身份（`DisplayId`）**：Windows 端通过 `QueryDisplayConfig` 提取物理显示器的硬件设备路径（`monitorDevicePath`），后台用它绑定每块屏幕的壁纸配置。切换主副屏、左右调换坐标、甚至拔掉扩展坞离线再插回，壁纸始终跟随物理设备且绝不被其他屏幕错位继承；若虚拟屏幕缺失唯一硬件路径，标记 `identity_reliable = false` 提示用户重新确认，绝不按顺序盲猜。
   - **展示编号（`display_index`）**：按主屏优先与物理坐标生成的 `1, 2, ...` 易读序号，仅供命令行 `--display <编号>` 与界面展示。
2. **每屏三类分离状态模型与操作原子一致性**
   - 每块屏幕独立记录：**用户配置（`desired_wallpaper`）**、**目标运行状态（`target_state`）**、**实际显示画面（`active_wallpaper`）与实际资源状态（`resource_state`: `Released` / `Loading { request_id }` / `Ready` / `Failed`）**。
   - 更换壁纸前先做无副作用环境检查；锁屏或全屏游戏休眠期间更换壁纸只记录待应用配置，**绝不触发无效解码**；新画面准备失败时保留旧画面不闪黑；清除壁纸必须在底层资源释放与单屏窗口销毁均成功后才删除配置记录。
3. **单屏故障隔离、桌面事件区分与有限次退避重试**
   - 严格区分 **资源管理器重启（`TaskbarCreated` -> 全量重建窗口）** 与 **屏幕布局变化（`WM_DISPLAYCHANGE` -> 保留仍有效且分辨率未变的窗口，仅挪动坐标而不重复解码）**。
   - 一块屏幕恢复失败绝不中断后续屏幕的恢复；对失败屏幕按指数退避（冷却 `1 -> 2 -> 4` 轮）延迟重试，达到 `3` 次上限后自动停止重试，杜绝损坏文件死循环消耗 CPU。

---

## 三、桌面图层挂载与窗口生命周期规范

### 1. Windows 10/11 与 24H2 双模式自动兼容

```mermaid
flowchart LR
    Start["向 Progman 发送 0x052C<br/>唤醒桌面工作层"] --> Check{"Progman 携带 WS_EX_NOREDIRECTIONBITMAP<br/>或内部同时含 SHELLDLL_DefView 与子级 WorkerW？"}
    Check -->|"是（Windows 11 24H2+）"| ModeNew["新分层架构模式：<br/>携带应用清单启用分层子窗口（WS_CHILD | WS_EX_LAYERED）<br/>挂载至 Progman 并排在 SHELLDLL_DefView 正下方"]
    Check -->|"否（Windows 10 / Win11 23H2）"| ModeOld["传统架构模式：<br/>定位桌面图标层背后的独立顶层 WorkerW<br/>直接创建为其 WS_CHILD 子窗口"]
```

### 2. 单屏窗口与资源生命周期矩阵（杜绝黑框遮挡系统底图）

| 操作或状态 | 图片或视频资源 | 桌面夹层承载窗口 | 用户配置记录 |
| :--- | :--- | :--- | :--- |
| **`Playing`（正常播放）** | 硬件解码正常推进 | 保留并显示 | 保留 |
| **`PausedKeepFrame`（暂停保帧 / 静态图常驻）** | 暂停播放时钟，保留当前画面帧 | 保留并显示 | 保留 |
| **`SuspendedZeroVram`（深度休眠：全屏游戏 / 锁屏）** | 彻底释放位图、解码缓冲与显卡纹理 | **销毁该屏承载窗口，露出系统底图** | 保留（唤醒后自动重建） |
| **`ClearWallpaper`（清除单屏壁纸）** | 释放该屏资源 | **销毁该屏承载窗口，局部刷回系统底图** | 成功后移除对应分配 |
| **`ShutdownDaemon`（退出后台）** | 逐屏释放全部资源 | **销毁全部承载窗口，全局刷回系统底图** | 保留持久化偏好 |

---

## 四、未来无缝扩展 macOS 的映射对照表

| 核心标准接口 | Windows 实现（`dozewall-platform-win`） | 未来 macOS 实现（`dozewall-platform-mac`） |
| :--- | :--- | :--- |
| **硬件设备身份（`DisplayId`）** | `QueryDisplayConfig` `monitorDevicePath` | `CGDisplayCreateUUIDFromDisplayID` 硬件 UUID |
| **`DesktopLayerHost`** | `Progman` / `WorkerW` 双模式单屏子窗口挂载与销毁 | 无边框 `NSWindow`（`kCGDesktopWindowLevel`，`canJoinAllSpaces \| stationary`） |
| **`WallpaperRenderer`** | `WIC`（图片）/ `IMFMediaEngine` + `DirectComposition`（视频） | `NSImage` / `AVQueuePlayer` + `AVPlayerLooper` + `AVPlayerLayer` |
| **`EnvironmentProbe`** | `EnumWindows` 分屏网格覆盖率 + 窗口位置覆盖判定 + 电源/锁屏状态 | `CGWindowListCopyWindowInfo` 分屏遮挡计算 + `isLowPowerModeEnabled` |
| **前后台本地通信** | Windows 命名管道（Named Pipe） | Unix 域套接字（Unix Domain Socket） |

---

## 五、分阶段落地路线图

| 阶段 | 重点工作 | 验收标志 |
| :--- | :--- | :--- |
| **MVP 1.1（已完成代码落地）** | 稳定硬件屏幕身份、单屏窗口销毁、单屏独立恢复与退避重试、三类状态一致性 | 全部 P0 正常与故障模拟单元测试通过，Windows 与 macOS 目标零警告 |
| **MVP 1.2（下一步：真机实测）** | Windows 真机兼容与静态内存基线测量 | 真机验证 24H2/旧版挂载、主副屏切换、资源管理器重启、单屏清除恢复底图，记录各分辨率真实内存 |
| **MVP 2** | 原生视频硬件播放、异步加载状态流转（`Loading -> Ready/Failed`）、显存释放 | 验证换片去重、损坏视频报错、无缝循环、音量控制、游戏深度休眠归还显存 |
| **MVP 3** | 分屏网格遮挡检测、按屏幕位置判定全屏游戏、电池省电与系统托盘菜单 | 验证主屏全屏游戏时可见副屏继续播放、锁屏解锁恢复及托盘退出 |
| **MVP 4** | 配置持久化、本地命名管道通信与按需启动的管理窗口 | 重启恢复分配，界面如实展示实际状态与错误原因，关闭窗口进程即刻退出 |
