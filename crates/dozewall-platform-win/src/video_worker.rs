//! 独立视频解码工作子进程宿主与入口（v0.3.1 架构加固）。
//!
//! 设计动机（实机 RTX 4060 Ti 体检证实）：
//! - 在 64 位 Windows 上，只要进程调用过一次 `D3D11CreateDevice`，NVIDIA 等显卡驱动（`nvwgf2umx.dll`）就会在进程内永久滞留 ~130 MiB 内存直至进程退出；
//! - 将视频硬解隔离到主程序按需拉起的同可执行文件子进程（`dozewalld.exe --video-worker`）中，并绑定 Windows 作业对象（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）：
//!   1. 主守护进程彻底不加载 Media Foundation 与 3D 显卡驱动，长期保持 ~12~15 MiB；
//!   2. 普通窗口遮挡暂停时仅向子进程发送 `PAUSE` / `PLAY` 轻量指令，不杀进程，露出桌面零延迟续播；
//!   3. 全屏游戏 / 锁屏深度休眠 / 切换静态图 / 清除壁纸时直接优雅退出子进程，操作系统内核瞬间 100% 回收所有驱动内存与显存；
//!   4. 即使主进程被强制结束，Windows 作业对象也能在内核级自动清理全部视频子进程，杜绝僵尸进程。

#[cfg(any(target_os = "windows", test))]
use dozewall_core::model::ScaleMode;

#[cfg(any(target_os = "windows", test))]
use crate::mf_video::VideoDiagnostics;
#[cfg(any(target_os = "windows", test))]
use crate::surface_registry::HostMountPlacement;

#[cfg(target_os = "windows")]
use std::collections::VecDeque;
#[cfg(target_os = "windows")]
use std::ffi::c_void;
#[cfg(target_os = "windows")]
use std::io::{BufRead, BufReader, Write};
#[cfg(target_os = "windows")]
use std::os::windows::io::AsRawHandle;
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
#[cfg(target_os = "windows")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "windows")]
use std::process::{Child, ChildStdin, Command, Stdio};
#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
#[cfg(target_os = "windows")]
use std::sync::{Arc, Mutex, OnceLock};
#[cfg(target_os = "windows")]
use std::thread::{self, JoinHandle};
#[cfg(target_os = "windows")]
use std::time::{Duration, Instant};

#[cfg(target_os = "windows")]
use dozewall_core::model::DisplayId;
#[cfg(target_os = "windows")]
use dozewall_core::traits::PlatformError;

#[cfg(target_os = "windows")]
use crate::d3d_video::D3dZeroCopyVideoSession;
#[cfg(target_os = "windows")]
use crate::mf_video::{MfVideoSession, QueuedMfSignal, RawMfEngineSignal, SharedMfSignalQueue};
#[cfg(target_os = "windows")]
use crate::runtime::{
    WinDesktopEvent, WinProcessGuard, notify_main_loop_media_event, query_process_memory_snapshot,
    request_quit, run_event_loop,
};

#[cfg(target_os = "windows")]
use windows::Win32::Foundation::HANDLE;
#[cfg(target_os = "windows")]
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
#[cfg(target_os = "windows")]
use windows::core::PCWSTR;

/// 子进程启动命令行标记（内部使用，由主守护进程通过同路径 `current_exe` 静默拉起）。
pub const VIDEO_WORKER_CLI_FLAG: &str = "--video-worker";

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(any(target_os = "windows", test))]
mod protocol {
    use dozewall_core::model::ScaleMode;

    use crate::mf_video::VideoDiagnostics;
    use crate::surface_registry::HostMountPlacement;

