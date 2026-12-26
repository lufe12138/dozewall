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
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    D3D11CreateDevice, ID3D11Device, ID3D11Multithread,
};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
#[cfg(target_os = "windows")]
use windows::Win32::Media::MediaFoundation::{
    CLSID_MFMediaEngineClassFactory, IMFMediaEngine, IMFMediaEngineClassFactory,
    IMFMediaEngineEx, IMFMediaEngineNotify, IMFMediaEngineNotify_Impl, IMFDXGIDeviceManager,
    MF_ACCESSMODE_READ, MF_FILEFLAGS_NONE, MF_MEDIA_ENGINE_CALLBACK, MF_MEDIA_ENGINE_CREATEFLAGS,
    MF_MEDIA_ENGINE_DXGI_MANAGER, MF_MEDIA_ENGINE_EVENT_CANPLAY, MF_MEDIA_ENGINE_EVENT_ENDED,
    MF_MEDIA_ENGINE_EVENT_ERROR, MF_MEDIA_ENGINE_EVENT_FORMATCHANGE,
    MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA, MF_MEDIA_ENGINE_FORCEMUTE,
    MF_MEDIA_ENGINE_PLAYBACK_VISUAL, MF_MEDIA_ENGINE_PRELOAD_AUTOMATIC,
    MF_OPENMODE_FAIL_IF_NOT_EXIST, MFARGB, MFCreateAttributes, MFCreateDXGIDeviceManager,
    MFCreateFile, MFVideoNormalizedRect,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
#[cfg(target_os = "windows")]
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, IsWindow, RegisterClassW, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SetWindowPos, WM_ERASEBKGND, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN,
    WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};
#[cfg(target_os = "windows")]
use windows::core::{BSTR, Interface, PCWSTR, implement, w};

/// 后台 Media Foundation 工作线程向主事件循环线程投递的原始内部通知。
#[cfg(target_os = "windows")]
#[derive(Debug, Clone)]
pub enum RawMfEngineSignal {
    /// 视频流尺寸或元数据已更新，可对齐视口与裁剪框。
    ViewportReady,
    /// 首帧解码准备完成，可上台显示并按策略启动或暂停。
    CanPlay,
    /// 播放到达流末尾（用于循环播放兜底保障）。
    Ended,
    /// 异步加载或解码发生错误。
    Error { code: u32, hresult: u32 },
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
            x if x == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 as u32
                || x == MF_MEDIA_ENGINE_EVENT_FORMATCHANGE.0 as u32 =>
            {
                Some(RawMfEngineSignal::ViewportReady)
            }
            x if x == MF_MEDIA_ENGINE_EVENT_CANPLAY.0 as u32 => Some(RawMfEngineSignal::CanPlay),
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

/// 单块显示器的独立硬件解码视频会话（`D3D11 Video Device` + `DirectComposition` + `IMFMediaEngineEx`）。
///
/// 采用 `WS_EX_LAYERED | WS_EX_NOREDIRECTIONBITMAP` 无重定向子窗口，省去 GDI 重定向表面内存，
/// 且在离开作用域（`Drop`）时必定调用 `Shutdown()` 彻底归还显卡解码缓冲与显存。
#[cfg(target_os = "windows")]
pub struct WinVideoSession {
    pub request_id: u64,
    pub scale_mode: ScaleMode,
    video_hwnd: HWND,
    placement: HostMountPlacement,
    _d3d_device: ID3D11Device,
    _dxgi_manager: IMFDXGIDeviceManager,
    dcomp_device: IDCompositionDevice,
    dcomp_target: IDCompositionTarget,
    dcomp_visual: IDCompositionVisual,
    media_engine: IMFMediaEngine,
    media_engine_ex: IMFMediaEngineEx,
}

#[cfg(target_os = "windows")]
impl std::fmt::Debug for WinVideoSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WinVideoSession")
            .field("request_id", &self.request_id)
            .field("video_hwnd", &self.video_hwnd)
            .finish()
    }
}

