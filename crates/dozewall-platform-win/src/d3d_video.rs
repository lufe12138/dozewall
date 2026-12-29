//! 极简零拷贝硬件视频直出引擎（`IMFSourceReader` DXVA 硬解 + `ID3D11VideoProcessor` 显卡缩放 + 双缓冲屏幕尺寸 `IDXGISwapChain1`）。
//!
//! 设计目标：
//! - 专用于默认静音动态壁纸（`volume_percent == 0`），彻底绕开高层 `IMFMediaEngine` 的多级缓冲与主内存共享显存包袱；
//! - 全程保持解码帧位于显卡专用显存（`NV12`/`P010` `ID3D11Texture2D`），由显卡视频处理器单次完成色彩空间转换与缩放裁剪，
//!   直接写入与目标屏幕等大的 2 帧 `DXGI_SWAP_EFFECT_FLIP_DISCARD` 交换链，画完即释放样本引用；
//! - 若遇到不支持硬件 DXVA 的冷门编码，在首帧上台前无感触发 `FallbackToMediaEngine` 回退至 `MfVideoSession`。

#[cfg(target_os = "windows")]
use std::ffi::c_void;
#[cfg(target_os = "windows")]
use std::mem::ManuallyDrop;
#[cfg(target_os = "windows")]
use std::os::windows::ffi::OsStrExt;
#[cfg(target_os = "windows")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "windows")]
use std::sync::{Arc, Condvar, Mutex};
#[cfg(target_os = "windows")]
use std::thread::{self, JoinHandle};
#[cfg(target_os = "windows")]
use std::time::{Duration, Instant};

#[cfg(target_os = "windows")]
use dozewall_core::layout::compute_image_placement;
#[cfg(target_os = "windows")]
use dozewall_core::model::{DisplayId, ScaleMode};
#[cfg(target_os = "windows")]
use dozewall_core::traits::PlatformError;

#[cfg(target_os = "windows")]
use crate::mf_video::{
    QueuedMfSignal, RawMfEngineSignal, SharedMfSignalQueue, VideoDiagnostics,
    create_hidden_video_child_window, ensure_video_window_class_registered,
    fill_d3d_adapter_diagnostics, infer_video_mime_type,
};
#[cfg(target_os = "windows")]
use crate::runtime::notify_main_loop_media_event;
#[cfg(target_os = "windows")]
use crate::surface_registry::HostMountPlacement;

#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, RECT};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_VIDEO_COLOR,
    D3D11_VIDEO_COLOR_0, D3D11_VIDEO_COLOR_RGBA, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_RATE_NORMAL,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Resource, ID3D11Texture2D,
    ID3D11VideoContext, ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView,
};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_TYPE,
    DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601, DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Dxgi::{
    DXGI_MWA_NO_ALT_ENTER, DXGI_MWA_NO_WINDOW_CHANGES, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIDevice1, IDXGIFactory2, IDXGISwapChain1,
};
#[cfg(target_os = "windows")]
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaType, IMFSample, IMFSourceReader,
    MF_ACCESSMODE_READ, MF_BYTESTREAM_CONTENT_TYPE, MF_FILEFLAGS_NONE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_GEOMETRIC_APERTURE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE,
    MF_MT_SUBTYPE, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_OPENMODE_FAIL_IF_NOT_EXIST,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_D3D_MANAGER, MF_SOURCE_READER_DISABLE_DXVA,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED,
    MF_SOURCE_READERF_ENDOFSTREAM, MFCreateAttributes, MFCreateDXGIDeviceManager, MFCreateFile,
    MFCreateMediaType, MFCreateSourceReaderFromByteStream, MFMediaType_Video,
    MFNominalRange_0_255, MFVideoArea, MFVideoFormat_NV12, MFVideoFormat_P010,
    MFVideoTransferMatrix_BT601, MFVideoTransferMatrix_BT709,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
#[cfg(target_os = "windows")]
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, INFINITE,
    ResetEvent, SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS, WaitForMultipleObjects,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Variant::VT_I8;
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, IsWindow, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos,
};
#[cfg(target_os = "windows")]
use windows::core::{BOOL, GUID, HSTRING, Interface, PCWSTR};

#[cfg(target_os = "windows")]
const ENGINE_LABEL: &str = "D3D11 零拷贝直出 (IMFSourceReader + VideoProcessorBlt)";

#[cfg(target_os = "windows")]
struct WorkerControl {
    stop: bool,
    paused: bool,
    target_width: u32,
    target_height: u32,
    scale_mode: ScaleMode,
    viewport_dirty: bool,
}

/// RAII 托管的 Win32 内核对象句柄（用于事件与高精度可等待定时器），确保离开作用域时自动关闭不泄露。
#[cfg(target_os = "windows")]
struct OwnedKernelHandle(HANDLE);

#[cfg(target_os = "windows")]
unsafe impl Send for OwnedKernelHandle {}
#[cfg(target_os = "windows")]
unsafe impl Sync for OwnedKernelHandle {}

#[cfg(target_os = "windows")]
impl Drop for OwnedKernelHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[cfg(target_os = "windows")]
struct SharedWorkerState {
    ctrl: Mutex<WorkerControl>,
    wake: Condvar,
    /// 与 `ctrl` 互斥锁配合，用于在高精度可等待定时器休眠期间实现毫秒级中断唤醒。
    wake_event: Option<OwnedKernelHandle>,
    diagnostics: Mutex<VideoDiagnostics>,
}

#[cfg(target_os = "windows")]
impl SharedWorkerState {
    fn notify_worker(&self) {
        self.wake.notify_all();
        if let Some(ev) = &self.wake_event {
            unsafe {
                let _ = SetEvent(ev.0);
            }
        }
    }
}

/// 后台工作线程 RAII COM 守卫，确保线程退出时必定执行 `CoUninitialize`。
#[cfg(target_os = "windows")]
struct WorkerComGuard;

#[cfg(target_os = "windows")]
impl WorkerComGuard {
    fn init() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_err() {
            return Err(format!("初始化视频解码线程 COM 环境失败: {hr:?}"));
        }
        Ok(Self)
    }
}