    /// 父进程发给视频工作子进程的纯文本指令（单行 `\t` 分隔，零外部序列化依赖）。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) enum WorkerCommand {
        Init {
            placement: HostMountPlacement,
            volume_percent: u8,
            scale_mode: ScaleMode,
            path: String,
        },
        Present {
            insert_after_hwnd_raw: isize,
            client_x: i32,
            client_y: i32,
            width: u32,
            height: u32,
        },
        Sync {
            insert_after_hwnd_raw: isize,
            client_x: i32,
            client_y: i32,
            width: u32,
            height: u32,
        },
        Play,
        Pause,
        Quit,
    }

    /// 视频工作子进程回传给父进程的纯文本事件。
    #[derive(Debug, Clone)]
    pub(crate) enum WorkerEvent {
        Ready { video_hwnd_raw: isize },
        Diagnostics(VideoDiagnostics),
        FallbackNotice { reason: String },
        Error { reason: String },
    }

    fn sanitize_field(s: &str) -> String {
        s.chars()
            .map(|c| match c {
                '\t' | '\r' | '\n' => ' ',
                other => other,
            })
            .collect()
    }

    fn scale_to_str(mode: ScaleMode) -> &'static str {
        match mode {
            ScaleMode::Fill => "fill",
            ScaleMode::Fit => "fit",
            ScaleMode::Stretch => "stretch",
        }
    }

    fn str_to_scale(raw: &str) -> Option<ScaleMode> {
        match raw {
            "fill" => Some(ScaleMode::Fill),
            "fit" => Some(ScaleMode::Fit),
            "stretch" => Some(ScaleMode::Stretch),
            _ => None,
        }
    }

    fn fmt_opt_u64(val: Option<u64>) -> String {
        val.map(|v| v.to_string()).unwrap_or_else(|| "-".to_string())
    }

    fn parse_opt_u64(raw: &str) -> Option<u64> {
        if raw == "-" { None } else { raw.parse().ok() }
    }

    fn fmt_opt_u32(val: Option<u32>) -> String {
        val.map(|v| v.to_string()).unwrap_or_else(|| "-".to_string())
    }

    fn parse_opt_u32(raw: &str) -> Option<u32> {
        if raw == "-" { None } else { raw.parse().ok() }
    }

    pub(crate) fn encode_worker_command(cmd: &WorkerCommand) -> String {
        match cmd {
            WorkerCommand::Init {
                placement,
                volume_percent,
                scale_mode,
                path,
            } => format!(
                "INIT\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                placement.parent_hwnd_raw,
                placement.insert_after_hwnd_raw,
                placement.client_x,
                placement.client_y,
                placement.width,
                placement.height,
                u8::from(placement.needs_layered_child),
                volume_percent,
                scale_to_str(*scale_mode),
                sanitize_field(path)
            ),
            WorkerCommand::Present {
                insert_after_hwnd_raw,
                client_x,
                client_y,
                width,
                height,
            } => format!(
                "PRESENT\t{insert_after_hwnd_raw}\t{client_x}\t{client_y}\t{width}\t{height}"
            ),
            WorkerCommand::Sync {
                insert_after_hwnd_raw,
                client_x,
                client_y,
                width,
                height,
            } => format!(
                "SYNC\t{insert_after_hwnd_raw}\t{client_x}\t{client_y}\t{width}\t{height}"
            ),
            WorkerCommand::Play => "PLAY".to_string(),
            WorkerCommand::Pause => "PAUSE".to_string(),
            WorkerCommand::Quit => "QUIT".to_string(),
        }
    }

    pub(crate) fn parse_worker_command(line: &str) -> Option<WorkerCommand> {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let mut parts = trimmed.splitn(11, '\t');
        let tag = parts.next()?;
        match tag {
            "INIT" => {
                let parent_hwnd_raw = parts.next()?.parse().ok()?;
                let insert_after_hwnd_raw = parts.next()?.parse().ok()?;
                let client_x = parts.next()?.parse().ok()?;
                let client_y = parts.next()?.parse().ok()?;
                let width = parts.next()?.parse().ok()?;
                let height = parts.next()?.parse().ok()?;
                let needs_layered_child = parts.next()? == "1";
                let volume_percent = parts.next()?.parse().ok()?;
                let scale_mode = str_to_scale(parts.next()?)?;
                let path = parts.next()?.to_string();
                Some(WorkerCommand::Init {
                    placement: HostMountPlacement {
                        parent_hwnd_raw,
                        insert_after_hwnd_raw,
                        client_x,
                        client_y,
                        width,
                        height,
                        needs_layered_child,
                    },
                    volume_percent,
                    scale_mode,
                    path,
                })
            }
            "PRESENT" | "SYNC" => {
                let insert_after_hwnd_raw = parts.next()?.parse().ok()?;
                let client_x = parts.next()?.parse().ok()?;
                let client_y = parts.next()?.parse().ok()?;
                let width = parts.next()?.parse().ok()?;
                let height = parts.next()?.parse().ok()?;
                if tag == "PRESENT" {
                    Some(WorkerCommand::Present {
                        insert_after_hwnd_raw,
                        client_x,
                        client_y,
                        width,
                        height,
                    })
                } else {
                    Some(WorkerCommand::Sync {
                        insert_after_hwnd_raw,
                        client_x,
                        client_y,
                        width,
                        height,
                    })
                }
            }
            "PLAY" => Some(WorkerCommand::Play),
            "PAUSE" => Some(WorkerCommand::Pause),
            "QUIT" => Some(WorkerCommand::Quit),
            _ => None,
        }
    }

    pub(crate) fn encode_worker_event(ev: &WorkerEvent) -> String {
        match ev {
            WorkerEvent::Ready { video_hwnd_raw } => format!("READY\t{video_hwnd_raw}"),
            WorkerEvent::Diagnostics(d) => {
                let (nat_w, nat_h) = match d.native_size {
                    Some((w, h)) => (Some(w), Some(h)),
                    None => (None, None),
                };
                format!(
                    "DIAG\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    fmt_opt_u32(d.worker_pid),
                    fmt_opt_u64(d.worker_private_working_set_bytes),
                    fmt_opt_u64(d.worker_working_set_bytes),
                    fmt_opt_u64(d.worker_private_commit_bytes),
                    fmt_opt_u32(nat_w),
                    fmt_opt_u32(nat_h),
                    d.target_size.0,
                    d.target_size.1,
                    fmt_opt_u64(d.gpu_local_usage_bytes),
                    fmt_opt_u64(d.gpu_non_local_usage_bytes),
                    fmt_opt_u64(d.gpu_dedicated_capacity_bytes),
                    fmt_opt_u64(d.gpu_shared_capacity_bytes),
                    sanitize_field(&d.engine_label),
                    sanitize_field(d.gpu_name.as_deref().unwrap_or("")),
                )
            }
            WorkerEvent::FallbackNotice { reason } => {
                format!("FALLBACK\t{}", sanitize_field(reason))
            }
            WorkerEvent::Error { reason } => format!("ERROR\t{}", sanitize_field(reason)),
        }
    }

    pub(crate) fn parse_worker_event(line: &str) -> Option<WorkerEvent> {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let mut parts = trimmed.splitn(15, '\t');
        let tag = parts.next()?;
        match tag {
            "READY" => Some(WorkerEvent::Ready {
                video_hwnd_raw: parts.next()?.parse().ok()?,
            }),
            "DIAG" => {
                let worker_pid = parse_opt_u32(parts.next()?);
                let worker_private_working_set_bytes = parse_opt_u64(parts.next()?);
                let worker_working_set_bytes = parse_opt_u64(parts.next()?);
                let worker_private_commit_bytes = parse_opt_u64(parts.next()?);
                let nat_w = parse_opt_u32(parts.next()?);
                let nat_h = parse_opt_u32(parts.next()?);
                let target_w = parts.next()?.parse().ok()?;
                let target_h = parts.next()?.parse().ok()?;
                let gpu_local_usage_bytes = parse_opt_u64(parts.next()?);
                let gpu_non_local_usage_bytes = parse_opt_u64(parts.next()?);
                let gpu_dedicated_capacity_bytes = parse_opt_u64(parts.next()?);
                let gpu_shared_capacity_bytes = parse_opt_u64(parts.next()?);
                let engine_label = parts.next()?.to_string();
                let gpu_name_raw = parts.next().unwrap_or("");
                let gpu_name = if gpu_name_raw.is_empty() {
                    None
                } else {
                    Some(gpu_name_raw.to_string())
                };
                let native_size = match (nat_w, nat_h) {
                    (Some(w), Some(h)) if w > 0 && h > 0 => Some((w, h)),
                    _ => None,
                };

                Some(WorkerEvent::Diagnostics(VideoDiagnostics {
                    engine_label,
                    worker_pid,
                    worker_private_working_set_bytes,
                    worker_working_set_bytes,
                    worker_private_commit_bytes,
                    native_size,
                    target_size: (target_w, target_h),
                    gpu_name,
                    gpu_dedicated_capacity_bytes,
                    gpu_shared_capacity_bytes,
                    gpu_local_usage_bytes,
                    gpu_non_local_usage_bytes,
                }))
            }
            "FALLBACK" => Some(WorkerEvent::FallbackNotice {
                reason: parts.next().unwrap_or("").to_string(),
            }),
            "ERROR" => Some(WorkerEvent::Error {
                reason: parts.next().unwrap_or("未知视频工作子进程错误").to_string(),
            }),
            _ => None,
        }
    }
}