#[cfg(target_os = "windows")]
impl WinVideoSession {
    /// 创建异步硬件视频播放会话并提交本地视频文件流。
    ///
    /// 新建的视频子窗口初始保持隐藏，直到收到 `CanPlay` 首帧就绪事件才上台显示，杜绝换片黑屏闪烁。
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

        ensure_dcomp_window_class_registered()?;

        let wide_path: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        unsafe {
            // 1. 先用 MFCreateFile 打开本地文件字节流（原生兼容中文、空格、#、% 等任意特殊路径字符）
            let byte_stream = MFCreateFile(
                MF_ACCESSMODE_READ,
                MF_OPENMODE_FAIL_IF_NOT_EXIST,
                MF_FILEFLAGS_NONE,
                PCWSTR(wide_path.as_ptr()),
            )
            .map_err(|e| {
                PlatformError::new(format!("打开视频文件流失败 ({}): {e}", path.display()))
            })?;

            // 2. 创建初始隐藏的无重定向 DirectComposition 子窗口（零 GDI 位图开销，不与 SetLayeredWindowAttributes 冲突）
            let video_hwnd = create_hidden_dcomp_child_window(&placement)?;

            // 以下任一步骤若初始化失败，确保立即销毁刚创建的 video_hwnd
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

                // 微软官方强制要求：MediaEngine 后台解码线程并发访问 D3D11 设备，必须开启多线程保护
                let multithread: ID3D11Multithread = d3d_device
                    .cast()
                    .map_err(|e| PlatformError::new(format!("查询 ID3D11Multithread 失败: {e}")))?;
                let _ = multithread.SetMultithreadProtected(true);

                // 4. 绑定 DXGI 设备管理器以启用零拷贝硬件纹理输出
                let mut reset_token = 0u32;
                let mut dxgi_manager: Option<IMFDXGIDeviceManager> = None;
                MFCreateDXGIDeviceManager(&raw mut reset_token, &raw mut dxgi_manager)
                    .map_err(|e| PlatformError::new(format!("创建 DXGI 设备管理器失败: {e}")))?;
                let dxgi_manager = dxgi_manager
                    .ok_or_else(|| PlatformError::new("MFCreateDXGIDeviceManager 返回空实例"))?;
                dxgi_manager
                    .ResetDevice(&d3d_device, reset_token)
                    .map_err(|e| PlatformError::new(format!("绑定 D3D11 设备到 DXGI 管理器失败: {e}")))?;

                // 5. 建立 DirectComposition 硬件合成目标与根视觉节点
                let dxgi_device: IDXGIDevice = d3d_device
                    .cast()
                    .map_err(|e| PlatformError::new(format!("转换 IDXGIDevice 失败: {e}")))?;
                let dcomp_device: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)
                    .map_err(|e| PlatformError::new(format!("创建 DirectComposition 设备失败: {e}")))?;
                let dcomp_target = dcomp_device
                    .CreateTargetForHwnd(video_hwnd, true)
                    .map_err(|e| PlatformError::new(format!("绑定 DirectComposition 到窗口失败: {e}")))?;
                let dcomp_visual = dcomp_device
                    .CreateVisual()
                    .map_err(|e| PlatformError::new(format!("创建 DirectComposition 视觉节点失败: {e}")))?;
                dcomp_target
                    .SetRoot(&dcomp_visual)
                    .map_err(|e| PlatformError::new(format!("设置合成视觉根节点失败: {e}")))?;
                dcomp_device
                    .Commit()
                    .map_err(|e| PlatformError::new(format!("提交 DirectComposition 初始树失败: {e}")))?;

                // 6. 配置并创建 IMFMediaEngine 实例
                let mut attrs = None;
                MFCreateAttributes(&raw mut attrs, 4)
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
                    .SetUnknown(&MF_MEDIA_ENGINE_PLAYBACK_VISUAL, &dcomp_visual)
                    .map_err(|e| PlatformError::new(format!("绑定播放视觉节点属性失败: {e}")))?;

