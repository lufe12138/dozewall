//! WebView 前端与原生 Rust 宿主之间的强类型 RPC 信封定义。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 前端通过 `window.ipc.postMessage(...)` 发往 Rust 宿主的单次调用请求。
#[derive(Debug, Clone, Deserialize)]
pub struct UiRpcRequest {
    pub id: u64,
    pub action: String,
    #[serde(default)]
    pub payload: Value,
}

/// Rust 宿主回传给前端对应 Promise 的结构化响应。
#[derive(Debug, Clone, Serialize)]
pub struct UiRpcResponse {
    pub id: u64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl UiRpcResponse {
    pub fn ok<T: Serialize>(id: u64, data: T) -> Self {
        match serde_json::to_value(data) {
            Ok(val) => Self {
                id,
                ok: true,
                data: Some(val),
                error: None,
            },
            Err(err) => Self::err(id, format!("序列化返回数据失败: {err}")),
        }
    }

    pub fn err(id: u64, message: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            data: None,
            error: Some(message.into()),
        }
    }
}

/// Rust 宿主异步主动推送给前端的事件（例如下载进度条更新）。
#[derive(Debug, Clone, Serialize)]
pub struct UiPushEvent {
    pub event: String,
    pub payload: Value,
}

/// 主事件循环接收到的跨线程 UI 回调指令。
#[derive(Debug)]
pub enum UiHostEvent {
    RpcReply(UiRpcResponse),
    Push(UiPushEvent),
    /// 远程更新安装程序已成功启动，优雅退出管理窗口释放文件占用。
    ExitApp,
}

/// 构造安全转义的回调脚本（通过 `serde_json` 保证无注入风险）。
pub fn build_reply_script(resp: &UiRpcResponse) -> Option<String> {
    let json = serde_json::to_string(resp).ok()?;
    Some(format!(
        "window.__dozewallReply && window.__dozewallReply({json});"
    ))
}

/// 构造异步事件推送脚本。
pub fn build_push_script(ev: &UiPushEvent) -> Option<String> {
    let json = serde_json::to_string(ev).ok()?;
    Some(format!(
        "window.__dozewallEvent && window.__dozewallEvent({json});"
    ))
}