#[cfg(any(target_os = "windows", test))]
use protocol::{
    WorkerCommand, WorkerEvent, encode_worker_command, encode_worker_event, parse_worker_command,
    parse_worker_event,
};

/// 确保全局仅创建一个带 `KILL_ON_JOB_CLOSE` 的 Windows 作业对象，将每个视频子进程与主进程生死绑定。
#[cfg(target_os = "windows")]
fn assign_child_to_global_job(child: &Child) {
    static WORKER_JOB_HANDLE: OnceLock<Option<isize>> = OnceLock::new();
    let job_raw = *WORKER_JOB_HANDLE.get_or_init(|| unsafe {
        let Ok(job) = CreateJobObjectW(None, PCWSTR::null()) else {
            return None;
        };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast::<c_void>(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .is_err()
        {
            return None;
        }
        Some(job.0 as isize)
    });

    if let Some(raw) = job_raw {
        let job_handle = HANDLE(raw as *mut c_void);
        let child_handle = HANDLE(child.as_raw_handle());
        unsafe {
            let _ = AssignProcessToJobObject(job_handle, child_handle);
        }
    }
}

/// 父守护进程侧持有的独立视频工作子进程会话句柄。
#[cfg(target_os = "windows")]
pub struct SubprocessVideoSession {
    pub request_id: u64,
    child: Child,
    stdin: Option<ChildStdin>,
    video_hwnd_raw: Arc<AtomicIsize>,
    shutting_down: Arc<AtomicBool>,
    diagnostics: Arc<Mutex<VideoDiagnostics>>,
    reader_thread: Option<JoinHandle<()>>,
}

#[cfg(target_os = "windows")]
impl std::fmt::Debug for SubprocessVideoSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubprocessVideoSession")
            .field("request_id", &self.request_id)
            .field("pid", &self.child.id())
            .field("video_hwnd_raw", &self.video_hwnd_raw.load(Ordering::SeqCst))
            .finish()
    }
}

