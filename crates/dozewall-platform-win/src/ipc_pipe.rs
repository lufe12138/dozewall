//! 本地轻量进程间通信通道（Windows 命名管道 `\\.\pipe\dozewalld-v1`，Unix 平台回退至本地域套接字）。
//!
//! 设计约束：
//! - 严禁监听任何 TCP/HTTP 端口，Windows 管道启用 `PIPE_REJECT_REMOTE_CLIENTS` 杜绝局域网远程访问；
//! - 服务端采用单后台阻塞监听线程，空闲时 0% CPU；收到命令后通过事件队列唤醒主线程处理并同步回传响应。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use dozewall_core::ipc::{
    DaemonResponse, UiToDaemonCommand, WINDOWS_IPC_PIPE_NAME, decode_ipc_line, encode_ipc_line,
};
use dozewall_core::traits::PlatformError;

#[cfg(target_os = "windows")]
use crate::runtime::notify_main_loop_ipc_command;

/// 由 IPC 监听线程投递给守护主线程处理的单条请求。
pub struct PendingIpcRequest {
    pub command: UiToDaemonCommand,
    reply_tx: mpsc::Sender<DaemonResponse>,
}

impl PendingIpcRequest {
    /// 将守护主线程的计算结果回传给等待中的 `dozewall-ui` 客户端。
    pub fn respond(self, response: DaemonResponse) {
        let _ = self.reply_tx.send(response);
    }
}

/// 跨线程待处理 IPC 请求队列。
#[derive(Clone, Default)]
pub struct IpcCommandQueue {
    inner: Arc<Mutex<VecDeque<PendingIpcRequest>>>,
}

impl IpcCommandQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&self, req: PendingIpcRequest) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.push_back(req);
        }
    }

    pub fn drain_all(&self) -> Vec<PendingIpcRequest> {
        let Ok(mut guard) = self.inner.lock() else {
            return Vec::new();
        };
        guard.drain(..).collect()
    }
}

/// 后台守护进程的本地 IPC 服务端（RAII 自动安全停止监听线程）。
pub struct LocalIpcServer {
    endpoint: String,
    stop_flag: Arc<AtomicBool>,
    queue: IpcCommandQueue,
    thread: Option<JoinHandle<()>>,
}

impl LocalIpcServer {
    /// 启动默认端点监听（Windows 使用 `\\.\pipe\dozewalld-v1`，Unix 使用用户配置目录下 `.sock`）。
    pub fn start_default() -> Result<Self, PlatformError> {
        Self::start_on(&default_ipc_endpoint())
    }

    /// 在指定端点上启动本地 IPC 监听线程。
    pub fn start_on(endpoint: &str) -> Result<Self, PlatformError> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let queue = IpcCommandQueue::new();

        let thread_endpoint = endpoint.to_string();
        let thread_stop = stop_flag.clone();
        let thread_queue = queue.clone();

        #[cfg(target_os = "windows")]
        let handle = thread::Builder::new()
            .name("dozewall-ipc-win".to_string())
            .spawn(move || {
                win_pipe::run_server_loop(&thread_endpoint, &thread_stop, &thread_queue);
            })
            .map_err(|e| PlatformError::new(format!("启动 Windows 管道监听线程失败: {e}")))?;

        #[cfg(unix)]
        let handle = {
            let listener = unix_sock::bind_listener(&thread_endpoint)?;
            thread::Builder::new()
                .name("dozewall-ipc-unix".to_string())
                .spawn(move || {
                    unix_sock::run_server_loop(listener, &thread_stop, &thread_queue);
                })
                .map_err(|e| PlatformError::new(format!("启动本地套接字监听线程失败: {e}")))?
        };

        Ok(Self {
            endpoint: endpoint.to_string(),
            stop_flag,
            queue,
            thread: Some(handle),
        })
    }

    /// 排空当前所有已到达、等待守护主线程执行的 IPC 请求。
    pub fn drain_pending(&self) -> Vec<PendingIpcRequest> {
        self.queue.drain_all()
    }
}

