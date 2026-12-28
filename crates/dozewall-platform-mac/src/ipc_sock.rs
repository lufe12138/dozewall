//! macOS 本地 Unix 域套接字 IPC 通道（`~/Library/Application Support/DozeWall/dozewalld-v1.sock`）。
//!
//! 严禁监听任何 TCP 端口；收到 `dozewall-ui` 请求后通过主调度队列立即唤醒 AppKit 主线程处理，空闲时 0% CPU。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
#[cfg(unix)]
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[cfg(unix)]
use dozewall_core::ipc::{decode_ipc_line, encode_ipc_line};
use dozewall_core::ipc::{DaemonResponse, UiToDaemonCommand};
use dozewall_core::traits::PlatformError;

#[cfg(target_os = "macos")]
use crate::runtime::notify_main_loop_ipc_command;

/// 由 IPC 监听线程投递给守护主线程处理的单条请求。
pub struct PendingIpcRequest {
    pub command: UiToDaemonCommand,
    reply_tx: mpsc::Sender<DaemonResponse>,
}

impl PendingIpcRequest {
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

/// 后台守护进程的本地 Unix 域套接字服务端（RAII 自动安全清理 socket 文件）。
pub struct LocalIpcServer {
    #[cfg(unix)]
    endpoint: String,
    stop_flag: Arc<AtomicBool>,
    queue: IpcCommandQueue,
    #[cfg(unix)]
    thread: Option<JoinHandle<()>>,
}

impl LocalIpcServer {
    pub fn start_default() -> Result<Self, PlatformError> {
        Self::start_on(&default_ipc_endpoint())
    }

    pub fn start_on(endpoint: &str) -> Result<Self, PlatformError> {
        #[cfg(unix)]
        {
            let stop_flag = Arc::new(AtomicBool::new(false));
            let queue = IpcCommandQueue::new();
            let listener = unix_sock::bind_listener(endpoint)?;
            let thread_stop = stop_flag.clone();
            let thread_queue = queue.clone();
            let handle = thread::Builder::new()
                .name("dozewall-ipc-mac".to_string())
                .spawn(move || {
                    unix_sock::run_server_loop(listener, &thread_stop, &thread_queue);
                })
                .map_err(|e| PlatformError::new(format!("启动本地套接字监听线程失败: {e}")))?;
            Ok(Self {
                endpoint: endpoint.to_string(),
                stop_flag,
                queue,
                thread: Some(handle),
            })
        }

        #[cfg(not(unix))]
        {
            let _ = endpoint;
            Err(PlatformError::new("Unix 域套接字仅在 macOS/Unix 平台可用"))
        }
    }

    pub fn drain_pending(&self) -> Vec<PendingIpcRequest> {
        self.queue.drain_all()
    }
}

impl Drop for LocalIpcServer {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        #[cfg(unix)]
        {
            let _ = std::os::unix::net::UnixStream::connect(&self.endpoint);
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            let _ = std::fs::remove_file(&self.endpoint);
        }
    }
}

/// 返回 macOS 本地 IPC 套接字路径。
pub fn default_ipc_endpoint() -> String {
    dozewall_core::config::app_data_dir()
        .join("dozewalld-v1.sock")
        .to_string_lossy()
        .into_owned()
}

/// 客户端向运行中的 `dozewalld` 发送单条控制指令并等待回复。
pub fn send_ipc_command(
    cmd: &UiToDaemonCommand,
    timeout: Duration,
) -> Result<DaemonResponse, PlatformError> {
    send_ipc_command_to(&default_ipc_endpoint(), cmd, timeout)
}

pub fn send_ipc_command_to(
    endpoint: &str,
    cmd: &UiToDaemonCommand,
    timeout: Duration,
) -> Result<DaemonResponse, PlatformError> {
    #[cfg(unix)]
    {
        unix_sock::send_client_command(endpoint, cmd, timeout)
    }

    #[cfg(not(unix))]
    {
        let _ = (endpoint, cmd, timeout);
        Err(PlatformError::new("Unix 域套接字仅在 macOS/Unix 平台可用"))
    }
}