                let factory: IMFMediaEngineClassFactory =
                    CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)
                        .map_err(|e| PlatformError::new(format!("创建 MediaEngine 工厂失败: {e}")))?;

                // 静音模式下直接在创建标志中启用 MF_MEDIA_ENGINE_FORCEMUTE，
                // 彻底省去音频解码器线程与系统音量合成器会话占用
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

                let _ = media_engine.SetPreload(MF_MEDIA_ENGINE_PRELOAD_AUTOMATIC);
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

                // 预先将默认输出画布尺寸设为目标屏幕分辨率（避免回退到 640x480 默认表面）
                let initial_dst = RECT {
                    left: 0,
                    top: 0,
                    right: placement.width as i32,
                    bottom: placement.height as i32,
                };
                let black_border = MFARGB {
                    rgbBlue: 0,
                    rgbGreen: 0,
                    rgbRed: 0,
                    rgbAlpha: 255,
                };
                let _ = media_engine_ex.UpdateVideoStream(
                    None,
                    Some(&raw const initial_dst),
                    Some(&raw const black_border),
                );

                // 传入文件路径作为扩展名格式提示，通过已打开的 IMFByteStream 启动异步硬件流式加载
                let url_hint = BSTR::from_wide(&wide_path[..wide_path.len() - 1]);
                media_engine_ex
                    .SetSourceFromByteStream(&byte_stream, &url_hint)
                    .map_err(|e| PlatformError::new(format!("提交视频字节流至硬件引擎失败: {e}")))?;

                Ok(Self {
                    request_id,
                    scale_mode,
                    video_hwnd,
                    placement,
                    _d3d_device: d3d_device,
                    _dxgi_manager: dxgi_manager,
                    dcomp_device,
                    dcomp_target,
                    dcomp_visual,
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

    /// 根据视频真实分辨率与屏幕物理尺寸更新归一化裁剪框、留边或缩放矩阵（避免变形或 640x480 锁定）。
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

            if !has_size {
                let dst_rect = RECT {
                    left: 0,
                    top: 0,
                    right: dst_w as i32,
                    bottom: dst_h as i32,
                };
                let _ = self.media_engine_ex.UpdateVideoStream(
                    None,
                    Some(&raw const dst_rect),
                    Some(&raw const black_border),
                );
                let _ = self.dcomp_device.Commit();
                return;
            }

            match self.scale_mode {
                ScaleMode::Fill => {
                    let _ = self.dcomp_visual.SetTransform(None);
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
                        let dst_rect = RECT {
                            left: 0,
                            top: 0,
                            right: dst_w as i32,
                            bottom: dst_h as i32,
                        };
                        let _ = self.media_engine_ex.UpdateVideoStream(
                            Some(&raw const src_norm),
                            Some(&raw const dst_rect),
                            Some(&raw const black_border),
                        );
                    }
                }
                ScaleMode::Fit => {
                    let _ = self.dcomp_visual.SetTransform(None);
                    let full_src = MFVideoNormalizedRect {
                        left: 0.0,
                        top: 0.0,
                        right: 1.0,
                        bottom: 1.0,
                    };
                    let dst_rect = RECT {
                        left: 0,
                        top: 0,
                        right: dst_w as i32,
                        bottom: dst_h as i32,
                    };
                    let _ = self.media_engine_ex.UpdateVideoStream(
                        Some(&raw const full_src),
                        Some(&raw const dst_rect),
                        Some(&raw const black_border),
                    );
                }
                ScaleMode::Stretch => {
                    // MediaEngine 内部默认保持长宽比，Stretch 模式按原始尺寸输出并用 DirectComposition 硬件矩阵非等比拉伸铺满
                    let full_src = MFVideoNormalizedRect {
                        left: 0.0,
                        top: 0.0,
                        right: 1.0,
                        bottom: 1.0,
                    };
                    let native_rect = RECT {
                        left: 0,
                        top: 0,
                        right: vid_w as i32,
                        bottom: vid_h as i32,
                    };
                    let _ = self.media_engine_ex.UpdateVideoStream(
                        Some(&raw const full_src),
                        Some(&raw const native_rect),
                        Some(&raw const black_border),
                    );
                    if let Ok(scale_tx) = self.dcomp_device.CreateScaleTransform() {
                        let _ = scale_tx.SetScaleX2(dst_w as f32 / vid_w as f32);
                        let _ = scale_tx.SetScaleY2(dst_h as f32 / vid_h as f32);
                        let _ = self.dcomp_visual.SetTransform(&scale_tx);
                    }
                }
            }

            let _ = self.dcomp_device.Commit();
        }
    }

    /// 在首帧就绪后将视频子窗口定位到桌面图标正下方并显示上台。
    pub fn present_window(&mut self, placement: HostMountPlacement) -> Result<(), PlatformError> {
        self.sync_video_viewport(placement);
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
            .map_err(|e| PlatformError::new(format!("显示硬件视频承载窗口失败: {e}")))
        }
    }

    pub fn play(&self) -> Result<(), PlatformError> {
        unsafe {
            self.media_engine
                .Play()
                .map_err(|e| PlatformError::new(format!("启动硬件视频播放失败: {e}")))
        }
    }

    pub fn pause(&self) -> Result<(), PlatformError> {
        unsafe {
            self.media_engine
                .Pause()
                .map_err(|e| PlatformError::new(format!("暂停硬件视频播放失败: {e}")))
        }
    }

    /// 循环播放兜底：若某些编码容器到达末尾未自动重绕，手动归零重播。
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
impl Drop for WinVideoSession {
    fn drop(&mut self) {
        unsafe {
            // 1. 立即关闭 MediaEngine 解码流水线并释放内部交换链与 GPU 纹理解码池
            let _ = self.media_engine.Pause();
            let _ = self.media_engine.Shutdown();
            // 2. 断开 DirectComposition 视觉树引用并提交，确保显存立即归还 DWM
            let _ = self.dcomp_target.SetRoot(None);
            let _ = self.dcomp_device.Commit();
            // 3. 销毁视频承载子窗口
            if IsWindow(Some(self.video_hwnd)).as_bool() {
                let _ = DestroyWindow(self.video_hwnd);
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn ensure_dcomp_window_class_registered() -> Result<(), PlatformError> {
    static REGISTER_DCOMP_ONCE: Once = Once::new();
    let mut reg_err: Option<String> = None;

    REGISTER_DCOMP_ONCE.call_once(|| unsafe {
        let Ok(hinstance) = GetModuleHandleW(None) else {
            reg_err = Some("获取模块实例句柄失败".to_string());
            return;
        };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(dcomp_canvas_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: w!("DozeWallDCompVideoCanvas"),
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            reg_err = Some("注册视频硬件合成窗口类 DozeWallDCompVideoCanvas 失败".to_string());
        }
    });

    if let Some(msg) = reg_err {
        return Err(PlatformError::new(msg));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn create_hidden_dcomp_child_window(placement: &HostMountPlacement) -> Result<HWND, PlatformError> {
    unsafe {
        let parent_hwnd = HWND(placement.parent_hwnd_raw as *mut c_void);
        if parent_hwnd.is_invalid() || !IsWindow(Some(parent_hwnd)).as_bool() {
            return Err(PlatformError::new("桌面父容器窗口无效，无法创建视频子窗口"));
        }

        let hinstance = GetModuleHandleW(None)
            .map_err(|e| PlatformError::new(format!("获取模块句柄失败: {e}")))?;

        // Chromium / DirectComposition 标准子窗口配方：
        // WS_EX_LAYERED | WS_EX_NOREDIRECTIONBITMAP 省去 GDI 重定向表面内存且不调用 SetLayeredWindowAttributes；
        // WS_EX_TRANSPARENT | WS_EX_NOACTIVATE 确保鼠标点击与焦点 100% 透传给桌面图标层。
        let ex_style = WS_EX_LAYERED
            | WS_EX_NOREDIRECTIONBITMAP
            | WS_EX_TRANSPARENT
            | WS_EX_NOACTIVATE
            | WS_EX_TOOLWINDOW;

        // 注意初始不加 WS_VISIBLE，待首帧解码就绪（CanPlay）后再显示上台
        CreateWindowExW(
            ex_style,
            w!("DozeWallDCompVideoCanvas"),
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
        .map_err(|e| PlatformError::new(format!("创建 DirectComposition 视频子窗口失败: {e}")))
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn dcomp_canvas_wnd_proc(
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