impl Drop for LocalIpcServer {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        // 通过一次轻量连接唤醒阻塞等待客户端的监听线程，确保快速无泄漏退出
        let _ = wake_blocking_server(&self.endpoint);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(&self.endpoint);
        }
    }
}

/// 返回当前平台的默认本地 IPC 端点地址。
pub fn default_ipc_endpoint() -> String {
    #[cfg(target_os = "windows")]
    {
        WINDOWS_IPC_PIPE_NAME.to_string()
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = WINDOWS_IPC_PIPE_NAME;
        dozewall_core::config::app_data_dir()
            .join("dozewalld-v1.sock")
            .to_string_lossy()
            .into_owned()
    }
}

/// 向正在运行的默认后台守护进程发送一条指令并等待响应。
pub fn send_ipc_command(
    command: &UiToDaemonCommand,
    timeout: Duration,
) -> Result<DaemonResponse, PlatformError> {
    send_ipc_command_to(&default_ipc_endpoint(), command, timeout)
}

/// 向指定本地 IPC 端点发送一条指令并等待响应。
pub fn send_ipc_command_to(
    endpoint: &str,
    command: &UiToDaemonCommand,
    timeout: Duration,
) -> Result<DaemonResponse, PlatformError> {
    #[cfg(target_os = "windows")]
    {
        win_pipe::send_command(endpoint, command, timeout)
    }

    #[cfg(unix)]
    {
        unix_sock::send_command(endpoint, command, timeout)
    }
}

fn dispatch_line_to_queue(line: &str, queue: &IpcCommandQueue) -> DaemonResponse {
    let command = match decode_ipc_line::<UiToDaemonCommand>(line) {
        Ok(cmd) => cmd,
        Err(reason) => return DaemonResponse::Error { reason },
    };

    let (reply_tx, reply_rx) = mpsc::channel();
    queue.push(PendingIpcRequest { command, reply_tx });

    #[cfg(target_os = "windows")]
    notify_main_loop_ipc_command();

    match reply_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(resp) => resp,
        Err(_) => DaemonResponse::Error {
            reason: "后台守护主循环处理指令超时".to_string(),
        },
    }
}

fn wake_blocking_server(endpoint: &str) -> Result<(), PlatformError> {
    #[cfg(target_os = "windows")]
    {
        win_pipe::poke_pipe(endpoint);
        Ok(())
    }

    #[cfg(unix)]
    {
        let _ = std::os::unix::net::UnixStream::connect(endpoint);
        Ok(())
    }
}

#[cfg(target_os = "windows")]
mod win_pipe {
    use super::*;
    use dozewall_core::ipc::MAX_IPC_LINE_BYTES;

    use windows::Win32::Foundation::{
        CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE,
        INVALID_HANDLE_VALUE,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        FILE_SHARE_NONE, FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
    };
    use windows::core::{HSTRING, PCWSTR};

    const PIPE_BUFFER_SIZE: u32 = 64 * 1024;
    const PIPE_MAX_INSTANCES: u32 = 8;

