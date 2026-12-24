//! 内嵌 `axum` 环回服务：MCP Streamable HTTP、Bearer Token 鉴权、端口亲和与实时变更广播

// 工具清单是一个很大的 json! 字面量，超出默认宏递归深度
#![recursion_limit = "512"]

pub mod activity;
pub mod agent_bridge;
pub mod auth;
pub mod builtin_agent;
pub mod caller;
mod caption_break;
pub mod caption_sync;
pub mod clip_ops;
pub mod cut_snap;
pub mod edit_session;
pub mod guard;
pub mod highlights;
pub mod inspect;
pub mod reframe;
pub mod ripple;
pub mod pacing;
pub mod script_editor;
pub mod skills;
pub mod tools;
mod word_timing;

pub use agent_bridge::{
    auto_connect_agent, cancel_running_agent, discover_agents, run_external_agent_turn,
    AgentModelOption, AgentProviderInfo, AutoConnectResult, ExternalAgentTurnRequest,
    ExternalAgentTurnResponse,
};
pub use auth::{bind_affinity_listener, constant_time_eq, load_or_create_mcp_token, DEFAULT_MCP_PORT};
pub use skills::{list_skills, load_skill, LoadedSkill, SkillSummary};

use axum::{
    body::Body,
    extract::{Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use opencut_gpu_engine::GpuCompositor;
use opencut_storage::ProjectStore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::broadcast;
use tokio_util::io::ReaderStream;

#[derive(Clone)]
pub struct McpServerState {
    pub store: Arc<ProjectStore>,
    pub compositor: Arc<Mutex<Option<GpuCompositor>>>,
    pub token: String,
    pub skills_dir: PathBuf,
    pub bound_port: Arc<Mutex<u16>>,
    /// 界面当前打开的工程（只由界面修改）
    pub active_project_id: Arc<Mutex<Option<String>>>,
    /// 当前调用方及其目标工程（见 `caller`）
    pub caller: caller::CallerContext,
    pub change_tx: broadcast::Sender<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpConnectionInfo {
    pub endpoint: String,
    pub port: u16,
    pub token: String,
    pub claude_code_snippet: String,
}

impl McpServerState {
    pub fn connection_info(&self) -> McpConnectionInfo {
        let port = *self.bound_port.lock().expect("port lock");
        let endpoint = format!("http://127.0.0.1:{port}/api/external-mcp/mcp");
        let snippet = serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "opencut": {
                    "type": "http",
                    "url": endpoint,
                    "headers": {
                        "Authorization": format!("Bearer {}", self.token)
                    }
                }
            }
        }))
        .unwrap_or_default();

        McpConnectionInfo {
            endpoint,
            port,
            token: self.token.clone(),
            claude_code_snippet: snippet,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct HealthResponse {
    ok: bool,
    service: &'static str,
    version: &'static str,
    port: u16,
}

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

fn verify_bearer(headers: &HeaderMap, expected_token: &str) -> bool {
    let Some(auth) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let Some(token) = auth.strip_prefix("Bearer ") else {
        return false;
    };
    constant_time_eq(token.trim().as_bytes(), expected_token.as_bytes())
}

async fn health_handler(State(state): State<McpServerState>) -> Json<HealthResponse> {
    let port = *state.bound_port.lock().expect("port lock");
    Json(HealthResponse {
        ok: true,
        service: "opencut-mcp-server",
        version: env!("CARGO_PKG_VERSION"),
        port,
    })
}

async fn mcp_post_handler(
    State(state): State<McpServerState>,
    headers: HeaderMap,
    Json(req): Json<JsonRpcRequest>,
) -> impl IntoResponse {
    if !verify_bearer(&headers, &state.token) {
        return (
            StatusCode::UNAUTHORIZED,
            HeaderMap::new(),
            Json(json!({
                "jsonrpc": "2.0",
                "id": req.id,
                "error": { "code": -32001, "message": "未授权：缺少或无效的 MCP Bearer Token" }
            })),
        );
    }

    let caller = state.for_request(&headers, req.method == "initialize");
    let mut resp_headers = HeaderMap::new();
    if let Some(val) = caller.as_ref().ok().and_then(|(_, sid)| sid.as_deref()).and_then(|sid| HeaderValue::from_str(sid).ok()) {
        resp_headers.insert(caller::SESSION_HEADER, val);
    }

    // 通知类消息无需响应体（返回 202）
    if req.id.is_none() && req.method.starts_with("notifications/") {
        return (StatusCode::ACCEPTED, resp_headers, Json(json!({})));
    }

    let result = match req.method.as_str() {
        "initialize" => json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {
                "tools": { "listChanged": false }
            },
            "serverInfo": {
                "name": "opencut",
                "version": env!("CARGO_PKG_VERSION")
            }
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools::tool_definitions() }),
        "tools/call" => {
            let tool_name = req.params["name"].as_str().unwrap_or("");
            let args = req.params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match &caller {
                Ok((caller_state, _)) => tools::handle_tool_call(caller_state, tool_name, &args),
                Err(msg) => json!({ "isError": true, "content": [{ "type": "text", "text": msg }] }),
            }
        }
        other => {
            return (
                StatusCode::OK,
                resp_headers,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": req.id,
                    "error": { "code": -32601, "message": format!("未知 MCP 方法: {other}") }
                })),
            );
        }
    };

    (
        StatusCode::OK,
        resp_headers,
        Json(json!({
            "jsonrpc": "2.0",
            "id": req.id,
            "result": result
        })),
    )
}