#[cfg(target_os = "windows")]
impl Drop for WorkerComGuard {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

/// 单块显示器的极简 D3D11 零拷贝硬件视频会话。
///
/// 承载子窗口 `video_hwnd` 始终由主线程创建、显示与销毁；后台线程仅向该句柄绑定 2 帧交换链并逐帧渲染，
/// 在 `Drop` 时先停止并回收后台线程，释放全部 D3D11/DXGI/MF 资源后再销毁窗口，杜绝线程亲和与悬空句柄风险。
#[cfg(target_os = "windows")]
pub struct D3dZeroCopyVideoSession {
    pub request_id: u64,
    video_hwnd: HWND,
    shared: Arc<SharedWorkerState>,
    worker: Option<JoinHandle<()>>,
}

#[cfg(target_os = "windows")]
impl std::fmt::Debug for D3dZeroCopyVideoSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("D3dZeroCopyVideoSession")
            .field("request_id", &self.request_id)
            .field("video_hwnd", &self.video_hwnd)
            .finish()
    }
}

#[cfg(target_os = "windows")]
impl D3dZeroCopyVideoSession {
    /// 启动后台零拷贝硬件解码线程；首帧就绪后通过 `queue` 投递 `CanPlay`，
    /// 若编码器不支持硬件 DXVA 则投递 `FallbackToMediaEngine` 供上层无感切换。
    pub fn start_async(
        display_id: DisplayId,
        request_id: u64,
        path: &Path,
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
        let video_hwnd = create_hidden_video_child_window(&placement)?;
        let video_hwnd_raw = video_hwnd.0 as isize;

        let wake_event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .ok()
            .map(OwnedKernelHandle);

        let shared = Arc::new(SharedWorkerState {
            ctrl: Mutex::new(WorkerControl {
                stop: false,
                // 首帧呈现完后先静待主线程按策略下发 play()，确保被遮挡/暂停状态下绝不偷跑帧
                paused: true,
                target_width: placement.width,
                target_height: placement.height,
                scale_mode,
                viewport_dirty: false,
            }),
            wake: Condvar::new(),
            wake_event,
            diagnostics: Mutex::new(VideoDiagnostics {
                engine_label: ENGINE_LABEL.to_string(),
                target_size: (placement.width, placement.height),
                ..Default::default()
            }),
        });

        let thread_shared = Arc::clone(&shared);
        let thread_path = path.to_path_buf();
        let spawn_res = thread::Builder::new()
            .name(format!("dozewall-d3dvid-{request_id}"))
            .spawn(move || {
                run_video_worker(
                    display_id,
                    request_id,
                    thread_path,
                    video_hwnd_raw,
                    thread_shared,
                    queue,
                );
            });

        match spawn_res {
            Ok(handle) => Ok(Self {
                request_id,
                video_hwnd,
                shared,
                worker: Some(handle),
            }),
            Err(err) => {
                unsafe {
                    if IsWindow(Some(video_hwnd)).as_bool() {
                        let _ = DestroyWindow(video_hwnd);
                    }
                }
                Err(PlatformError::new(format!("创建 D3D11 视频渲染线程失败: {err}")))
            }
        }
    }

    pub fn video_hwnd_raw(&self) -> isize {
        self.video_hwnd.0 as isize
    }