#[cfg(unix)]
mod unix_sock {
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    pub(super) fn bind_listener(endpoint: &str) -> Result<UnixListener, PlatformError> {
        let path = Path::new(endpoint);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| PlatformError::new(format!("创建 IPC 套接字目录失败: {e}")))?;
        }
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        let listener = UnixListener::bind(path)
            .map_err(|e| PlatformError::new(format!("绑定本地套接字失败 ({endpoint}): {e}")))?;
        // 仅允许当前用户读写该本地套接字
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        Ok(listener)
    }

    pub(super) fn run_server_loop(
        listener: UnixListener,
        stop_flag: &AtomicBool,
        queue: &IpcCommandQueue,
    ) {
        for incoming in listener.incoming() {
            if stop_flag.load(Ordering::SeqCst) {
                break;
            }
            let Ok(stream) = incoming else {
                continue;
            };
            handle_stream(stream, queue);
        }
    }

    fn handle_stream(mut stream: UnixStream, queue: &IpcCommandQueue) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

        let mut reader = BufReader::new(match stream.try_clone() {
            Ok(s) => s,
            Err(_) => return,
        });
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }

        let response = match decode_ipc_line::<UiToDaemonCommand>(&line) {
            Ok(command) => {
                let (reply_tx, reply_rx) = mpsc::channel();
                queue.push(PendingIpcRequest { command, reply_tx });
                #[cfg(target_os = "macos")]
                notify_main_loop_ipc_command();
                reply_rx
                    .recv_timeout(Duration::from_secs(8))
                    .unwrap_or_else(|_| DaemonResponse::Error {
                        reason: "后台守护主线程响应超时".to_string(),
                    })
            }
            Err(err) => DaemonResponse::Error {
                reason: format!("IPC 指令格式错误: {err}"),
            },
        };

        if let Ok(encoded) = encode_ipc_line(&response) {
            let _ = stream.write_all(&encoded);
            let _ = stream.flush();
        }
    }

    pub(super) fn send_client_command(
        endpoint: &str,
        cmd: &UiToDaemonCommand,
        timeout: Duration,
    ) -> Result<DaemonResponse, PlatformError> {
        let mut stream = UnixStream::connect(endpoint)
            .map_err(|e| PlatformError::new(format!("连接后台守护进程失败（服务未运行）: {e}")))?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));

        let payload = encode_ipc_line(cmd).map_err(PlatformError::new)?;
        stream
            .write_all(&payload)
            .map_err(|e| PlatformError::new(format!("发送指令失败: {e}")))?;
        stream
            .flush()
            .map_err(|e| PlatformError::new(format!("刷新 IPC 通道失败: {e}")))?;

        let mut reader = BufReader::new(stream);
        let mut resp_line = String::new();
        reader
            .read_line(&mut resp_line)
            .map_err(|e| PlatformError::new(format!("读取守护响应失败: {e}")))?;
        decode_ipc_line::<DaemonResponse>(&resp_line).map_err(PlatformError::new)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn mac_unix_socket_ipc_roundtrip_ping() {
        let endpoint = std::env::temp_dir()
            .join(format!("dozewall-mac-ipc-test-{}.sock", std::process::id()))
            .to_string_lossy()
            .into_owned();
        let server = LocalIpcServer::start_on(&endpoint).expect("start mac ipc server");

        let client_endpoint = endpoint.clone();
        let client = thread::spawn(move || {
            send_ipc_command_to(
                &client_endpoint,
                &UiToDaemonCommand::Ping,
                Duration::from_secs(2),
            )
        });

        for _ in 0..80 {
            let pending = server.drain_pending();
            if !pending.is_empty() {
                for req in pending {
                    assert_eq!(req.command, UiToDaemonCommand::Ping);
                    req.respond(DaemonResponse::Pong {
                        version: "0.6.4".to_string(),
                    });
                }
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        let resp = client.join().expect("join").expect("ping response");
        assert_eq!(
            resp,
            DaemonResponse::Pong {
                version: "0.6.4".to_string()
            }
        );
    }
}