#[derive(Debug, Deserialize)]
struct MediaStreamQuery {
    path: String,
    token: Option<String>,
}

fn guess_media_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("m4a") => "audio/mp4",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("aac") => "audio/aac",
        Some("ogg") | Some("opus") => "audio/ogg",
        Some("flac") => "audio/flac",
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        Some("mkv") => "video/x-matroska",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        _ => "application/octet-stream",
    }
}

fn parse_byte_range(range_header: &str, total_len: u64) -> Option<(u64, u64)> {
    if total_len == 0 {
        return None;
    }
    let spec = range_header.trim().strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (start_str, end_str) = first.split_once('-')?;
    if start_str.is_empty() {
        let suffix: u64 = end_str.trim().parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total_len.saturating_sub(suffix);
        return Some((start, total_len - 1));
    }
    let start: u64 = start_str.trim().parse().ok()?;
    if start >= total_len {
        return None;
    }
    // 遵循 RFC 7233 与 Apple AVFoundation 规范：未指定 end 时流式返回至文件末尾，不强行截断
    let end = if end_str.trim().is_empty() {
        total_len - 1
    } else {
        end_str.trim().parse::<u64>().ok()?.min(total_len - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

fn apply_media_cors(headers: &mut HeaderMap) {
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, HEAD, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Range, Authorization, Content-Type"),
    );
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("Content-Range, Content-Length, Accept-Ranges, Content-Type"),
    );
}

async fn media_stream_options_handler() -> Response {
    let mut headers = HeaderMap::new();
    apply_media_cors(&mut headers);
    (StatusCode::NO_CONTENT, headers).into_response()
}

/// 环回本地音视频流端点（带 Token 鉴权、CORS 与 HTTP 206 Partial Content，规避 macOS WKWebView asset:// 无声限制）
async fn media_stream_handler(
    State(state): State<McpServerState>,
    headers: HeaderMap,
    Query(q): Query<MediaStreamQuery>,
) -> Response {
    let token_ok = verify_bearer(&headers, &state.token)
        || q.token
            .as_deref()
            .map(|t| constant_time_eq(t.trim().as_bytes(), state.token.as_bytes()))
            .unwrap_or(false);

    let mut resp_headers = HeaderMap::new();
    apply_media_cors(&mut resp_headers);

    if !token_ok {
        return (StatusCode::UNAUTHORIZED, resp_headers, "未授权：无效媒体访问 Token").into_response();
    }

    let file_path = PathBuf::from(&q.path);
    if !file_path.is_file() {
        return (StatusCode::NOT_FOUND, resp_headers, "媒体文件不存在").into_response();
    }

    let Ok(mut file) = tokio::fs::File::open(&file_path).await else {
        return (StatusCode::INTERNAL_SERVER_ERROR, resp_headers, "无法打开媒体文件").into_response();
    };
    let Ok(meta) = file.metadata().await else {
        return (StatusCode::INTERNAL_SERVER_ERROR, resp_headers, "无法读取文件大小").into_response();
    };
    let total_len = meta.len();
    let mime = guess_media_mime(&file_path);

    resp_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    resp_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    resp_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );

    if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        let Some((start, end)) = parse_byte_range(range_val, total_len) else {
            if let Ok(val) = HeaderValue::from_str(&format!("bytes */{total_len}")) {
                resp_headers.insert(header::CONTENT_RANGE, val);
            }
            return (StatusCode::RANGE_NOT_SATISFIABLE, resp_headers, Body::empty()).into_response();
        };
        let chunk_len = end - start + 1;
        if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
            return (StatusCode::INTERNAL_SERVER_ERROR, resp_headers, "文件定位失败").into_response();
        }
        if let Ok(val) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total_len}")) {
            resp_headers.insert(header::CONTENT_RANGE, val);
        }
        if let Ok(val) = HeaderValue::from_str(&chunk_len.to_string()) {
            resp_headers.insert(header::CONTENT_LENGTH, val);
        }
        let stream = ReaderStream::with_capacity(file.take(chunk_len), 256 * 1024);
        return (StatusCode::PARTIAL_CONTENT, resp_headers, Body::from_stream(stream))
            .into_response();
    }

    if let Ok(val) = HeaderValue::from_str(&total_len.to_string()) {
        resp_headers.insert(header::CONTENT_LENGTH, val);
    }
    let stream = ReaderStream::with_capacity(file, 256 * 1024);
    (StatusCode::OK, resp_headers, Body::from_stream(stream)).into_response()
}