    pub fn query_diagnostics(&self) -> VideoDiagnostics {
        self.shared
            .diagnostics
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| VideoDiagnostics {
                engine_label: ENGINE_LABEL.to_string(),
                ..Default::default()
            })
    }

    pub fn sync_video_viewport(&mut self, placement: HostMountPlacement) {
        if placement.width == 0 || placement.height == 0 {
            return;
        }
        if let Ok(mut ctrl) = self.shared.ctrl.lock()
            && (ctrl.target_width != placement.width || ctrl.target_height != placement.height)
        {
            ctrl.target_width = placement.width;
            ctrl.target_height = placement.height;
            ctrl.viewport_dirty = true;
            self.shared.notify_worker();
        }
    }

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
            .map_err(|e| PlatformError::new(format!("显示 D3D11 视频承载窗口失败: {e}")))?;
        }
        self.sync_video_viewport(placement);
        Ok(())
    }

    pub fn play(&mut self) -> Result<(), PlatformError> {
        if let Ok(mut ctrl) = self.shared.ctrl.lock() {
            ctrl.paused = false;
            self.shared.notify_worker();
        }
        Ok(())
    }

    pub fn pause(&self) -> Result<(), PlatformError> {
        if let Ok(mut ctrl) = self.shared.ctrl.lock() {
            ctrl.paused = true;
            self.shared.notify_worker();
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
impl Drop for D3dZeroCopyVideoSession {
    fn drop(&mut self) {
        if let Ok(mut ctrl) = self.shared.ctrl.lock() {
            ctrl.stop = true;
            ctrl.paused = false;
            self.shared.notify_worker();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        unsafe {
            if IsWindow(Some(self.video_hwnd)).as_bool() {
                let _ = DestroyWindow(self.video_hwnd);
            }
        }
    }
}

#[cfg(target_os = "windows")]
#[derive(Debug, Clone, Copy)]
struct VideoStreamFormat {
    coded_width: u32,
    coded_height: u32,
    aperture: RECT,
    fps_num: u32,
    fps_den: u32,
    input_color_space: DXGI_COLOR_SPACE_TYPE,
}

#[cfg(target_os = "windows")]
impl VideoStreamFormat {
    fn visible_width(&self) -> u32 {
        (self.aperture.right - self.aperture.left).max(1) as u32
    }

    fn visible_height(&self) -> u32 {
        (self.aperture.bottom - self.aperture.top).max(1) as u32
    }

    fn fallback_frame_duration(&self) -> Duration {
        let num = self.fps_num.max(1) as u64;
        let den = self.fps_den.max(1) as u64;
        // 单帧间隔 = den / num 秒，夹紧在 8ms~100ms 区间防止异常元数据
        let micros = (den * 1_000_000 / num).clamp(8_000, 100_000);
        Duration::from_micros(micros)
    }
}

/// 按严格逆序排列的 D3D11 渲染对象组（先销毁解码器、处理器与交换链，再清空冲刷命令队列，最后释放设备）。
#[cfg(target_os = "windows")]
struct D3dRenderObjects {
    reader: IMFSourceReader,
    vp: ID3D11VideoProcessor,
    vp_enum: ID3D11VideoProcessorEnumerator,
    swap_chain: IDXGISwapChain1,
    video_context: ID3D11VideoContext,
    video_device: ID3D11VideoDevice,
}

#[cfg(target_os = "windows")]
struct D3dPipeline {
    /// 放在最顶部并在 `Drop` 中先于 `ClearState + Flush` 释放，杜绝 NVIDIA 驱动残留共享显存。
    objects: Option<D3dRenderObjects>,
    _dxgi_manager: IMFDXGIDeviceManager,
    d3d_context: ID3D11DeviceContext,
    d3d_device: ID3D11Device,
    format: VideoStreamFormat,
    output_width: u32,
    output_height: u32,
    scale_mode: ScaleMode,
    frame_counter: u32,
}

#[cfg(target_os = "windows")]
impl Drop for D3dPipeline {
    fn drop(&mut self) {
        // 1. 先按严格逆序销毁 SourceReader、VideoProcessor 与 SwapChain，释放全部纹理引用
        drop(self.objects.take());
        // 2. 清空并冲刷显卡即时命令队列，督促驱动立即回收所有显存与共享内存页表
        unsafe {
            self.d3d_context.ClearState();
            self.d3d_context.Flush();
        }
    }
}

#[cfg(target_os = "windows")]
fn push_signal(
    queue: &SharedMfSignalQueue,
    display_id: &DisplayId,
    request_id: u64,
    signal: RawMfEngineSignal,
) {
    if let Ok(mut q) = queue.lock() {
        q.push_back(QueuedMfSignal {
            display_id: display_id.clone(),
            request_id,
            signal,
        });
    }
    notify_main_loop_media_event();
}

#[cfg(target_os = "windows")]
fn run_video_worker(
    display_id: DisplayId,
    request_id: u64,
    path: PathBuf,
    video_hwnd_raw: isize,
    shared: Arc<SharedWorkerState>,
    queue: SharedMfSignalQueue,
) {
    let _com_guard = match WorkerComGuard::init() {
        Ok(g) => g,
        Err(reason) => {
            push_signal(
                &queue,
                &display_id,
                request_id,
                RawMfEngineSignal::FallbackToMediaEngine { reason },
            );
            return;
        }
    };

    let (init_w, init_h, init_scale) = {
        let Ok(ctrl) = shared.ctrl.lock() else {
            return;
        };
        if ctrl.stop {
            return;
        }
        (ctrl.target_width, ctrl.target_height, ctrl.scale_mode)
    };

    let mut pipeline = match init_d3d_pipeline(&path, video_hwnd_raw, init_w, init_h, init_scale) {
        Ok(p) => p,
        Err(reason) => {
            // 初始化或首帧硬解验证未通过：交由上层无感回退至 IMFMediaEngine，不中断播放体验
            push_signal(
                &queue,
                &display_id,
                request_id,
                RawMfEngineSignal::FallbackToMediaEngine { reason },
            );
            return;
        }
    };

    // 首帧已在 init_d3d_pipeline 中渲染至交换链，刷新诊断信息后通知主线程上台显示
    refresh_diagnostics(&pipeline, &shared);
    push_signal(&queue, &display_id, request_id, RawMfEngineSignal::CanPlay);

    // 优先使用 Win10 1803+ / Win11 单进程高精度可等待定时器（0.5ms 精度且零全局耗电），
    // 彻底消除 Windows 11 下 Condvar::wait_timeout 默认 15.6ms 时钟颗粒度造成的 30/60fps 规律性卡顿。
    let frame_timer = create_frame_pacing_timer();

    let mut loop_origin: Option<(Instant, i64)> = None;
    let mut frames_in_current_loop: u64 = 1;
    let mut last_diag_refresh = Instant::now();

    loop {
        // 1. 检查停止 / 暂停 / 屏幕尺寸变化
        let resize_target = {
            let mut ctrl = match shared.ctrl.lock() {
                Ok(g) => g,
                Err(_) => break,
            };
            while ctrl.paused && !ctrl.stop {
                loop_origin = None;
                ctrl = match shared.wake.wait(ctrl) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
            if ctrl.stop {
                break;
            }
            if ctrl.viewport_dirty {
                ctrl.viewport_dirty = false;
                Some((ctrl.target_width, ctrl.target_height, ctrl.scale_mode))
            } else {
                None
            }
        };

        if let Some((new_w, new_h, new_scale)) = resize_target
            && let Err(reason) = pipeline.resize_output(new_w, new_h, new_scale)
        {
            push_signal(
                &queue,
                &display_id,
                request_id,
                RawMfEngineSignal::ErrorMessage { reason },
            );
            break;
        }

        // 2. 向硬件解码器拉取下一帧（每次仅持有一份样本，画完立即释放回解码池）
        match read_next_video_sample(&pipeline.objs().reader) {
            Ok(ReadFrameResult::EndOfStream) => {
                if frames_in_current_loop == 0 {
                    push_signal(
                        &queue,
                        &display_id,
                        request_id,
                        RawMfEngineSignal::ErrorMessage {
                            reason: "视频文件不包含可播放的视频帧".to_string(),
                        },
                    );
                    break;
                }
                if let Err(reason) = seek_to_start(&pipeline.objs().reader) {
                    push_signal(
                        &queue,
                        &display_id,
                        request_id,
                        RawMfEngineSignal::ErrorMessage { reason },
                    );
                    break;
                }
                loop_origin = None;
                frames_in_current_loop = 0;
            }
            Ok(ReadFrameResult::FormatChanged) => {
                if let Err(reason) = pipeline.refresh_input_format() {
                    push_signal(
                        &queue,
                        &display_id,
                        request_id,
                        RawMfEngineSignal::ErrorMessage { reason },
                    );
                    break;
                }
            }
            Ok(ReadFrameResult::Frame {
                sample,
                timestamp_100ns,
            }) => {
                // 3. 按视频原生 PTS 时间戳高精度节拍休眠（支持事件中断，暂停/退出毫秒级响应）
                let wait_dur = compute_frame_wait(
                    &mut loop_origin,
                    timestamp_100ns,
                    pipeline.format.fallback_frame_duration(),
                );
                if !wait_dur.is_zero() {
                    match wait_for_frame_deadline(&shared, frame_timer.as_ref(), wait_dur) {
                        FrameWaitOutcome::Proceed => {}
                        FrameWaitOutcome::Paused => {
                            drop(sample);
                            loop_origin = None;
                            continue;
                        }
                        FrameWaitOutcome::Stop => {
                            drop(sample);
                            break;
                        }
                    }
                }

                // 4. 显卡硬件色彩转换 + 缩放裁剪 + 呈现，随后立即 drop(sample) 归还显存槽位
                let render_res = pipeline.render_and_present(&sample);
                drop(sample);

                if let Err(reason) = render_res {
                    push_signal(
                        &queue,
                        &display_id,
                        request_id,
                        RawMfEngineSignal::ErrorMessage { reason },
                    );
                    break;
                }
                frames_in_current_loop += 1;

                if last_diag_refresh.elapsed() >= Duration::from_secs(1) {
                    refresh_diagnostics(&pipeline, &shared);
                    last_diag_refresh = Instant::now();
                }
            }
            Err(reason) => {
                push_signal(
                    &queue,
                    &display_id,
                    request_id,
                    RawMfEngineSignal::ErrorMessage { reason },
                );
                break;
            }
        }
    }
}

#[cfg(target_os = "windows")]
enum FrameWaitOutcome {
    Proceed,
    Paused,
    Stop,
}

#[cfg(target_os = "windows")]
fn create_frame_pacing_timer() -> Option<OwnedKernelHandle> {
    unsafe {
        CreateWaitableTimerExW(
            None,
            PCWSTR::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS.0,
        )
        .or_else(|_| CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0))
        .ok()
        .map(OwnedKernelHandle)
    }
}

#[cfg(target_os = "windows")]
fn wait_for_frame_deadline(
    shared: &SharedWorkerState,
    timer: Option<&OwnedKernelHandle>,
    wait_dur: Duration,
) -> FrameWaitOutcome {
    if let (Some(timer), Some(wake_event)) = (timer, shared.wake_event.as_ref()) {
        {
            let Ok(ctrl) = shared.ctrl.lock() else {
                return FrameWaitOutcome::Stop;
            };
            if ctrl.stop {
                return FrameWaitOutcome::Stop;
            }
            if ctrl.paused {
                return FrameWaitOutcome::Paused;
            }
            // 在持有 ctrl 互斥锁期间复位事件，确保释放锁后任何 pause/stop/resize 都会立即唤醒等待
            unsafe {
                let _ = ResetEvent(wake_event.0);
            }
        }

        let ticks_100ns = (wait_dur.as_nanos() / 100).clamp(1, i64::MAX as u128) as i64;
        let due_time = -ticks_100ns;
        let armed = unsafe {
            SetWaitableTimer(timer.0, &raw const due_time, 0, None, None, false).is_ok()
        };
        if armed {
            let handles = [wake_event.0, timer.0];
            unsafe {
                let _ = WaitForMultipleObjects(&handles, false, INFINITE);
            }
            let Ok(ctrl) = shared.ctrl.lock() else {
                return FrameWaitOutcome::Stop;
            };
            if ctrl.stop {
                return FrameWaitOutcome::Stop;
            }
            if ctrl.paused {
                return FrameWaitOutcome::Paused;
            }
            return FrameWaitOutcome::Proceed;
        }
    }

    let Ok(ctrl) = shared.ctrl.lock() else {
        return FrameWaitOutcome::Stop;
    };
    if ctrl.stop {
        return FrameWaitOutcome::Stop;
    }
    if ctrl.paused {
        return FrameWaitOutcome::Paused;
    }
    let Ok((ctrl_after, _)) = shared.wake.wait_timeout(ctrl, wait_dur) else {
        return FrameWaitOutcome::Stop;
    };
    if ctrl_after.stop {
        FrameWaitOutcome::Stop
    } else if ctrl_after.paused {
        FrameWaitOutcome::Paused
    } else {
        FrameWaitOutcome::Proceed
    }
}

#[cfg(target_os = "windows")]
enum ReadFrameResult {
    Frame {
        sample: IMFSample,
        timestamp_100ns: i64,
    },
    FormatChanged,
    EndOfStream,
}

#[cfg(target_os = "windows")]
fn read_next_video_sample(reader: &IMFSourceReader) -> Result<ReadFrameResult, String> {
    let mut flags = 0u32;
    let mut timestamp = 0i64;
    let mut sample: Option<IMFSample> = None;

    unsafe {
        reader
            .ReadSample(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                0,
                None,
                Some(&raw mut flags),
                Some(&raw mut timestamp),
                Some(&raw mut sample),
            )
            .map_err(|e| format!("读取硬件视频解码帧失败: {e}"))?;
    }

    if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
        return Ok(ReadFrameResult::EndOfStream);
    }
    if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 {
        // 若同一次调用同时带出了样本则丢弃并先刷新格式，或仅返回 FormatChanged
        return Ok(ReadFrameResult::FormatChanged);
    }
    if let Some(sample) = sample {
        return Ok(ReadFrameResult::Frame {
            sample,
            timestamp_100ns: timestamp,
        });
    }
    // 偶发空包（例如流头元数据帧），提示上层继续读取下一帧
    Ok(ReadFrameResult::FormatChanged)
}

#[cfg(target_os = "windows")]
fn seek_to_start(reader: &IMFSourceReader) -> Result<(), String> {
    let zero_pos = PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_I8,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 { hVal: 0 },
            }),
        },
    };
    let guid_null = GUID::zeroed();
    unsafe {
        reader
            .SetCurrentPosition(&raw const guid_null, &raw const zero_pos)
            .map_err(|e| format!("循环播放复位视频进度失败: {e}"))
    }
}

