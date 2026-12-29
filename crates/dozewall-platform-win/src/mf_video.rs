#[cfg(target_os = "windows")]
use std::collections::VecDeque;
#[cfg(target_os = "windows")]
use std::ffi::c_void;
#[cfg(target_os = "windows")]
use std::os::windows::ffi::OsStrExt;
#[cfg(target_os = "windows")]
use std::path::Path;
#[cfg(target_os = "windows")]
use std::sync::{Arc, Mutex, Once};

#[cfg(target_os = "windows")]
use dozewall_core::layout::compute_image_placement;
#[cfg(target_os = "windows")]
use dozewall_core::model::{DisplayId, ScaleMode};
#[cfg(target_os = "windows")]
use dozewall_core::traits::PlatformError;

#[cfg(target_os = "windows")]
use crate::runtime::notify_main_loop_media_event;
#[cfg(target_os = "windows")]
use crate::surface_registry::HostMountPlacement;

#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    D3D11CreateDevice, ID3D11Device, ID3D11Multithread,
};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Dxgi::{
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
    DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter1, IDXGIAdapter3, IDXGIDevice, IDXGIDevice1,
};
#[cfg(target_os = "windows")]
use windows::Win32::Media::MediaFoundation::{
    CLSID_MFMediaEngineClassFactory, IMFAttributes, IMFMediaEngine, IMFMediaEngineClassFactory,
    IMFMediaEngineEx, IMFMediaEngineNotify, IMFMediaEngineNotify_Impl, IMFDXGIDeviceManager,
    MF_ACCESSMODE_READ, MF_BYTESTREAM_CONTENT_TYPE, MF_FILEFLAGS_NONE, MF_MEDIA_ENGINE_CALLBACK,
    MF_MEDIA_ENGINE_CREATEFLAGS, MF_MEDIA_ENGINE_DXGI_MANAGER, MF_MEDIA_ENGINE_EVENT_CANPLAY,
    MF_MEDIA_ENGINE_EVENT_ENDED, MF_MEDIA_ENGINE_EVENT_ERROR, MF_MEDIA_ENGINE_EVENT_FORMATCHANGE,
    MF_MEDIA_ENGINE_EVENT_LOADEDDATA, MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA,
    MF_MEDIA_ENGINE_FORCEMUTE, MF_MEDIA_ENGINE_PLAYBACK_HWND, MF_MEDIA_ENGINE_PRELOAD_METADATA,
    MF_OPENMODE_FAIL_IF_NOT_EXIST, MFARGB, MFCreateAttributes, MFCreateDXGIDeviceManager,
    MFCreateFile, MFVideoNormalizedRect,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
#[cfg(target_os = "windows")]
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, IsWindow, LWA_ALPHA,
    RegisterClassW, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowPos,
    WM_ERASEBKGND, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
#[cfg(target_os = "windows")]
use windows::core::{BSTR, HSTRING, Interface, PCWSTR, implement, w};

/// 单个活动视频会话的硬件解码与显存诊断快照（供实机排障与性能基线采集使用）。
#[derive(Debug, Clone, Default)]
pub struct VideoDiagnostics {
    /// 当前生效的视频播放引擎标识（例如 D3D11 零拷贝直出 或 MediaEngine 全能引擎）。
    pub engine_label: String,
    /// 独立视频工作子进程的 PID（若以独立子进程模式运行）。
    pub worker_pid: Option<u32>,
    /// 独立视频工作子进程的专用工作集内存（字节，任务管理器口径）。
    pub worker_private_working_set_bytes: Option<u64>,
    /// 独立视频工作子进程的总工作集内存（字节）。
    pub worker_working_set_bytes: Option<u64>,
    /// 独立视频工作子进程的专用提交虚拟内存（字节）。
    pub worker_private_commit_bytes: Option<u64>,
    /// 视频原生宽高像素（例如 3840x2160）。
    pub native_size: Option<(u32, u32)>,
    /// 目标屏幕物理宽高像素（例如 2560x1440）。
    pub target_size: (u32, u32),
    /// 执行硬件视频解码的显卡名称。
    pub gpu_name: Option<String>,
    /// 该显卡的物理专用显存总量（字节；核显通常 <= 512 MiB，独显通常 >= 2048 MiB）。
    pub gpu_dedicated_capacity_bytes: Option<u64>,
    /// 该显卡可借用的系统共享显存上限（字节）。
    pub gpu_shared_capacity_bytes: Option<u64>,
    /// 本进程当前占用的本地专用显存（字节）。
    pub gpu_local_usage_bytes: Option<u64>,
    /// 本进程当前占用的系统共享显存（字节）。
    pub gpu_non_local_usage_bytes: Option<u64>,
}

/// 后台视频引擎工作线程向主事件循环线程投递的原始内部通知。
#[cfg(target_os = "windows")]
#[derive(Debug, Clone)]
pub enum RawMfEngineSignal {
    /// 视频流尺寸或元数据已更新，可对齐视口与裁剪框。
    ViewportReady,
    /// 首帧解码准备完成，可上台显示并按策略启动或暂停。
    CanPlay,
    /// 播放到达流末尾（用于循环播放兜底保障）。
    Ended,
    /// 极简 D3D11 零拷贝直出引擎在冷门编码或驱动环境下初始化受限，请求无感回退至 `IMFMediaEngine`。
    FallbackToMediaEngine { reason: String },
    /// 异步加载或解码发生错误。
    Error { code: u32, hresult: u32 },
    /// 携带文本说明的异步错误（用于非 MediaEngine 内部错误上报）。
    ErrorMessage { reason: String },
}

#[cfg(target_os = "windows")]
#[derive(Debug, Clone)]
pub struct QueuedMfSignal {
    pub display_id: DisplayId,
    pub request_id: u64,
    pub signal: RawMfEngineSignal,
}

#[cfg(target_os = "windows")]
pub type SharedMfSignalQueue = Arc<Mutex<VecDeque<QueuedMfSignal>>>;

#[cfg(target_os = "windows")]
#[implement(IMFMediaEngineNotify)]
struct MediaEngineCallback {
    display_id: DisplayId,
    request_id: u64,
    queue: SharedMfSignalQueue,
}

#[cfg(target_os = "windows")]
#[allow(non_snake_case)]
impl IMFMediaEngineNotify_Impl for MediaEngineCallback_Impl {
    fn EventNotify(&self, event: u32, param1: usize, param2: u32) -> windows::core::Result<()> {
        let mapped = match event {
            // 元数据加载完成时视频流与原生分辨率已解析成功：若仍在 pending 槽位则立即上台并起播；
            // 后续到达的 FORMATCHANGE / LOADEDDATA / CANPLAY 会由 media_renderer 幂等同步视口裁剪。
            x if x == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 as u32
                || x == MF_MEDIA_ENGINE_EVENT_LOADEDDATA.0 as u32
                || x == MF_MEDIA_ENGINE_EVENT_CANPLAY.0 as u32 =>
            {
                Some(RawMfEngineSignal::CanPlay)
            }
            x if x == MF_MEDIA_ENGINE_EVENT_FORMATCHANGE.0 as u32 => {
                Some(RawMfEngineSignal::ViewportReady)
            }
            x if x == MF_MEDIA_ENGINE_EVENT_ENDED.0 as u32 => Some(RawMfEngineSignal::Ended),
            x if x == MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32 => Some(RawMfEngineSignal::Error {
                code: param1 as u32,
                hresult: param2,
            }),
            _ => None,
        };

        if let Some(signal) = mapped {
            if let Ok(mut q) = self.queue.lock() {
                q.push_back(QueuedMfSignal {
                    display_id: self.display_id.clone(),
                    request_id: self.request_id,
                    signal,
                });
            }
            notify_main_loop_media_event();
        }

        Ok(())
    }
}

/// 根据文件扩展名推断对应的 MIME Content-Type，帮助 Media Foundation Source Resolver 识别字节流容器。
#[cfg(target_os = "windows")]
pub(crate) fn infer_video_mime_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "mp4".to_string());

    match ext.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "avi" => "video/x-msvideo",
        "wmv" => "video/x-ms-wmv",
        _ => "video/mp4",
    }
}

