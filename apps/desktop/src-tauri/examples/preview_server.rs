//! 预览画面回归测试的后端（见 `tests/preview`）：把测试页面、媒体流和预览命令放在同一个本机端口上，
//! 命令直接走 App 的同一套实现。用法：`preview_server <网页目录> <数据目录>`，启动后第一行输出端口与令牌。

use axum::{
    body::Bytes,
    extract::{Path as UrlPath, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use opencut_audio_engine::preview::PreviewAudioMixer;
use opencut_core::ProjectDoc;
use opencut_desktop_lib::preview;
use opencut_export::{export_project_to_mp4, ExportRequest};
use opencut_gpu_engine::GpuCompositor;
use opencut_mcp_server::{build_router, McpServerState};
use opencut_media_io::{proxy::ProxyStore, register_import, video_first_frame_sec, DerivativeCache};
use opencut_storage::ProjectStore;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

struct App {
    web: PathBuf,
    data: PathBuf,
    cache: Arc<DerivativeCache>,
    mixer: PreviewAudioMixer,
    compositor: Mutex<Option<GpuCompositor>>,
    doc: Mutex<Option<ProjectDoc>>,
    mcp: McpServerState,
}

enum Reply {
    Json(Value),
    Bytes(Vec<u8>),
}

fn arg<T: serde::de::DeserializeOwned>(args: &Value, key: &str) -> Result<T, String> {
    serde_json::from_value(args.get(key).cloned().unwrap_or(Value::Null)).map_err(|e| format!("参数 {key}: {e}"))
}

impl App {
    /// 与 App 一致：doc 为空时用上次下发的工程
    fn current_doc(&self, args: &Value) -> Result<ProjectDoc, String> {
        let mut cached = self.doc.lock().unwrap();
        if let Some(d) = arg::<Option<ProjectDoc>>(args, "doc")? {
            *cached = Some(d);
        }
        cached.clone().ok_or_else(|| "预览工程快照尚未下发".into())
    }

    fn run(&self, cmd: &str, args: &Value) -> Result<Reply, String> {
        let path = || arg::<PathBuf>(args, "path");
        let text = |e: PathBuf| Reply::Json(json!(e.to_string_lossy()));
        Ok(match cmd {
            "get_mcp_connection_info" => Reply::Json(json!(self.mcp.connection_info())),
            "get_video_first_frame_sec" => Reply::Json(json!(video_first_frame_sec(&path()?).map_err(|e| e.to_string())?)),
            "get_asset_playable_video" => text(self.cache.get_or_build_playable_video(&path()?).map_err(|e| e.to_string())?),
            "render_text_layer" => {
                let style: Option<opencut_core::CaptionStyle> = arg(args, "style")?;
                Reply::Json(json!(preview::text_layer(
                    &arg::<String>(args, "text")?,
                    style.as_ref(),
                    arg(args, "width")?,
                    arg(args, "height")?
                )?))
            }
            "render_preview_frame" => {
                let doc = self.current_doc(args)?;
                let mut guard = self.compositor.lock().unwrap();
                if guard.is_none() {
                    *guard = Some(GpuCompositor::new().map_err(|e| e.to_string())?);
                }
                let comp = guard.as_mut().expect("compositor");
                Reply::Bytes(preview::frame_bytes(comp, &doc, arg(args, "frame")?, arg(args, "width")?, arg(args, "height")?)?)
            }
            "mix_preview_audio" => {
                let doc = self.current_doc(args)?;
                Reply::Bytes(preview::audio_bytes(&self.mixer, &doc, arg(args, "startFrame")?, arg(args, "frameCount")?))
            }
            "load_project" => Reply::Json(json!(self.mcp.store.load_project(&arg::<String>(args, "id")?).map_err(|e| e.to_string())?)),
            // 以下只供测试脚本搭工程用
            "test_import" => Reply::Json(json!(register_import(&path()?, &self.data).map_err(|e| e.to_string())?)),
            "test_still" => {
                let out = self.data.join(format!("still_{}.png", uuid::Uuid::new_v4().simple()));
                let png = preview::still_png(&path()?, arg(args, "timeSec")?, arg(args, "width")?, arg(args, "height")?)?;
                std::fs::write(&out, png).map_err(|e| e.to_string())?;
                text(out)
            }
            "test_reverse" => {
                let out = self.data.join(format!("rev_{}.mp4", uuid::Uuid::new_v4().simple()));
                opencut_media_io::reverse::reverse_segment(&path()?, &out, arg(args, "startSec")?, arg(args, "durationSec")?, |_| {})
                    .map_err(|e| e.to_string())?;
                text(out)
            }
            // 代理放在数据目录旁边，下次运行直接复用
            "test_edit_proxy" => {
                let store = ProxyStore::new(self.data.with_file_name("proxies")).map_err(|e| e.to_string())?;
                text(store.build(&path()?, &AtomicBool::new(false), |_| {}).map_err(|e| e.to_string())?)
            }
            "test_export" => {
                let out = self.data.join(arg::<Option<String>>(args, "name")?.unwrap_or_else(|| "export.mp4".into()));
                let req = ExportRequest {
                    output_path: out.clone(),
                    width: None,
                    height: None,
                    use_hardware_encoder: true,
                    fps: None,
                    video_bitrate_kbps: Some(40_000),
                    audio_only: false,
                };
                export_project_to_mp4(&arg(args, "doc")?, &req, &AtomicBool::new(false), |_| {}).map_err(|e| e.to_string())?;
                text(out)
            }
            _ => return Err(format!("测试后端没有实现命令 {cmd}")),
        })
    }
}

async fn invoke(State(app): State<Arc<App>>, UrlPath(cmd): UrlPath<String>, body: Bytes) -> Response {
    let done = tokio::task::spawn_blocking(move || {
        let args: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
        app.run(&cmd, &args)
    })
    .await
    .unwrap_or_else(|e| Err(format!("命令异常: {e}")));
    match done {
        Ok(Reply::Json(v)) => axum::Json(v).into_response(),
        Ok(Reply::Bytes(b)) => ([(header::CONTENT_TYPE, "application/octet-stream")], b).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

async fn page(State(app): State<Arc<App>>, UrlPath(name): UrlPath<String>) -> Response {
    let mime = match Path::new(&name).extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    };
    if name.contains("..") {
        return StatusCode::NOT_FOUND.into_response();
    }
    match std::fs::read(app.web.join(&name)) {
        Ok(b) => ([(header::CONTENT_TYPE, mime)], b).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1).map(PathBuf::from);
    let (Some(web), Some(data)) = (args.next(), args.next()) else {
        anyhow::bail!("用法：preview_server <网页目录> <数据目录>");
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let token = uuid::Uuid::new_v4().simple().to_string();
    let mcp = McpServerState {
        store: Arc::new(ProjectStore::open_in_memory()?),
        compositor: Arc::new(Mutex::new(None)),
        token: token.clone(),
        skills_dir: data.join("skills"),
        bound_port: Arc::new(Mutex::new(port)),
        active_project_id: Arc::new(Mutex::new(None)),
        caller: Default::default(),
        change_tx: tokio::sync::broadcast::channel(4).0,
    };
    let cache = Arc::new(DerivativeCache::new(data.join("cache"))?);
    let app = Arc::new(App {
        web,
        data,
        mixer: PreviewAudioMixer::new(Arc::clone(&cache)),
        cache,
        compositor: Mutex::new(None),
        doc: Mutex::new(None),
        mcp: mcp.clone(),
    });
    let router = Router::new()
        .route("/invoke/{cmd}", post(invoke))
        .route("/web/{*name}", get(page))
        .layer(axum::extract::DefaultBodyLimit::max(64 * 1024 * 1024))
        .with_state(app)
        .merge(build_router(mcp));
    println!("{}", json!({ "port": port, "token": token }));
    axum::serve(listener, router).await?;
    Ok(())
}