#[cfg(target_os = "windows")]
fn compute_frame_wait(
    loop_origin: &mut Option<(Instant, i64)>,
    pts_100ns: i64,
    fallback_step: Duration,
) -> Duration {
    let now = Instant::now();
    let Some((origin, base_pts)) = *loop_origin else {
        *loop_origin = Some((now, pts_100ns));
        return Duration::ZERO;
    };

    if pts_100ns < base_pts {
        // 遇到非单调时间戳时重新锚定，避免卡顿或负值溢出
        *loop_origin = Some((now, pts_100ns));
        return fallback_step;
    }

    let target_offset_ns = ((pts_100ns - base_pts) as u128).saturating_mul(100);
    let target_offset = Duration::from_nanos(target_offset_ns.min(u64::MAX as u128) as u64);
    let elapsed = now.saturating_duration_since(origin);

    if target_offset <= elapsed {
        // 若因系统卡顿落后超过 250ms，重锚时钟防止连续快进补帧拉高占用
        if elapsed.saturating_sub(target_offset) > Duration::from_millis(250) {
            *loop_origin = Some((now, pts_100ns));
        }
        Duration::ZERO
    } else {
        target_offset
            .saturating_sub(elapsed)
            .min(Duration::from_millis(500))
    }
}

#[cfg(target_os = "windows")]
fn init_d3d_pipeline(
    path: &Path,
    video_hwnd_raw: isize,
    output_width: u32,
    output_height: u32,
    scale_mode: ScaleMode,
) -> Result<D3dPipeline, String> {
    let wide_path: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mime_type = infer_video_mime_type(path);

    unsafe {
        // 1. 创建开启硬件视频与多线程保护的 D3D11 设备
        let mut d3d_device: Option<ID3D11Device> = None;
        let mut d3d_context: Option<ID3D11DeviceContext> = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&raw mut d3d_device),
            None,
            Some(&raw mut d3d_context),
        )
        .map_err(|e| format!("创建 D3D11 显卡设备失败: {e}"))?;

        let d3d_device = d3d_device.ok_or_else(|| "D3D11CreateDevice 返回空设备".to_string())?;
        let d3d_context =
            d3d_context.ok_or_else(|| "D3D11CreateDevice 返回空上下文".to_string())?;

        let multithread: ID3D11Multithread = d3d_device
            .cast()
            .map_err(|e| format!("查询 ID3D11Multithread 失败: {e}"))?;
        let _ = multithread.SetMultithreadProtected(true);

        // 限制 DXGI 最多排队 1 帧，杜绝多余呈递队列占用
        if let Ok(dxgi_dev1) = d3d_device.cast::<IDXGIDevice1>() {
            let _ = dxgi_dev1.SetMaximumFrameLatency(1);
        }

        // 2. 创建 DXGI 设备管理器并绑定 D3D11 设备以启用原生 DXVA 硬件解码
        let mut reset_token = 0u32;
        let mut dxgi_manager: Option<IMFDXGIDeviceManager> = None;
        MFCreateDXGIDeviceManager(&raw mut reset_token, &raw mut dxgi_manager)
            .map_err(|e| format!("创建 DXGI 设备管理器失败: {e}"))?;
        let dxgi_manager =
            dxgi_manager.ok_or_else(|| "MFCreateDXGIDeviceManager 返回空实例".to_string())?;
        dxgi_manager
            .ResetDevice(&d3d_device, reset_token)
            .map_err(|e| format!("绑定 D3D11 设备到 DXGI 管理器失败: {e}"))?;

        // 3. 打开本地字节流并创建硬件解码 IMFSourceReader（严禁启用内部 XVP 转换，防止多囤 4K 中间帧）
        let byte_stream = MFCreateFile(
            MF_ACCESSMODE_READ,
            MF_OPENMODE_FAIL_IF_NOT_EXIST,
            MF_FILEFLAGS_NONE,
            PCWSTR(wide_path.as_ptr()),
        )
        .map_err(|e| format!("打开本地视频字节流失败: {e}"))?;

        if let Ok(stream_attrs) = byte_stream.cast::<IMFAttributes>() {
            let mime_hstr = HSTRING::from(mime_type);
            let _ = stream_attrs.SetString(&MF_BYTESTREAM_CONTENT_TYPE, &mime_hstr);
        }

        let mut reader_attrs = None;
        MFCreateAttributes(&raw mut reader_attrs, 3)
            .map_err(|e| format!("创建 SourceReader 属性集失败: {e}"))?;
        let reader_attrs =
            reader_attrs.ok_or_else(|| "MFCreateAttributes 返回空指针".to_string())?;

        reader_attrs
            .SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)
            .map_err(|e| format!("启用硬件解码变换失败: {e}"))?;
        reader_attrs
            .SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &dxgi_manager)
            .map_err(|e| format!("绑定 SourceReader DXGI 管理器失败: {e}"))?;
        let _ = reader_attrs.SetUINT32(&MF_SOURCE_READER_DISABLE_DXVA, 0);

        let reader = MFCreateSourceReaderFromByteStream(&byte_stream, &reader_attrs)
            .map_err(|e| format!("创建硬件 SourceReader 失败: {e}"))?;

        // 仅选中第一条视频轨，彻底跳过音频解复用与音频解码器加载
        let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
        reader
            .SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true)
            .map_err(|e| format!("选中主视频轨失败: {e}"))?;

        // 请求显卡原生半平面输出格式（优先 8-bit NV12，10-bit HEVC/AV1 自动尝试 P010）
        configure_hardware_output_subtype(&reader)?;

        // 4. 先预解第 1 帧，确认拿到的是真实 GPU 显存纹理（IMFDXGIBuffer）且完成最终对齐尺寸协商
        let mut first_sample: Option<IMFSample> = None;
        for _ in 0..16 {
            match read_next_video_sample(&reader)? {
                ReadFrameResult::Frame { sample, .. } => {
                    first_sample = Some(sample);
                    break;
                }
                ReadFrameResult::FormatChanged => continue,
                ReadFrameResult::EndOfStream => {
                    return Err("视频文件无有效视频帧".to_string());
                }
            }
        }
        let first_sample =
            first_sample.ok_or_else(|| "未能从视频轨读取到首帧画面".to_string())?;

        // 硬性校验：首帧必须携带 IMFDXGIBuffer，防止冷门编码悄悄落回 CPU 软解导致高占用；
        // 同时读取真实硬件纹理对齐尺寸，确保 D3D11_VIDEO_PROCESSOR_CONTENT_DESC 与解码纹理尺寸严格匹配。
        let first_buf = first_sample
            .GetBufferByIndex(0)
            .map_err(|e| format!("获取首帧缓冲区失败: {e}"))?;
        let first_dxgi_buf: IMFDXGIBuffer = first_buf
            .cast()
            .map_err(|_| "当前视频编码未能启用 D3D11 硬件 DXVA 纹理输出".to_string())?;
        let mut first_raw_tex: *mut c_void = std::ptr::null_mut();
        first_dxgi_buf
            .GetResource(&ID3D11Texture2D::IID, &raw mut first_raw_tex)
            .map_err(|e| format!("读取首帧硬件解码纹理失败: {e}"))?;
        if first_raw_tex.is_null() {
            return Err("首帧 IMFDXGIBuffer 返回空纹理指针".to_string());
        }
        let first_tex = ID3D11Texture2D::from_raw(first_raw_tex);
        let mut first_tex_desc = D3D11_TEXTURE2D_DESC::default();
        first_tex.GetDesc(&raw mut first_tex_desc);
        drop(first_tex);
        drop(first_dxgi_buf);
        drop(first_buf);

        let mut format = read_stream_format(&reader)?;
        format.coded_width = format.coded_width.max(first_tex_desc.Width);
        format.coded_height = format.coded_height.max(first_tex_desc.Height);

        // 5. 创建与目标屏幕等大的 2 帧现代翻转交换链（DXGI_SWAP_EFFECT_FLIP_DISCARD）
        let dxgi_device: IDXGIDevice = d3d_device
            .cast()
            .map_err(|e| format!("查询 IDXGIDevice 失败: {e}"))?;
        let dxgi_adapter = dxgi_device
            .GetAdapter()
            .map_err(|e| format!("获取 DXGI 适配器失败: {e}"))?;
        let dxgi_factory: IDXGIFactory2 = dxgi_adapter
            .GetParent()
            .map_err(|e| format!("获取 IDXGIFactory2 失败: {e}"))?;

        let hwnd = HWND(video_hwnd_raw as *mut c_void);
        let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: output_width,
            Height: output_height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: BOOL(0),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };

        let swap_chain = dxgi_factory
            .CreateSwapChainForHwnd(&d3d_device, hwnd, &raw const sc_desc, None, None)
            .map_err(|e| format!("创建 D3D11 双缓冲交换链失败: {e}"))?;
        // 禁止 DXGI 挂载主线程窗口消息钩子，保证跨线程呈现绝对安全
        let _ = dxgi_factory
            .MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER | DXGI_MWA_NO_WINDOW_CHANGES);

        // 6. 创建显卡视频处理器（单次完成 NV12/P010 -> BGRA 色彩空间转换与等比裁剪缩放）
        let video_device: ID3D11VideoDevice = d3d_device
            .cast()
            .map_err(|e| format!("显卡不支持 ID3D11VideoDevice 接口: {e}"))?;
        let video_context: ID3D11VideoContext = d3d_context
            .cast()
            .map_err(|e| format!("显卡不支持 ID3D11VideoContext 接口: {e}"))?;

        let (vp_enum, vp) =
            create_video_processor(&video_device, &video_context, &format, output_width, output_height)?;

        let mut pipeline = D3dPipeline {
            objects: Some(D3dRenderObjects {
                reader,
                vp,
                vp_enum,
                swap_chain,
                video_context,
                video_device,
            }),
            _dxgi_manager: dxgi_manager,
            d3d_context,
            d3d_device,
            format,
            output_width,
            output_height,
            scale_mode,
            frame_counter: 0,
        };

        // 7. 先画好首帧并呈递，随后立即释放首帧样本，确保窗口上台瞬间无黑框
        pipeline.apply_viewport_rects();
        pipeline.render_and_present(&first_sample)?;
        drop(first_sample);

        Ok(pipeline)
    }
}