    pub fn run_server_loop(endpoint: &str, stop_flag: &AtomicBool, queue: &IpcCommandQueue) {
        let pipe_name = HSTRING::from(endpoint);

        while !stop_flag.load(Ordering::SeqCst) {
            let handle = unsafe {
                CreateNamedPipeW(
                    PCWSTR(pipe_name.as_ptr()),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_MAX_INSTANCES,
                    PIPE_BUFFER_SIZE,
                    PIPE_BUFFER_SIZE,
                    5000,
                    None,
                )
            };

            if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
                thread::sleep(Duration::from_millis(120));
                continue;
            }

            let connected = unsafe {
                match ConnectNamedPipe(handle, None) {
                    Ok(()) => true,
                    Err(err) => err.code() == ERROR_PIPE_CONNECTED.to_hresult(),
                }
            };

            if stop_flag.load(Ordering::SeqCst) {
                unsafe {
                    let _ = DisconnectNamedPipe(handle);
                    let _ = CloseHandle(handle);
                }
                break;
            }

            if connected {
                handle_client_connection(handle, queue);
            }

            unsafe {
                let _ = FlushFileBuffers(handle);
                let _ = DisconnectNamedPipe(handle);
                let _ = CloseHandle(handle);
            }
        }
    }

    fn handle_client_connection(handle: HANDLE, queue: &IpcCommandQueue) {
        let Some(line) = read_line_from_handle(handle) else {
            return;
        };
        if line.trim().is_empty() {
            return;
        }
        let response = dispatch_line_to_queue(&line, queue);
        if let Ok(bytes) = encode_ipc_line(&response) {
            let _ = write_all_to_handle(handle, &bytes);
        }
    }

    pub fn poke_pipe(endpoint: &str) {
        let pipe_name = HSTRING::from(endpoint);
        unsafe {
            if let Ok(h) = CreateFileW(
                PCWSTR(pipe_name.as_ptr()),
                (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            ) && !h.is_invalid()
            {
                let _ = CloseHandle(h);
            }
        }
    }

    pub fn send_command(
        endpoint: &str,
        command: &UiToDaemonCommand,
        timeout: Duration,
    ) -> Result<DaemonResponse, PlatformError> {
        let payload = encode_ipc_line(command).map_err(PlatformError::new)?;
        let pipe_name = HSTRING::from(endpoint);
        let timeout_ms = timeout.as_millis().clamp(200, 15_000) as u32;

        let handle = open_pipe_with_retry(&pipe_name, timeout_ms)?;

        let result = (|| {
            write_all_to_handle(handle, &payload)?;
            unsafe {
                let _ = FlushFileBuffers(handle);
            }
            let reply_line = read_line_from_handle(handle)
                .ok_or_else(|| PlatformError::new("读取后台守护响应失败或连接已提前关闭"))?;
            decode_ipc_line::<DaemonResponse>(&reply_line).map_err(PlatformError::new)
        })();

        unsafe {
            let _ = CloseHandle(handle);
        }
        result
    }

    fn open_pipe_with_retry(pipe_name: &HSTRING, timeout_ms: u32) -> Result<HANDLE, PlatformError> {
        for attempt in 0..3 {
            let res = unsafe {
                CreateFileW(
                    PCWSTR(pipe_name.as_ptr()),
                    (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    None,
                )
            };
            match res {
                Ok(h) if !h.is_invalid() => return Ok(h),
                Ok(_) => {
                    return Err(PlatformError::new("打开后台守护管道返回无效句柄"));
                }
                Err(err) if err.code() == ERROR_PIPE_BUSY.to_hresult() && attempt < 2 => {
                    let waited = unsafe { WaitNamedPipeW(PCWSTR(pipe_name.as_ptr()), timeout_ms) };
                    if !waited.as_bool() {
                        return Err(PlatformError::new("等待后台守护管道空闲超时"));
                    }
                }
                Err(err) if err.code() == ERROR_FILE_NOT_FOUND.to_hresult() => {
                    return Err(PlatformError::new("后台守护进程 dozewalld 当前未运行"));
                }
                Err(err) => {
                    return Err(PlatformError::new(format!("连接后台守护管道失败: {err}")));
                }
            }
        }
        Err(PlatformError::new("后台守护管道持续繁忙，请稍后重试"))
    }

    fn write_all_to_handle(handle: HANDLE, mut data: &[u8]) -> Result<(), PlatformError> {
        while !data.is_empty() {
            let mut written: u32 = 0;
            unsafe {
                WriteFile(handle, Some(data), Some(&raw mut written), None)
                    .map_err(|e| PlatformError::new(format!("写入后台管道失败: {e}")))?;
            }
            if written == 0 {
                return Err(PlatformError::new("写入后台管道返回 0 字节"));
            }
            data = &data[written as usize..];
        }
        Ok(())
    }

    fn read_line_from_handle(handle: HANDLE) -> Option<String> {
        let mut collected = Vec::with_capacity(512);
        let mut chunk = [0u8; 4096];
        loop {
            let mut bytes_read: u32 = 0;
            let ok = unsafe {
                ReadFile(
                    handle,
                    Some(&mut chunk),
                    Some(&raw mut bytes_read),
                    None,
                )
                .is_ok()
            };
            if !ok || bytes_read == 0 {
                break;
            }
            let slice = &chunk[..bytes_read as usize];
            if let Some(pos) = slice.iter().position(|&b| b == b'\n') {
                collected.extend_from_slice(&slice[..=pos]);
                break;
            }
            collected.extend_from_slice(slice);
            if collected.len() > MAX_IPC_LINE_BYTES {
                return None;
            }
        }
        if collected.is_empty() {
            return None;
        }
        String::from_utf8(collected).ok()
    }
}

#[cfg(unix)]
mod unix_sock {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;

    pub fn bind_listener(endpoint: &str) -> Result<UnixListener, PlatformError> {
        let path = Path::new(endpoint);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if path.exists() {
            let _ = std::fs::remove_file(path);
        }
        UnixListener::bind(path)
            .map_err(|e| PlatformError::new(format!("创建本地套接字失败 ({endpoint}): {e}")))
    }

    pub fn run_server_loop(
        listener: UnixListener,
        stop_flag: &AtomicBool,
        queue: &IpcCommandQueue,
    ) {
        for stream_res in listener.incoming() {
            if stop_flag.load(Ordering::SeqCst) {
                break;
            }
            let Ok(mut stream) = stream_res else {
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

            let mut line = String::new();
            let mut reader = BufReader::new(&stream);
            if reader.read_line(&mut line).is_ok() && !line.trim().is_empty() {
                let response = dispatch_line_to_queue(&line, queue);
                if let Ok(bytes) = encode_ipc_line(&response) {
                    let _ = stream.write_all(&bytes);
                    let _ = stream.flush();
                }
            }
        }
    }

    pub fn send_command(
        endpoint: &str,
        command: &UiToDaemonCommand,
        timeout: Duration,
    ) -> Result<DaemonResponse, PlatformError> {
        let payload = encode_ipc_line(command).map_err(PlatformError::new)?;
        let mut stream = UnixStream::connect(endpoint)
            .map_err(|_| PlatformError::new("后台守护进程 dozewalld 当前未运行"))?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
        stream
            .write_all(&payload)
            .map_err(|e| PlatformError::new(format!("写入本地套接字失败: {e}")))?;
        stream
            .flush()
            .map_err(|e| PlatformError::new(format!("刷新本地套接字失败: {e}")))?;

        let mut line = String::new();
        let mut reader = BufReader::new(&stream);
        let n = reader
            .read_line(&mut line)
            .map_err(|e| PlatformError::new(format!("读取后台响应失败: {e}")))?;
        if n == 0 {
            return Err(PlatformError::new("后台守护连接已关闭"));
        }
        decode_ipc_line::<DaemonResponse>(&line).map_err(PlatformError::new)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn local_ipc_server_and_client_roundtrip_ping() {
        let sock = std::env::temp_dir()
            .join(format!("dozewall-ipc-test-{}.sock", std::process::id()))
            .to_string_lossy()
            .into_owned();
        let server = LocalIpcServer::start_on(&sock).expect("start server");

        let client_sock = sock.clone();
        let client_thread = thread::spawn(move || {
            send_ipc_command_to(&client_sock, &UiToDaemonCommand::Ping, Duration::from_secs(3))
        });

        // 模拟守护主循环拉取队列并回复
        let mut replied = false;
        for _ in 0..100 {
            let pending = server.drain_pending();
            if let Some(req) = pending.into_iter().next() {
                assert_eq!(req.command, UiToDaemonCommand::Ping);
                req.respond(DaemonResponse::Pong {
                    version: "0.4.0".to_string(),
                });
                replied = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(replied, "server should have received Ping");

        let resp = client_thread.join().unwrap().expect("client response");
        assert_eq!(
            resp,
            DaemonResponse::Pong {
                version: "0.4.0".to_string()
            }
        );
        drop(server);
    }
}