/// 查询指定 `ID3D11Device` 对应物理显卡的型号、显存容量与当前进程本地/共享显存使用量。
#[cfg(target_os = "windows")]
pub(crate) fn fill_d3d_adapter_diagnostics(d3d_device: &ID3D11Device, diag: &mut VideoDiagnostics) {
    unsafe {
        if let Ok(dxgi_dev) = d3d_device.cast::<IDXGIDevice>()
            && let Ok(adapter) = dxgi_dev.GetAdapter()
        {
            if let Ok(adapter1) = adapter.cast::<IDXGIAdapter1>()
                && let Ok(desc) = adapter1.GetDesc1()
            {
                let end = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..end])
                    .trim()
                    .to_string();
                if !name.is_empty() {
                    diag.gpu_name = Some(name);
                }
                diag.gpu_dedicated_capacity_bytes = Some(desc.DedicatedVideoMemory as u64);
                diag.gpu_shared_capacity_bytes = Some(desc.SharedSystemMemory as u64);
            }

            if let Ok(adapter3) = adapter.cast::<IDXGIAdapter3>() {
                let mut local_info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                if adapter3
                    .QueryVideoMemoryInfo(
                        0,
                        DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
                        &raw mut local_info,
                    )
                    .is_ok()
                {
                    diag.gpu_local_usage_bytes = Some(local_info.CurrentUsage);
                }

                let mut non_local_info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                if adapter3
                    .QueryVideoMemoryInfo(
                        0,
                        DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
                        &raw mut non_local_info,
                    )
                    .is_ok()
                {
                    diag.gpu_non_local_usage_bytes = Some(non_local_info.CurrentUsage);
                }
            }
        }
    }
}