#[cfg(target_os = "windows")]
fn configure_hardware_output_subtype(reader: &IMFSourceReader) -> Result<(), String> {
    unsafe {
        for subtype in [MFVideoFormat_NV12, MFVideoFormat_P010] {
            let mt = MFCreateMediaType().map_err(|e| format!("创建媒体类型对象失败: {e}"))?;
            mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| format!("设置视频主媒体类型失败: {e}"))?;
            mt.SetGUID(&MF_MT_SUBTYPE, &subtype)
                .map_err(|e| format!("设置视频输出子格式失败: {e}"))?;
            if reader
                .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &mt)
                .is_ok()
            {
                return Ok(());
            }
        }
    }
    Err("硬件解码器不支持 NV12 或 P010 原生输出格式".to_string())
}

#[cfg(target_os = "windows")]
fn read_stream_format(reader: &IMFSourceReader) -> Result<VideoStreamFormat, String> {
    unsafe {
        let mt: IMFMediaType = reader
            .GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)
            .map_err(|e| format!("读取协商后的视频流媒体类型失败: {e}"))?;

        let frame_size = mt
            .GetUINT64(&MF_MT_FRAME_SIZE)
            .map_err(|e| format!("读取视频宽高属性失败: {e}"))?;
        let coded_width = (frame_size >> 32) as u32;
        let coded_height = (frame_size & 0xFFFF_FFFF) as u32;
        if coded_width == 0 || coded_height == 0 {
            return Err("视频帧分辨率无效（宽高为 0）".to_string());
        }

        // 优先读取真实可见显示窗口（避免非 16 倍数分辨率如 3830x1900 边缘露出对齐绿边/黑边）
        let aperture = read_video_aperture(&mt, coded_width, coded_height);

        let (fps_num, fps_den) = match mt.GetUINT64(&MF_MT_FRAME_RATE) {
            Ok(packed) => {
                let n = (packed >> 32) as u32;
                let d = (packed & 0xFFFF_FFFF) as u32;
                if n > 0 && d > 0 { (n, d) } else { (30, 1) }
            }
            Err(_) => (30, 1),
        };

        let yuv_matrix = mt.GetUINT32(&MF_MT_YUV_MATRIX).ok();
        let nominal_range = mt.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).ok();
        let is_full_range = nominal_range == Some(MFNominalRange_0_255.0 as u32);
        let is_bt601 = match yuv_matrix {
            Some(v) if v == MFVideoTransferMatrix_BT601.0 as u32 => true,
            Some(v) if v == MFVideoTransferMatrix_BT709.0 as u32 => false,
            // 未标明色彩矩阵时按行业标准：720p 及以上默认 BT.709，标清默认 BT.601
            _ => coded_width < 1280 && coded_height < 720,
        };

        let input_color_space = match (is_bt601, is_full_range) {
            (false, false) => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            (false, true) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
            (true, false) => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
            (true, true) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601,
        };

        Ok(VideoStreamFormat {
            coded_width,
            coded_height,
            aperture,
            fps_num,
            fps_den,
            input_color_space,
        })
    }
}