#[cfg(target_os = "windows")]
impl SubprocessVideoSession {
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

        let exe_path = std::env::current_exe()
            .map_err(|e| PlatformError::new(format!("获取当前可执行文件路径失败: {e}")))?;

        let mut child = Command::new(exe_path)
            .arg(VIDEO_WORKER_CLI_FLAG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| PlatformError::new(format!("启动独立视频解码子进程失败: {e}")))?;

        assign_child_to_global_job(&child);
        let child_pid = child.id();

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| PlatformError::new("无法获取视频解码子进程输入管道"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| PlatformError::new("无法获取视频解码子进程输出管道"))?;

        let init_line = encode_worker_command(&WorkerCommand::Init {
            placement,
            volume_percent,
            scale_mode,
            path: path.to_string_lossy().into_owned(),
        });
        if let Err(err) = writeln!(stdin, "{init_line}").and_then(|()| stdin.flush()) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(PlatformError::new(format!(
                "向视频解码子进程下发初始化指令失败: {err}"
            )));
        }

        let video_hwnd_raw = Arc::new(AtomicIsize::new(0));
        let shutting_down = Arc::new(AtomicBool::new(false));
        let diagnostics = Arc::new(Mutex::new(VideoDiagnostics {
            engine_label: "正在初始化视频工作子进程...".to_string(),
            worker_pid: Some(child_pid),
            target_size: (placement.width, placement.height),
            ..Default::default()
        }));

        let hwnd_clone = Arc::clone(&video_hwnd_raw);
        let shutdown_clone = Arc::clone(&shutting_down);
        let diag_clone = Arc::clone(&diagnostics);

        let reader_thread = thread::Builder::new()
            .name(format!("dozewall-worker-rx-{request_id}"))
            .spawn(move || {
                let reader = BufReader::new(stdout);
                let mut terminal_error_sent = false;
                for line in reader.lines().map_while(Result::ok) {
                    if let Some(ev) = parse_worker_event(&line) {
                        match ev {
                            WorkerEvent::Ready { video_hwnd_raw } => {
                                hwnd_clone.store(video_hwnd_raw, Ordering::SeqCst);
                                push_parent_signal(
                                    &queue,
                                    &display_id,
                                    request_id,
                                    RawMfEngineSignal::CanPlay,
                                );
                            }
                            WorkerEvent::Diagnostics(mut diag) => {
                                if diag.worker_pid.is_none() {
                                    diag.worker_pid = Some(child_pid);
                                }
                                if let Ok(mut guard) = diag_clone.lock() {
                                    *guard = diag;
                                }
                            }
                            WorkerEvent::FallbackNotice { reason } => {
                                push_parent_signal(
                                    &queue,
                                    &display_id,
                                    request_id,
                                    RawMfEngineSignal::FallbackToMediaEngine { reason },
                                );
                            }
                            WorkerEvent::Error { reason } => {
                                terminal_error_sent = true;
                                push_parent_signal(
                                    &queue,
                                    &display_id,
                                    request_id,
                                    RawMfEngineSignal::ErrorMessage { reason },
                                );
                            }
                        }
                    }
                }

                if !shutdown_clone.load(Ordering::SeqCst) && !terminal_error_sent {
                    push_parent_signal(
                        &queue,
                        &display_id,
                        request_id,
                        RawMfEngineSignal::ErrorMessage {
                            reason: "视频解码工作子进程意外退出".to_string(),
                        },
                    );
                }
            })
            .ok();

        Ok(Self {
            request_id,
            child,
            stdin: Some(stdin),
            video_hwnd_raw,
            shutting_down,
            diagnostics,
            reader_thread,
        })
    }

    pub fn video_hwnd_raw(&self) -> isize {
        self.video_hwnd_raw.load(Ordering::SeqCst)
    }

    pub fn query_diagnostics(&self) -> VideoDiagnostics {
        self.diagnostics
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn sync_video_viewport(&mut self, placement: HostMountPlacement) {
        let _ = self.send_command(&WorkerCommand::Sync {
            insert_after_hwnd_raw: placement.insert_after_hwnd_raw,
            client_x: placement.client_x,
            client_y: placement.client_y,
            width: placement.width,
            height: placement.height,
        });
    }

    pub fn present_window(&mut self, placement: HostMountPlacement) -> Result<(), PlatformError> {
        self.send_command(&WorkerCommand::Present {
            insert_after_hwnd_raw: placement.insert_after_hwnd_raw,
            client_x: placement.client_x,
            client_y: placement.client_y,
            width: placement.width,
            height: placement.height,
        })
    }

    pub fn play(&mut self) -> Result<(), PlatformError> {
        self.send_command(&WorkerCommand::Play)
    }

    pub fn pause(&mut self) -> Result<(), PlatformError> {
        self.send_command(&WorkerCommand::Pause)
    }

    fn send_command(&mut self, cmd: &WorkerCommand) -> Result<(), PlatformError> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(PlatformError::new("视频工作子进程输入管道已关闭"));
        };
        let line = encode_worker_command(cmd);
        writeln!(stdin, "{line}")
            .and_then(|()| stdin.flush())
            .map_err(|e| PlatformError::new(format!("向视频工作子进程发送指令失败: {e}")))
    }
}

