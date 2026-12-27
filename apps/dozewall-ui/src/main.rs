// 正式发布时隐藏黑色命令行窗口，仅展示原生管理中心窗口
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod daemon_client;
mod handlers;
mod library;
mod rpc;

use std::borrow::Cow;
use std::io::Cursor;
use std::sync::Arc;
use std::thread;

use dozewall_core::config::app_data_dir;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::{Icon, WindowBuilder};
use wry::http::{Response, StatusCode, header};
use wry::{WebContext, WebViewBuilder};

use crate::handlers::{UiAppState, commit_imported_items, handle_rpc_async};
use crate::library::{
    mime_for_path, pick_local_wallpapers, read_file_range, resolve_allowed_media_path,
};
use crate::rpc::{UiHostEvent, UiRpcRequest, UiRpcResponse, build_push_script, build_reply_script};

const INDEX_HTML: &str = include_str!("../ui/index.html");
const STYLES_CSS: &str = include_str!("../ui/styles.css");
const APP_JS: &str = include_str!("../ui/app.js");
const LOGO_1A_PNG: &[u8] = include_bytes!("../assets/logo_1a.png");

fn app_entry_url() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "http://dozewall.localhost/index.html"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "dozewall://localhost/index.html"
    }
}

fn load_window_icon() -> Option<Icon> {
    let decoder = png::Decoder::new(Cursor::new(LOGO_1A_PNG));
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf[..info.buffer_size()].to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &[r, g, b] in buf[..info.buffer_size()].as_chunks::<3>().0 {
                out.extend_from_slice(&[r, g, b, 255]);
            }
            out
        }
        _ => return None,
    };
    Icon::from_rgba(rgba, info.width, info.height).ok()
}

fn empty_response() -> Response<Cow<'static, [u8]>> {
    Response::new(Cow::Borrowed(b"".as_slice()))
}

fn handle_custom_protocol(
    state: &UiAppState,
    request: wry::http::Request<Vec<u8>>,
) -> Response<Cow<'static, [u8]>> {
    let path = request.uri().path();
    let query = request.uri().query().unwrap_or("");

    // 1. 内置静态 UI 资源
    let static_asset: Option<(&'static str, &'static [u8])> = match path {
        "/" | "/index.html" => Some(("text/html; charset=utf-8", INDEX_HTML.as_bytes())),
        "/styles.css" => Some(("text/css; charset=utf-8", STYLES_CSS.as_bytes())),
        "/app.js" => Some(("application/javascript; charset=utf-8", APP_JS.as_bytes())),
        "/logo_1a.png" => Some(("image/png", LOGO_1A_PNG)),
        _ => None,
    };

    if let Some((mime, bytes)) = static_asset {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime)
            .header(header::CACHE_CONTROL, "no-store")
            .body(Cow::Borrowed(bytes))
            .unwrap_or_else(|_| empty_response());
    }

    // 2. 安全白名单本地媒体流（仅允许读取已入库本地壁纸或封面缓存，支持 HTTP Range 视频首帧）
    if let Some(item_id) = path.strip_prefix("/media/") {
        let prefer_thumb = query.contains("thumb=1");
        let cfg = state.snapshot_config();
        let Some(file_path) = resolve_allowed_media_path(&cfg, item_id, prefer_thumb) else {
            return Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Cow::Borrowed(b"Not Found".as_slice()))
                .unwrap_or_else(|_| empty_response());
        };

        let range_hdr = request
            .headers()
            .get(header::RANGE)
            .and_then(|v| v.to_str().ok());
        match read_file_range(&file_path, range_hdr) {
            Ok(chunk) => {
                let mut builder = Response::builder()
                    .status(
                        StatusCode::from_u16(chunk.status_code).unwrap_or(StatusCode::OK),
                    )
                    .header(header::CONTENT_TYPE, mime_for_path(&file_path))
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CACHE_CONTROL, "private, max-age=60");
                if let Some((start, end, total)) = chunk.content_range {
                    builder = builder.header(
                        header::CONTENT_RANGE,
                        format!("bytes {start}-{end}/{total}"),
                    );
                }
                return builder
                    .body(Cow::Owned(chunk.bytes))
                    .unwrap_or_else(|_| empty_response());
            }
            Err(_) => {
                return Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .body(Cow::Borrowed(b"Read Error".as_slice()))
                    .unwrap_or_else(|_| empty_response());
            }
        }
    }

    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .body(Cow::Borrowed(b"Not Found".as_slice()))
        .unwrap_or_else(|_| empty_response())
}

fn main() {
    let state = Arc::new(UiAppState::load());
    let event_loop = EventLoopBuilder::<UiHostEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let mut win_builder = WindowBuilder::new()
        .with_title("DozeWall")
        .with_inner_size(LogicalSize::new(1240.0, 800.0))
        .with_min_inner_size(LogicalSize::new(920.0, 620.0));
    if let Some(icon) = load_window_icon() {
        win_builder = win_builder.with_window_icon(Some(icon));
    }

    let window = win_builder
        .build(&event_loop)
        .expect("创建 DozeWall 管理窗口失败");

    let webview_data_dir = app_data_dir().join("webview2");
    let mut web_context = WebContext::new(Some(webview_data_dir));

    let proto_state = state.clone();
    let ipc_state = state.clone();
    let ipc_proxy = proxy.clone();

    let webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_custom_protocol("dozewall".into(), move |_id, request| {
            handle_custom_protocol(&proto_state, request)
        })
        .with_ipc_handler(move |msg| {
            let raw = msg.into_body();
            let req: UiRpcRequest = match serde_json::from_str(&raw) {
                Ok(r) => r,
                Err(_) => return,
            };

            // 文件选择对话框需要在 UI 线程安全触发，避免 macOS AppKit 跨线程断言
            if req.action == "import_local_files" {
                let picked = pick_local_wallpapers();
                let resp = match commit_imported_items(&ipc_state, picked) {
                    Ok(data) => UiRpcResponse::ok(req.id, data),
                    Err(err) => UiRpcResponse::err(req.id, err),
                };
                let _ = ipc_proxy.send_event(UiHostEvent::RpcReply(resp));
                return;
            }

            let worker_state = ipc_state.clone();
            let worker_proxy = ipc_proxy.clone();
            let _ = thread::Builder::new()
                .name(format!("dozewall-rpc-{}", req.id))
                .spawn(move || {
                    handle_rpc_async(worker_state, req, worker_proxy);
                });
        })
        .with_url(app_entry_url())
        .build(&window)
        .expect("初始化系统原生 WebView 失败（Windows 需安装 WebView2 运行时）");

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                // 双进程硬约束：关闭管理窗口即立刻彻底退出界面进程，释放全部 WebView 内存（日常 0 MB）
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UiHostEvent::RpcReply(resp)) => {
                if let Some(script) = build_reply_script(&resp) {
                    let _ = webview.evaluate_script(&script);
                }
            }
            Event::UserEvent(UiHostEvent::Push(push_ev)) => {
                if let Some(script) = build_push_script(&push_ev) {
                    let _ = webview.evaluate_script(&script);
                }
            }
            _ => {}
        }
    });
}