#[cfg(target_os = "windows")]
fn read_video_aperture(mt: &IMFMediaType, coded_w: u32, coded_h: u32) -> RECT {
    let mut raw = [0u8; std::mem::size_of::<MFVideoArea>()];
    for key in [&MF_MT_MINIMUM_DISPLAY_APERTURE, &MF_MT_GEOMETRIC_APERTURE] {
        let mut written = 0u32;
        let ok = unsafe { mt.GetBlob(key, &mut raw, Some(&raw mut written)).is_ok() };
        if ok && written as usize == std::mem::size_of::<MFVideoArea>() {
            let area: MFVideoArea =
                unsafe { std::ptr::read_unaligned(raw.as_ptr().cast::<MFVideoArea>()) };
            let left = i32::from(area.OffsetX.value).clamp(0, coded_w as i32);
            let top = i32::from(area.OffsetY.value).clamp(0, coded_h as i32);
            let right = (left + area.Area.cx).clamp(left, coded_w as i32);
            let bottom = (top + area.Area.cy).clamp(top, coded_h as i32);
            if right > left && bottom > top {
                return RECT {
                    left,
                    top,
                    right,
                    bottom,
                };
            }
        }
    }
    RECT {
        left: 0,
        top: 0,
        right: coded_w as i32,
        bottom: coded_h as i32,
    }
}