pub fn build_router(state: McpServerState) -> Router {
    Router::new()
        .route("/api/health", get(health_handler))
        .route("/api/external-mcp/mcp", post(mcp_post_handler))
        .route(
            "/api/media/stream",
            get(media_stream_handler).options(media_stream_options_handler),
        )
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn send_rpc(app: &Router, token: Option<&str>, body: Value) -> (StatusCode, Value) {
        let mut req_builder = Request::builder()
            .method("POST")
            .uri("/api/external-mcp/mcp")
            .header("content-type", "application/json");
        if let Some(t) = token {
            req_builder = req_builder.header("authorization", format!("Bearer {t}"));
        }
        let req = req_builder
            .body(Body::from(body.to_string()))
            .expect("build request");
        let resp = app.clone().oneshot(req).await.expect("oneshot");
        let status = resp.status();
        let bytes = resp.into_body().collect().await.expect("collect").to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, json)
    }

    #[tokio::test]
    async fn mcp_end_to_end_auth_edit_and_gpu_view_frame() {
        let store = Arc::new(ProjectStore::open_in_memory().expect("open mem db"));
        let (tx, _rx) = broadcast::channel(16);
        let state = McpServerState {
            store,
            compositor: Arc::new(Mutex::new(None)),
            token: "test_secret_token_123456".into(),
            skills_dir: std::env::temp_dir().join("opencut_test_skills_none"),
            bound_port: Arc::new(Mutex::new(5199)),
            active_project_id: Arc::new(Mutex::new(None)),
            caller: Default::default(),
            change_tx: tx,
        };
        let app = build_router(state);

        // 1. 无 Token 返回 401
        let (status, _) = send_rpc(
            &app,
            None,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize" }),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // 2. Initialize + tools/list
        let tok = Some("test_secret_token_123456");
        let (status, init) = send_rpc(
            &app,
            tok,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(init["result"]["serverInfo"]["name"], "opencut");

        let (_, list) = send_rpc(
            &app,
            tok,
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        )
        .await;
        assert!(list["result"]["tools"].as_array().unwrap().len() >= 12);

        // 3. 创建工程 -> 添加文字片段 -> 切分 -> GPU 渲染看图
        let (_, created) = send_rpc(
            &app,
            tok,
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "create_project", "arguments": { "name": "MCP 联调工程" } }
            }),
        )
        .await;
        assert!(created["result"]["isError"].is_null());

        let (_, added) = send_rpc(
            &app,
            tok,
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "add_clip",
                    "arguments": {
                        "kind": "text",
                        "trackId": "C1",
                        "startFrame": 0,
                        "durationInFrames": 120,
                        "text": "MCP 视觉验收"
                    }
                }
            }),
        )
        .await;
        let added_text = added["result"]["content"][0]["text"].as_str().unwrap();
        let added_json: Value = serde_json::from_str(added_text).unwrap();
        let clip_id = added_json["clip"]["id"].as_str().unwrap();

        let (_, split) = send_rpc(
            &app,
            tok,
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": { "name": "split_clip", "arguments": { "itemId": clip_id, "splitFrame": 60 } }
            }),
        )
        .await;
        assert!(split["result"]["isError"].is_null());

        // 4. 调用 Rust wgpu 渲染第 15 帧，验证返回 PNG 图像块
        let (_, frame_resp) = send_rpc(
            &app,
            tok,
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": { "name": "view_timeline_frames", "arguments": { "frame": 15, "width": 320, "height": 180 } }
            }),
        )
        .await;
        assert_eq!(frame_resp["result"]["content"][1]["type"], "image");
        assert_eq!(frame_resp["result"]["content"][1]["mimeType"], "image/png");
        assert!(frame_resp["result"]["content"][1]["data"].as_str().unwrap().len() > 200);

        // 5. 验证本地 HTTP 206 媒体流端点的鉴权、CORS 与字节范围读取
        let tmp_audio = std::env::temp_dir().join("opencut_stream_test.m4a");
        std::fs::write(&tmp_audio, b"0123456789abcdefghij").expect("write tmp");
        let encoded_path = tmp_audio.to_string_lossy().to_string();

        let unauth_req = Request::builder()
            .method("GET")
            .uri(format!("/api/media/stream?path={encoded_path}"))
            .body(Body::empty())
            .unwrap();
        let unauth_resp = app.clone().oneshot(unauth_req).await.unwrap();
        assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

        let range_req = Request::builder()
            .method("GET")
            .uri(format!(
                "/api/media/stream?path={encoded_path}&token=test_secret_token_123456"
            ))
            .header("range", "bytes=4-9")
            .body(Body::empty())
            .unwrap();
        let range_resp = app.clone().oneshot(range_req).await.unwrap();
        assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            range_resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok()),
            Some("bytes 4-9/20")
        );
        assert_eq!(
            range_resp
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("*")
        );
        let slice = range_resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&slice[..], b"456789");
        let _ = std::fs::remove_file(&tmp_audio);
    }
}