/// 单块显示器的独立硬件解码视频会话（`D3D11 Video Device` + `DXGI Manager` + `IMFMediaEngineEx` `PLAYBACK_HWND`）。
///
/// 采用与静态壁纸完全一致且已在真机验证可见的 24H2 分层子窗口 / 传统 WorkerW 子窗口模式，
/// 由 MediaEngine 内部创建并管理硬件加速 D3D11 交换链直接向该窗口呈现帧，彻底避免 DirectComposition Target 与 24H2 `WS_EX_LAYERED` 互斥隐形问题。
#[cfg(target_os = "windows")]
pub struct MfVideoSession {
    pub request_id: u64,
    pub scale_mode: ScaleMode,
    video_hwnd: HWND,
    placement: HostMountPlacement,
    d3d_device: ID3D11Device,
    _dxgi_manager: IMFDXGIDeviceManager,
    media_engine: IMFMediaEngine,
    media_engine_ex: IMFMediaEngineEx,
}

#[cfg(target_os = "windows")]
impl std::fmt::Debug for MfVideoSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MfVideoSession")
            .field("request_id", &self.request_id)
            .field("video_hwnd", &self.video_hwnd)
            .finish()
    }
}

#[cfg(target_os = "windows")]
impl MfVideoSession {
    /// 创建异步硬件视频播放会话，写入字节流 MIME 属性并显式调用 `Load()` 启动硬件解码流水线。
    pub fn start_async(
        display_id: DisplayId,
        request_id: u64,
        path: &Path,
        volume_percent: u8,
        scale_mode: ScaleMode,
        placement: HostMountPlacement,
        queue: SharedMfSignalQueue,
    ) -> Result<Self, PlatformError> {
        if !path.exists() {
            return Err(PlatformError::new(format!(
                "视频壁纸文件不存在: {}",
                path.display()
            )));
        }
        if placement.width == 0 || placement.height == 0 {
            return Err(PlatformError::new("目标显示器尺寸无效（宽高为 0）"));
        }

        ensure_video_window_class_registered()?;

        let wide_path: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mime_type = infer_video_mime_type(path);

        unsafe {
            // 1. 打开本地文件字节流（兼容任意中文、空格、#、% 特殊字符路径），并注入 MIME 类型提示
            let byte_stream = MFCreateFile(
                MF_ACCESSMODE_READ,
                MF_OPENMODE_FAIL_IF_NOT_EXIST,
                MF_FILEFLAGS_NONE,
                PCWSTR(wide_path.as_ptr()),
            )
            .map_err(|e| {
                PlatformError::new(format!("打开视频文件流失败 ({}): {e}", path.display()))
            })?;

            if let Ok(stream_attrs) = byte_stream.cast::<IMFAttributes>() {
                let mime_hstr = HSTRING::from(mime_type);
                let _ = stream_attrs.SetString(&MF_BYTESTREAM_CONTENT_TYPE, &mime_hstr);
            }

            // 2. 创建初始隐藏的视频承载子窗口（24H2 模式下启用已验证可见的 WS_EX_LAYERED + LWA_ALPHA=255）
            let video_hwnd = create_hidden_video_child_window(&placement)?;

            let init_res = (|| -> Result<Self, PlatformError> {
                // 3. 创建开启硬件视频加速与多线程保护的 Direct3D 11 设备
                let mut d3d_device: Option<ID3D11Device> = None;
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&raw mut d3d_device),
                    None,
                    None,
                )
                .map_err(|e| PlatformError::new(format!("创建 D3D11 显卡视频硬件设备失败: {e}")))?;

                let d3d_device = d3d_device
                    .ok_or_else(|| PlatformError::new("D3D11CreateDevice 返回了空设备句柄"))?;

                let multithread: ID3D11Multithread = d3d_device
                    .cast()
                    .map_err(|e| PlatformError::new(format!("查询 ID3D11Multithread 失败: {e}")))?;
                let _ = multithread.SetMultithreadProtected(true);

                // 即使回退至 MediaEngine 兜底路径，也收紧最大呈递排队帧数以减轻核显 UMA 显存与带宽压力
                if let Ok(dxgi_dev1) = d3d_device.cast::<IDXGIDevice1>() {
                    let _ = dxgi_dev1.SetMaximumFrameLatency(1);
                }

                // 4. 绑定 DXGI 设备管理器以启用显卡硬件解码与零拷贝输出
                let mut reset_token = 0u32;
                let mut dxgi_manager: Option<IMFDXGIDeviceManager> = None;
                MFCreateDXGIDeviceManager(&raw mut reset_token, &raw mut dxgi_manager)
                    .map_err(|e| PlatformError::new(format!("创建 DXGI 设备管理器失败: {e}")))?;
                let dxgi_manager = dxgi_manager
                    .ok_or_else(|| PlatformError::new("MFCreateDXGIDeviceManager 返回空实例"))?;
                dxgi_manager
                    .ResetDevice(&d3d_device, reset_token)
                    .map_err(|e| PlatformError::new(format!("绑定 D3D11 设备到 DXGI 管理器失败: {e}")))?;

                // 5. 配置并实例化 IMFMediaEngine（直接绑定 PLAYBACK_HWND 硬件交换链渲染模式）
                let mut attrs = None;
                MFCreateAttributes(&raw mut attrs, 3)
                    .map_err(|e| PlatformError::new(format!("创建 MediaEngine 属性集失败: {e}")))?;
                let attrs = attrs.ok_or_else(|| PlatformError::new("MFCreateAttributes 返回空指针"))?;

                let notify: IMFMediaEngineNotify = MediaEngineCallback {
                    display_id,
                    request_id,
                    queue,
                }
                .into();

                attrs
                    .SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)
                    .map_err(|e| PlatformError::new(format!("绑定 MediaEngine 回调失败: {e}")))?;
                attrs
                    .SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &dxgi_manager)
                    .map_err(|e| PlatformError::new(format!("设置 DXGI 硬件加速属性失败: {e}")))?;
                attrs
                    .SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, video_hwnd.0 as usize as u64)
                    .map_err(|e| PlatformError::new(format!("绑定播放窗口句柄属性失败: {e}")))?;

                let factory: IMFMediaEngineClassFactory =
                    CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)
                        .map_err(|e| PlatformError::new(format!("创建 MediaEngine 工厂失败: {e}")))?;

                let create_flags = if volume_percent == 0 {
                    MF_MEDIA_ENGINE_FORCEMUTE.0 as u32
                } else {
                    MF_MEDIA_ENGINE_CREATEFLAGS(0).0 as u32
                };

                let media_engine = factory
                    .CreateInstance(create_flags, &attrs)
                    .map_err(|e| PlatformError::new(format!("实例化 IMFMediaEngine 失败: {e}")))?;
                let media_engine_ex: IMFMediaEngineEx = media_engine
                    .cast()
                    .map_err(|e| PlatformError::new(format!("查询 IMFMediaEngineEx 接口失败: {e}")))?;

                // 本地硬盘读取延迟极低，仅预读元数据而不做全量预缓冲，避免在内存里过度囤积后续帧；
                // 同时不强开 MF_LOW_LATENCY / REAL_TIME_MODE，避免破坏普通 MP4 的 B 帧重排导致花屏或抖动。
                let _ = media_engine.SetPreload(MF_MEDIA_ENGINE_PRELOAD_METADATA);
                let _ = media_engine.SetLoop(true);
                let _ = media_engine.SetAutoPlay(false);

                if volume_percent == 0 {
                    let _ = media_engine.SetMuted(true);
                    let _ = media_engine.SetVolume(0.0);
                } else {
                    let clamped = f64::from(volume_percent.min(100)) / 100.0;
                    let _ = media_engine.SetMuted(false);
                    let _ = media_engine.SetVolume(clamped);
                }

                // 6. 将已打开的本地字节流连同真实 UTF-16 文件路径交给 SetSourceFromByteStream：
                // 注意：SetSourceFromByteStream 内部会自动调用 BeginCreateObjectFromByteStream 启动异步加载，
                // 严禁在后面再调用 Load()（否则 Load() 会丢弃字节流并按 URL 重新查找文件导致 0x80070002）。
                let real_path_bstr = BSTR::from_wide(&wide_path[..wide_path.len() - 1]);
                media_engine_ex
                    .SetSourceFromByteStream(&byte_stream, &real_path_bstr)
                    .map_err(|e| PlatformError::new(format!("提交视频字节流至硬件引擎失败: {e}")))?;

                Ok(Self {
                    request_id,
                    scale_mode,
                    video_hwnd,
                    placement,
                    d3d_device,
                    _dxgi_manager: dxgi_manager,
                    media_engine,
                    media_engine_ex,
                })
            })();

            if init_res.is_err() && IsWindow(Some(video_hwnd)).as_bool() {
                let _ = DestroyWindow(video_hwnd);
            }
            init_res
        }
    }

    pub fn video_hwnd_raw(&self) -> isize {
        self.video_hwnd.0 as isize
    }

    /// 采集当前视频会话的真实分辨率、显卡型号与本地/共享显存使用情况。
    pub fn query_diagnostics(&self) -> VideoDiagnostics {
        let mut diag = VideoDiagnostics {
            engine_label: "MediaEngine 全能引擎 (IMFMediaEngine)".to_string(),
            target_size: (self.placement.width, self.placement.height),
            ..Default::default()
        };

        unsafe {
            let mut vid_w = 0u32;
            let mut vid_h = 0u32;
            if self
                .media_engine
                .GetNativeVideoSize(Some(&raw mut vid_w), Some(&raw mut vid_h))
                .is_ok()
                && vid_w > 0
                && vid_h > 0
            {
                diag.native_size = Some((vid_w, vid_h));
            }
        }

        fill_d3d_adapter_diagnostics(&self.d3d_device, &mut diag);
        diag
    }

    /// 根据视频真实分辨率与屏幕物理尺寸更新归一化裁剪框、留边或铺满区域。
    pub fn sync_video_viewport(&mut self, placement: HostMountPlacement) {
        self.placement = placement;
        let dst_w = placement.width;
        let dst_h = placement.height;
        if dst_w == 0 || dst_h == 0 {
            return;
        }

        unsafe {
            let mut vid_w = 0u32;
            let mut vid_h = 0u32;
            let has_size = self
                .media_engine
                .GetNativeVideoSize(Some(&raw mut vid_w), Some(&raw mut vid_h))
                .is_ok()
                && vid_w > 0
                && vid_h > 0;

            let black_border = MFARGB {
                rgbBlue: 0,
                rgbGreen: 0,
                rgbRed: 0,
                rgbAlpha: 255,
            };
            let full_dst = RECT {
                left: 0,
                top: 0,
                right: dst_w as i32,
                bottom: dst_h as i32,
            };

            if !has_size {
                let _ = self.media_engine_ex.UpdateVideoStream(
                    None,
                    Some(&raw const full_dst),
                    Some(&raw const black_border),
                );
                return;
            }

            match self.scale_mode {
                ScaleMode::Fill => {
                    if let Some(p) =
                        compute_image_placement(vid_w, vid_h, dst_w, dst_h, ScaleMode::Fill)
                    {
                        let sw = p.scaled_width as f32;
                        let sh = p.scaled_height as f32;
                        let src_norm = MFVideoNormalizedRect {
                            left: (p.crop_x as f32 / sw).clamp(0.0, 1.0),
                            top: (p.crop_y as f32 / sh).clamp(0.0, 1.0),
                            right: ((p.crop_x + p.copy_width) as f32 / sw).clamp(0.0, 1.0),
                            bottom: ((p.crop_y + p.copy_height) as f32 / sh).clamp(0.0, 1.0),
                        };
                        let _ = self.media_engine_ex.UpdateVideoStream(
                            Some(&raw const src_norm),
                            Some(&raw const full_dst),
                            Some(&raw const black_border),
                        );
                    }
                }
                ScaleMode::Fit | ScaleMode::Stretch => {
                    let full_src = MFVideoNormalizedRect {
                        left: 0.0,
                        top: 0.0,
                        right: 1.0,
                        bottom: 1.0,
                    };
                    let target_dst = if self.scale_mode == ScaleMode::Fit
                        && let Some(p) =
                            compute_image_placement(vid_w, vid_h, dst_w, dst_h, ScaleMode::Fit)
                    {
                        RECT {
                            left: p.dst_x as i32,
                            top: p.dst_y as i32,
                            right: (p.dst_x + p.copy_width) as i32,
                            bottom: (p.dst_y + p.copy_height) as i32,
                        }
                    } else {
                        full_dst
                    };
                    let _ = self.media_engine_ex.UpdateVideoStream(
                        Some(&raw const full_src),
                        Some(&raw const target_dst),
                        Some(&raw const black_border),
                    );
                }
            }
        }
    }

    /// 在首帧就绪后将视频子窗口定位到桌面图标正下方并显示上台。
    pub fn present_window(&mut self, placement: HostMountPlacement) -> Result<(), PlatformError> {
        unsafe {
            let insert_after = HWND(placement.insert_after_hwnd_raw as *mut c_void);
            SetWindowPos(
                self.video_hwnd,
                Some(insert_after),
                placement.client_x,
                placement.client_y,
                placement.width as i32,
                placement.height as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .map_err(|e| PlatformError::new(format!("显示硬件视频承载窗口失败: {e}")))?;
        }
        self.sync_video_viewport(placement);
        Ok(())
    }

    pub fn play(&mut self) -> Result<(), PlatformError> {
        unsafe {
            self.media_engine
                .Play()
                .map_err(|e| PlatformError::new(format!("启动硬件视频播放失败: {e}")))?;
            let p = self.placement;
            self.sync_video_viewport(p);
            Ok(())
        }
    }

    pub fn pause(&self) -> Result<(), PlatformError> {
        unsafe {
            self.media_engine
                .Pause()
                .map_err(|e| PlatformError::new(format!("暂停硬件视频播放失败: {e}")))
        }
    }

    pub fn restart_if_ended(&self) {
        unsafe {
            if self.media_engine.IsEnded().as_bool() {
                let _ = self.media_engine.SetCurrentTime(0.0);
                let _ = self.media_engine.Play();
            }
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for MfVideoSession {
    fn drop(&mut self) {
        unsafe {
            let _ = self.media_engine.Pause();
            let _ = self.media_engine.Shutdown();
            if IsWindow(Some(self.video_hwnd)).as_bool() {
                let _ = DestroyWindow(self.video_hwnd);
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn ensure_video_window_class_registered() -> Result<(), PlatformError> {
    static REGISTER_VIDEO_ONCE: Once = Once::new();
    let mut reg_err: Option<String> = None;

    REGISTER_VIDEO_ONCE.call_once(|| unsafe {
        let Ok(hinstance) = GetModuleHandleW(None) else {
            reg_err = Some("获取模块实例句柄失败".to_string());
            return;
        };
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(video_canvas_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: w!("DozeWallVideoCanvas"),
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            reg_err = Some("注册视频渲染窗口类 DozeWallVideoCanvas 失败".to_string());
        }
    });

    if let Some(msg) = reg_err {
        return Err(PlatformError::new(msg));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
pub(crate) fn create_hidden_video_child_window(placement: &HostMountPlacement) -> Result<HWND, PlatformError> {
    unsafe {
        let parent_hwnd = HWND(placement.parent_hwnd_raw as *mut c_void);
        if parent_hwnd.is_invalid() || !IsWindow(Some(parent_hwnd)).as_bool() {
            return Err(PlatformError::new("桌面父容器窗口无效，无法创建视频子窗口"));
        }

        let hinstance = GetModuleHandleW(None)
            .map_err(|e| PlatformError::new(format!("获取模块句柄失败: {e}")))?;

        let mut ex_style = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        if placement.needs_layered_child {
            ex_style |= WS_EX_LAYERED;
        }

        // 初始保持隐藏（无 WS_VISIBLE），待首帧解码就绪后再上台显示
        let created = CreateWindowExW(
            ex_style,
            w!("DozeWallVideoCanvas"),
            w!("DozeWallVideo"),
            WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
            placement.client_x,
            placement.client_y,
            placement.width as i32,
            placement.height as i32,
            Some(parent_hwnd),
            None,
            Some(hinstance.into()),
            None,
        )
        .map_err(|e| PlatformError::new(format!("创建视频承载子窗口失败: {e}")))?;

        if placement.needs_layered_child {
            SetLayeredWindowAttributes(created, COLORREF(0), 255, LWA_ALPHA).map_err(|e| {
                let _ = DestroyWindow(created);
                PlatformError::new(format!("配置 24H2 视频分层子窗口不透明度失败: {e}"))
            })?;
        }

        Ok(created)
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn video_canvas_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