#[cfg(target_os = "windows")]
fn create_video_processor(
    video_device: &ID3D11VideoDevice,
    video_context: &ID3D11VideoContext,
    format: &VideoStreamFormat,
    output_width: u32,
    output_height: u32,
) -> Result<(ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor), String> {
    let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
        InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        InputFrameRate: DXGI_RATIONAL {
            Numerator: format.fps_num,
            Denominator: format.fps_den,
        },
        InputWidth: format.coded_width,
        InputHeight: format.coded_height,
        OutputFrameRate: DXGI_RATIONAL {
            Numerator: format.fps_num,
            Denominator: format.fps_den,
        },
        OutputWidth: output_width,
        OutputHeight: output_height,
        Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    };

    unsafe {
        let vp_enum = video_device
            .CreateVideoProcessorEnumerator(&raw const content_desc)
            .map_err(|e| format!("创建 D3D11 视频处理器枚举器失败: {e}"))?;
        let vp = video_device
            .CreateVideoProcessor(&vp_enum, 0)
            .map_err(|e| format!("创建 D3D11 视频处理器失败: {e}"))?;

        let black_bg = D3D11_VIDEO_COLOR {
            Anonymous: D3D11_VIDEO_COLOR_0 {
                RGBA: D3D11_VIDEO_COLOR_RGBA {
                    R: 0.0,
                    G: 0.0,
                    B: 0.0,
                    A: 1.0,
                },
            },
        };
        video_context.VideoProcessorSetOutputBackgroundColor(&vp, false, &raw const black_bg);
        // 显式声明逐行帧格式与 1:1 正常输出速率，并关闭显卡驱动默认的自动降噪/锐化/反交错后处理，
        // 避免 AMD 核显 VideoProcessor 额外消耗显存带宽与算力，同时保持画面原色一致。
        video_context.VideoProcessorSetStreamFrameFormat(
            &vp,
            0,
            D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        );
        video_context.VideoProcessorSetStreamOutputRate(
            &vp,
            0,
            D3D11_VIDEO_PROCESSOR_OUTPUT_RATE_NORMAL,
            false,
            None,
        );
        video_context.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);

        if let Ok(vc1) = video_context.cast::<ID3D11VideoContext1>() {
            vc1.VideoProcessorSetStreamColorSpace1(&vp, 0, format.input_color_space);
            vc1.VideoProcessorSetOutputColorSpace1(&vp, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
        }

        Ok((vp_enum, vp))
    }
}

#[cfg(target_os = "windows")]
impl D3dPipeline {
    fn objs(&self) -> &D3dRenderObjects {
        self.objects
            .as_ref()
            .expect("D3dRenderObjects alive until Drop")
    }

    fn objs_mut(&mut self) -> &mut D3dRenderObjects {
        self.objects
            .as_mut()
            .expect("D3dRenderObjects alive until Drop")
    }

    fn refresh_input_format(&mut self) -> Result<(), String> {
        let new_format = read_stream_format(&self.objs().reader)?;
        let size_changed = new_format.coded_width != self.format.coded_width
            || new_format.coded_height != self.format.coded_height;
        self.format = new_format;

        let out_w = self.output_width;
        let out_h = self.output_height;
        let fmt = self.format;
        if size_changed {
            let (vp_enum, vp) = {
                let o = self.objs();
                create_video_processor(&o.video_device, &o.video_context, &fmt, out_w, out_h)?
            };
            let o = self.objs_mut();
            o.vp_enum = vp_enum;
            o.vp = vp;
        } else {
            let o = self.objs();
            if let Ok(vc1) = o.video_context.cast::<ID3D11VideoContext1>() {
                unsafe {
                    vc1.VideoProcessorSetStreamColorSpace1(&o.vp, 0, fmt.input_color_space);
                }
            }
        }
        self.apply_viewport_rects();
        Ok(())
    }

    fn resize_output(
        &mut self,
        new_width: u32,
        new_height: u32,
        new_scale: ScaleMode,
    ) -> Result<(), String> {
        if new_width == 0 || new_height == 0 {
            return Ok(());
        }
        self.scale_mode = new_scale;
        if new_width != self.output_width || new_height != self.output_height {
            unsafe {
                self.objs()
                    .swap_chain
                    .ResizeBuffers(
                        2,
                        new_width,
                        new_height,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        DXGI_SWAP_CHAIN_FLAG(0),
                    )
                    .map_err(|e| format!("调整 D3D11 视频交换链尺寸失败: {e}"))?;
            }
            self.output_width = new_width;
            self.output_height = new_height;

            let fmt = self.format;
            let (vp_enum, vp) = {
                let o = self.objs();
                create_video_processor(
                    &o.video_device,
                    &o.video_context,
                    &fmt,
                    new_width,
                    new_height,
                )?
            };
            let o = self.objs_mut();
            o.vp_enum = vp_enum;
            o.vp = vp;
        }
        self.apply_viewport_rects();
        Ok(())
    }