#[cfg(target_os = "windows")]
impl Drop for SubprocessVideoSession {
    fn drop(&mut self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let _ = self.send_command(&WorkerCommand::Quit);
        // 关闭 stdin 触发子进程 EOF 兜底退出
        drop(self.stdin.take());

        // 给子进程最多 1.5 秒优雅释放 D3D11 与关闭窗口（通常 < 30ms 完成）
        let deadline = Instant::now() + Duration::from_millis(1500);
        let mut exited = false;
        while Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(Some(_)) => {
                    exited = true;
                    break;
                }
                Ok(None) => thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
        if !exited {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(target_os = "windows")]
fn push_parent_signal(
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

/// 独立视频工作子进程主入口（由 `dozewalld.exe --video-worker` 调用）。
pub fn run_video_worker_process() -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let _guard = WinProcessGuard::init_video_worker().map_err(|e| e.to_string())?;

        enum InnerSession {
            D3dZeroCopy(D3dZeroCopyVideoSession),
            MediaEngine(MfVideoSession),
        }

        impl InnerSession {
            fn video_hwnd_raw(&self) -> isize {
                match self {
                    Self::D3dZeroCopy(s) => s.video_hwnd_raw(),
                    Self::MediaEngine(s) => s.video_hwnd_raw(),
                }
            }

            fn query_diagnostics(&self) -> VideoDiagnostics {
                let mut diag = match self {
                    Self::D3dZeroCopy(s) => s.query_diagnostics(),
                    Self::MediaEngine(s) => s.query_diagnostics(),
                };
                diag.worker_pid = Some(std::process::id());
                if let Some(mem) = query_process_memory_snapshot() {
                    diag.worker_private_working_set_bytes = mem.private_working_set_bytes;
                    diag.worker_working_set_bytes = Some(mem.working_set_bytes);
                    diag.worker_private_commit_bytes = Some(mem.private_commit_bytes);
                }
                diag
            }

            fn present_window(&mut self, placement: HostMountPlacement) -> Result<(), PlatformError> {
                match self {
                    Self::D3dZeroCopy(s) => s.present_window(placement),
                    Self::MediaEngine(s) => s.present_window(placement),
                }
            }

            fn sync_video_viewport(&mut self, placement: HostMountPlacement) {
                match self {
                    Self::D3dZeroCopy(s) => s.sync_video_viewport(placement),
                    Self::MediaEngine(s) => s.sync_video_viewport(placement),
                }
            }

            fn play(&mut self) -> Result<(), PlatformError> {
                match self {
                    Self::D3dZeroCopy(s) => s.play(),
                    Self::MediaEngine(s) => s.play(),
                }
            }

            fn pause(&self) -> Result<(), PlatformError> {
                match self {
                    Self::D3dZeroCopy(s) => s.pause(),
                    Self::MediaEngine(s) => s.pause(),
                }
            }

            fn restart_if_ended(&self) {
                if let Self::MediaEngine(s) = self {
                    s.restart_if_ended();
                }
            }
        }

        fn emit_event(ev: &WorkerEvent) {
            let line = encode_worker_event(ev);
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            let _ = writeln!(lock, "{line}");
            let _ = lock.flush();
        }

        let cmd_queue: Arc<Mutex<VecDeque<WorkerCommand>>> = Arc::new(Mutex::new(VecDeque::new()));
        let cmd_queue_rx = Arc::clone(&cmd_queue);
        let _stdin_thread = thread::Builder::new()
            .name("dozewall-worker-stdin".to_string())
            .spawn(move || {
                let stdin = std::io::stdin();
                for line in stdin.lock().lines().map_while(Result::ok) {
                    if let Some(cmd) = parse_worker_command(&line) {
                        let is_quit = matches!(cmd, WorkerCommand::Quit);
                        if let Ok(mut q) = cmd_queue_rx.lock() {
                            q.push_back(cmd);
                        }
                        notify_main_loop_media_event();
                        if is_quit {
                            return;
                        }
                    }
                }
                // 父进程管道断开（EOF）：立即优雅退出子进程
                request_quit();
            });

        let signal_queue: SharedMfSignalQueue = Arc::new(Mutex::new(VecDeque::new()));
        let worker_display_id = DisplayId::new("worker-slot");
        let mut session: Option<InnerSession> = None;
        let mut current_placement: Option<HostMountPlacement> = None;
        let mut fallback_spec: Option<(PathBuf, u8, ScaleMode)> = None;
        let mut ready_emitted = false;
        let mut tick_counter: u32 = 0;

        let loop_res = run_event_loop(|event| match event {
            WinDesktopEvent::MediaEngineNotification => {
                // 1. 先处理父进程经 stdin 下发的控制指令
                let cmds: Vec<_> = match cmd_queue.lock() {
                    Ok(mut q) => q.drain(..).collect(),
                    Err(_) => Vec::new(),
                };
                for cmd in cmds {
                    match cmd {
                        WorkerCommand::Init {
                            placement,
                            volume_percent,
                            scale_mode,
                            path,
                        } => {
                            current_placement = Some(placement);
                            ready_emitted = false;
                            let path_buf = PathBuf::from(&path);
                            // 静音动态壁纸在所有 Windows 10/11（含 Win11 24H2+ 分层子窗口模式）均优先走极简 D3D11 零拷贝直出引擎；
                            // 若显卡/编码不支持 DXVA 硬解或交换链初始化受限，会在首帧前自动回退至 MediaEngine 并写入持久日志。
                            let prefer_d3d = volume_percent == 0;

                            if prefer_d3d {
                                match D3dZeroCopyVideoSession::start_async(
                                    worker_display_id.clone(),
                                    1,
                                    &path_buf,
                                    scale_mode,
                                    placement,
                                    Arc::clone(&signal_queue),
                                ) {
                                    Ok(s) => {
                                        session = Some(InnerSession::D3dZeroCopy(s));
                                        fallback_spec =
                                            Some((path_buf, volume_percent, scale_mode));
                                    }
                                    Err(err) => {
                                        emit_event(&WorkerEvent::FallbackNotice {
                                            reason: err.to_string(),
                                        });
                                        match MfVideoSession::start_async(
                                            worker_display_id.clone(),
                                            1,
                                            &path_buf,
                                            volume_percent,
                                            scale_mode,
                                            placement,
                                            Arc::clone(&signal_queue),
                                        ) {
                                            Ok(mf) => {
                                                session = Some(InnerSession::MediaEngine(mf));
                                                fallback_spec = None;
                                            }
                                            Err(mf_err) => {
                                                emit_event(&WorkerEvent::Error {
                                                    reason: mf_err.to_string(),
                                                });
                                                request_quit();
                                            }
                                        }
                                    }
                                }
                            } else {
                                match MfVideoSession::start_async(
                                    worker_display_id.clone(),
                                    1,
                                    &path_buf,
                                    volume_percent,
                                    scale_mode,
                                    placement,
                                    Arc::clone(&signal_queue),
                                ) {
                                    Ok(mf) => {
                                        session = Some(InnerSession::MediaEngine(mf));
                                        fallback_spec = None;
                                    }
                                    Err(mf_err) => {
                                        emit_event(&WorkerEvent::Error {
                                            reason: mf_err.to_string(),
                                        });
                                        request_quit();
                                    }
                                }
                            }
                        }
                        WorkerCommand::Present {
                            insert_after_hwnd_raw,
                            client_x,
                            client_y,
                            width,
                            height,
                        } => {
                            if let Some(p) = current_placement.as_mut() {
                                p.insert_after_hwnd_raw = insert_after_hwnd_raw;
                                p.client_x = client_x;
                                p.client_y = client_y;
                                p.width = width;
                                p.height = height;
                                if let Some(s) = session.as_mut()
                                    && let Err(err) = s.present_window(*p)
                                {
                                    emit_event(&WorkerEvent::Error {
                                        reason: err.to_string(),
                                    });
                                }
                            }
                        }
                        WorkerCommand::Sync {
                            insert_after_hwnd_raw,
                            client_x,
                            client_y,
                            width,
                            height,
                        } => {
                            if let Some(p) = current_placement.as_mut() {
                                p.insert_after_hwnd_raw = insert_after_hwnd_raw;
                                p.client_x = client_x;
                                p.client_y = client_y;
                                p.width = width;
                                p.height = height;
                                if let Some(s) = session.as_mut() {
                                    s.sync_video_viewport(*p);
                                }
                            }
                        }
                        WorkerCommand::Play => {
                            if let Some(s) = session.as_mut() {
                                if let Err(err) = s.play() {
                                    emit_event(&WorkerEvent::Error {
                                        reason: err.to_string(),
                                    });
                                } else {
                                    emit_event(&WorkerEvent::Diagnostics(s.query_diagnostics()));
                                }
                            }
                        }
                        WorkerCommand::Pause => {
                            if let Some(s) = session.as_ref() {
                                let _ = s.pause();
                                emit_event(&WorkerEvent::Diagnostics(s.query_diagnostics()));
                            }
                        }
                        WorkerCommand::Quit => {
                            request_quit();
                        }
                    }
                }

                // 2. 处理子进程内部视频引擎投递的异步状态通知
                let signals: Vec<_> = match signal_queue.lock() {
                    Ok(mut q) => q.drain(..).collect(),
                    Err(_) => Vec::new(),
                };
                for item in signals {
                    match item.signal {
                        RawMfEngineSignal::ViewportReady => {
                            if let (Some(s), Some(p)) = (session.as_mut(), current_placement) {
                                s.sync_video_viewport(p);
                            }
                        }
                        RawMfEngineSignal::CanPlay => {
                            if let Some(s) = session.as_mut() {
                                if !ready_emitted {
                                    ready_emitted = true;
                                    fallback_spec = None;
                                    emit_event(&WorkerEvent::Diagnostics(s.query_diagnostics()));
                                    emit_event(&WorkerEvent::Ready {
                                        video_hwnd_raw: s.video_hwnd_raw(),
                                    });
                                } else if let Some(p) = current_placement {
                                    s.sync_video_viewport(p);
                                }
                            }
                        }
                        RawMfEngineSignal::Ended => {
                            if let Some(s) = session.as_ref() {
                                s.restart_if_ended();
                            }
                        }
                        RawMfEngineSignal::FallbackToMediaEngine { reason } => {
                            if !ready_emitted
                                && let (Some((path, vol, scale)), Some(p)) =
                                    (fallback_spec.take(), current_placement)
                            {
                                emit_event(&WorkerEvent::FallbackNotice { reason });
                                // 先彻底销毁失败的 D3D11 会话，再启动 MediaEngine 兜底
                                session = None;
                                match MfVideoSession::start_async(
                                    worker_display_id.clone(),
                                    1,
                                    &path,
                                    vol,
                                    scale,
                                    p,
                                    Arc::clone(&signal_queue),
                                ) {
                                    Ok(mf) => {
                                        session = Some(InnerSession::MediaEngine(mf));
                                    }
                                    Err(err) => {
                                        emit_event(&WorkerEvent::Error {
                                            reason: err.to_string(),
                                        });
                                        request_quit();
                                    }
                                }
                            }
                        }
                        RawMfEngineSignal::Error { code, hresult } => {
                            emit_event(&WorkerEvent::Error {
                                reason: format!(
                                    "Windows MediaEngine 视频解码错误 (code={code}, hr=0x{hresult:08X})"
                                ),
                            });
                            request_quit();
                        }
                        RawMfEngineSignal::ErrorMessage { reason } => {
                            emit_event(&WorkerEvent::Error { reason });
                            request_quit();
                        }
                    }
                }
            }
            WinDesktopEvent::EnvironmentCheckTick => {
                // 每 4 个 500ms 周期（约 2 秒）向父进程回传一次最新子进程内存与显卡显存快照
                tick_counter = tick_counter.wrapping_add(1);
                if ready_emitted
                    && tick_counter.is_multiple_of(4)
                    && let Some(s) = session.as_ref()
                {
                    emit_event(&WorkerEvent::Diagnostics(s.query_diagnostics()));
                }
            }
            WinDesktopEvent::ShellRestarted
            | WinDesktopEvent::DisplayLayoutChanged
            | WinDesktopEvent::DiagnosticsTimer
            | WinDesktopEvent::TrayContextMenuRequested
            | WinDesktopEvent::TrayDoubleClicked
            | WinDesktopEvent::IpcCommandReceived
            | WinDesktopEvent::DesktopBlankDoubleClicked
            | WinDesktopEvent::SystemThemeChanged
            | WinDesktopEvent::HotkeyPressed(_) => {}
        });

        // 显式先销毁视频会话（释放 D3D11 + 销毁 video_hwnd），再让 _guard 执行 MFShutdown / CoUninitialize
        drop(session);
        loop_res.map_err(|e| e.to_string())
    }

    #[cfg(not(target_os = "windows"))]
    {
        Err("独立视频工作子进程仅可在 Windows 系统上运行".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_command_roundtrip_preserves_unicode_path_and_placement() {
        let cmd = WorkerCommand::Init {
            placement: HostMountPlacement {
                parent_hwnd_raw: 123456,
                insert_after_hwnd_raw: 654321,
                client_x: -1920,
                client_y: 0,
                width: 2560,
                height: 1440,
                needs_layered_child: true,
            },
            volume_percent: 35,
            scale_mode: ScaleMode::Fit,
            path: r"C:\ruanjian\motrix\动态壁纸\next 4k.mp4".to_string(),
        };
        let encoded = encode_worker_command(&cmd);
        assert_eq!(parse_worker_command(&encoded), Some(cmd));
    }

    #[test]
    fn worker_diagnostics_event_roundtrip_preserves_metrics() {
        let diag = VideoDiagnostics {
            engine_label: "D3D11 零拷贝直出 (IMFSourceReader + VideoProcessorBlt)".to_string(),
            worker_pid: Some(4321),
            worker_private_working_set_bytes: Some(150 * 1024 * 1024),
            worker_working_set_bytes: Some(180 * 1024 * 1024),
            worker_private_commit_bytes: Some(260 * 1024 * 1024),
            native_size: Some((3830, 1900)),
            target_size: (2560, 1440),
            gpu_name: Some("NVIDIA GeForce RTX 4060 Ti".to_string()),
            gpu_dedicated_capacity_bytes: Some(7949 * 1024 * 1024),
            gpu_shared_capacity_bytes: Some(16260 * 1024 * 1024),
            gpu_local_usage_bytes: Some(187 * 1024 * 1024),
            gpu_non_local_usage_bytes: Some(24 * 1024 * 1024),
        };
        let encoded = encode_worker_event(&WorkerEvent::Diagnostics(diag.clone()));
        let Some(WorkerEvent::Diagnostics(parsed)) = parse_worker_event(&encoded) else {
            panic!("expected Diagnostics event");
        };
        assert_eq!(parsed.engine_label, diag.engine_label);
        assert_eq!(parsed.worker_pid, diag.worker_pid);
        assert_eq!(
            parsed.worker_private_working_set_bytes,
            diag.worker_private_working_set_bytes
        );
        assert_eq!(parsed.native_size, diag.native_size);
        assert_eq!(parsed.gpu_name, diag.gpu_name);
        assert_eq!(parsed.gpu_local_usage_bytes, diag.gpu_local_usage_bytes);
        assert_eq!(
            parsed.gpu_non_local_usage_bytes,
            diag.gpu_non_local_usage_bytes
        );
    }
}