    fn apply_viewport_rects(&self) {
        let ap = self.format.aperture;
        let vis_w = self.format.visible_width();
        let vis_h = self.format.visible_height();
        let dst_w = self.output_width;
        let dst_h = self.output_height;

        let full_target = RECT {
            left: 0,
            top: 0,
            right: dst_w as i32,
            bottom: dst_h as i32,
        };

        let (src_rect, dst_rect) = match self.scale_mode {
            ScaleMode::Fill => {
                if let Some(p) =
                    compute_image_placement(vis_w, vis_h, dst_w, dst_h, ScaleMode::Fill)
                {
                    let sw = u64::from(p.scaled_width.max(1));
                    let sh = u64::from(p.scaled_height.max(1));
                    let left = ap.left + ((u64::from(p.crop_x) * u64::from(vis_w)) / sw) as i32;
                    let top = ap.top + ((u64::from(p.crop_y) * u64::from(vis_h)) / sh) as i32;
                    let right = ap.left
                        + ((u64::from(p.crop_x + p.copy_width) * u64::from(vis_w)) / sw) as i32;
                    let bottom = ap.top
                        + ((u64::from(p.crop_y + p.copy_height) * u64::from(vis_h)) / sh) as i32;
                    (
                        RECT {
                            left: left.clamp(ap.left, ap.right),
                            top: top.clamp(ap.top, ap.bottom),
                            right: right.clamp(ap.left + 1, ap.right),
                            bottom: bottom.clamp(ap.top + 1, ap.bottom),
                        },
                        full_target,
                    )
                } else {
                    (ap, full_target)
                }
            }
            ScaleMode::Fit => {
                if let Some(p) = compute_image_placement(vis_w, vis_h, dst_w, dst_h, ScaleMode::Fit)
                {
                    (
                        ap,
                        RECT {
                            left: p.dst_x as i32,
                            top: p.dst_y as i32,
                            right: (p.dst_x + p.copy_width) as i32,
                            bottom: (p.dst_y + p.copy_height) as i32,
                        },
                    )
                } else {
                    (ap, full_target)
                }
            }
            ScaleMode::Stretch => (ap, full_target),
        };

        let o = self.objs();
        unsafe {
            o.video_context.VideoProcessorSetStreamSourceRect(
                &o.vp,
                0,
                true,
                Some(&raw const src_rect),
            );
            o.video_context.VideoProcessorSetStreamDestRect(
                &o.vp,
                0,
                true,
                Some(&raw const dst_rect),
            );
            o.video_context.VideoProcessorSetOutputTargetRect(
                &o.vp,
                true,
                Some(&raw const full_target),
            );
        }
    }

    fn render_and_present(&mut self, sample: &IMFSample) -> Result<(), String> {
        let frame_counter = self.frame_counter;
        let o = self.objs();
        unsafe {
            let buffer = sample
                .GetBufferByIndex(0)
                .map_err(|e| format!("读取解码样本缓冲区失败: {e}"))?;
            let dxgi_buf: IMFDXGIBuffer = buffer
                .cast()
                .map_err(|e| format!("解码样本未绑定 GPU DXGI 纹理: {e}"))?;

            let mut raw_tex: *mut c_void = std::ptr::null_mut();
            dxgi_buf
                .GetResource(&ID3D11Texture2D::IID, &raw mut raw_tex)
                .map_err(|e| format!("提取 GPU 解码纹理失败: {e}"))?;
            if raw_tex.is_null() {
                return Err("IMFDXGIBuffer::GetResource 返回空纹理指针".to_string());
            }
            let input_tex: ID3D11Texture2D = ID3D11Texture2D::from_raw(raw_tex);
            let subresource_index = dxgi_buf
                .GetSubresourceIndex()
                .map_err(|e| format!("获取 GPU 纹理切片索引失败: {e}"))?;

            let input_res: ID3D11Resource = input_tex
                .cast()
                .map_err(|e| format!("转换输入纹理为 ID3D11Resource 失败: {e}"))?;
            let input_view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: subresource_index,
                    },
                },
            };
            let mut input_view: Option<ID3D11VideoProcessorInputView> = None;
            o.video_device
                .CreateVideoProcessorInputView(
                    &input_res,
                    &o.vp_enum,
                    &raw const input_view_desc,
                    Some(&raw mut input_view),
                )
                .map_err(|e| format!("创建视频处理器输入视图失败: {e}"))?;
            let input_view =
                input_view.ok_or_else(|| "视频处理器输入视图为空".to_string())?;

            let back_buffer: ID3D11Texture2D = o
                .swap_chain
                .GetBuffer(0)
                .map_err(|e| format!("获取交换链后台画布失败: {e}"))?;
            let output_res: ID3D11Resource = back_buffer
                .cast()
                .map_err(|e| format!("转换后台画布为 ID3D11Resource 失败: {e}"))?;
            let output_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let mut output_view: Option<ID3D11VideoProcessorOutputView> = None;
            o.video_device
                .CreateVideoProcessorOutputView(
                    &output_res,
                    &o.vp_enum,
                    &raw const output_view_desc,
                    Some(&raw mut output_view),
                )
                .map_err(|e| format!("创建视频处理器输出视图失败: {e}"))?;
            let output_view =
                output_view.ok_or_else(|| "视频处理器输出视图为空".to_string())?;

            let blt_res = blt_single_stream(
                &o.video_context,
                &o.vp,
                &output_view,
                frame_counter,
                input_view,
            );
            // 先释放视图和后备缓冲再检查结果/呈递，保证绝不遗留 COM 引用
            drop(output_view);
            drop(output_res);
            drop(back_buffer);
            drop(input_res);
            drop(input_tex);
            blt_res?;

            let hr = o.swap_chain.Present(0, DXGI_PRESENT(0));
            if hr.is_err() {
                return Err(format!("呈递 D3D11 交换链画面失败: {hr:?}"));
            }
        }
        self.frame_counter = self.frame_counter.wrapping_add(1);
        Ok(())
    }
}

/// 执行单路 `VideoProcessorBlt` 并在返回前强制释放 `ManuallyDrop` 持有的输入视图 COM 引用，彻底杜绝逐帧显存泄漏。
#[cfg(target_os = "windows")]
unsafe fn blt_single_stream(
    video_context: &ID3D11VideoContext,
    vp: &ID3D11VideoProcessor,
    output_view: &ID3D11VideoProcessorOutputView,
    frame_index: u32,
    input_view: ID3D11VideoProcessorInputView,
) -> Result<(), String> {
    let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
        Enable: BOOL(1),
        pInputSurface: ManuallyDrop::new(Some(input_view)),
        ..Default::default()
    }];
    let res = unsafe { video_context.VideoProcessorBlt(vp, output_view, frame_index, &streams) };
    unsafe {
        ManuallyDrop::drop(&mut streams[0].pInputSurface);
    }
    res.map_err(|e| format!("显卡 VideoProcessorBlt 色彩转换与缩放失败: {e}"))
}

#[cfg(target_os = "windows")]
fn refresh_diagnostics(pipeline: &D3dPipeline, shared: &SharedWorkerState) {
    let mut diag = VideoDiagnostics {
        engine_label: ENGINE_LABEL.to_string(),
        native_size: Some((
            pipeline.format.visible_width(),
            pipeline.format.visible_height(),
        )),
        target_size: (pipeline.output_width, pipeline.output_height),
        ..Default::default()
    };
    fill_d3d_adapter_diagnostics(&pipeline.d3d_device, &mut diag);
    if let Ok(mut guard) = shared.diagnostics.lock() {
        *guard = diag;
    }
}
