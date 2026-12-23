//! Tauri 2 桌面宿主入口：共享 SQLite / GPU / 本地推理状态 + 后台常驻 axum MCP Server + 实时同步广播

use opencut_audio_engine::preview::PreviewAudioMixer;
use opencut_core::{format_srt, parse_srt, CaptionCue, MediaAsset, ProjectDoc, ProjectSummary};
use opencut_export::{export_project_to_mp4, ExportRequest, ExportSummary};
use opencut_gpu_engine::{probe_gpu_adapter, GpuAdapterSummary, GpuCompositor};
use opencut_inference::{
    local_asr_status, transcribe_with_settings, AsrSettings, InferenceScheduler, LocalAsrStatus,
    LocalTranscribeRequest, LocalTranscribeResponse,
};
use opencut_mcp_server::{
    auto_connect_agent as auto_connect_agent_impl, bind_affinity_listener, build_router,
    cancel_running_agent, discover_agents as discover_agents_impl,
    list_skills as list_skills_fs, load_or_create_mcp_token, load_skill as load_skill_fs,
    AgentProviderInfo, AutoConnectResult,
    ExternalAgentTurnRequest, ExternalAgentTurnResponse, LoadedSkill, McpConnectionInfo,
    McpServerState, SkillSummary, DEFAULT_MCP_PORT,
};
use opencut_media_io::{
    detect_ffmpeg_version, register_import, DerivativeCache, ProxyQueue, ProxyStatus, ProxyStore,
    check_paths_exist, file_fingerprint, find_relink_candidates, RelinkReport, RelinkTarget,
};
use opencut_pal::{current_hw_codec, current_platform, AppPaths, HardwareProfile};
use opencut_storage::{ProjectStore, SnapshotInfo};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{Emitter, State};
use tokio::sync::broadcast;

pub struct AppState {
    pub store: Arc<ProjectStore>,
    pub cache: Arc<DerivativeCache>,
    pub compositor: Arc<Mutex<Option<GpuCompositor>>>,
    /// 最近一次随预览请求下发的工程快照：文档未变时前端只发帧号，避免每帧 JSON 序列化整份工程
    pub preview_doc: Arc<Mutex<Option<ProjectDoc>>>,
    /// 实时预览混音器（声音主时钟的数据源）
    pub audio_mixer: Arc<PreviewAudioMixer>,
    pub inference: InferenceScheduler,
    pub mcp: McpServerState,
    pub export_cancel: Arc<AtomicBool>,
    pub agent_pid: Arc<Mutex<Option<u32>>>,
    /// 剪辑代理生成队列（短 GOP 720p，只用于预览）
    pub proxies: ProxyQueue,
    /// 预览是否使用剪辑代理（导出始终用原片）
    pub preview_use_proxies: Arc<AtomicBool>,
    /// 播放诊断报告目录
    pub diag_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemDiagnostics {
    pub app_version: String,
    pub hardware: HardwareProfile,
    pub paths: AppPaths,
    pub preferred_h264_encoder: String,
    pub preferred_hevc_encoder: String,
    pub preferred_hwaccel_decoder: String,
    pub ffmpeg_version: Option<String>,
    pub gpu: Option<GpuAdapterSummary>,
    pub gpu_error: Option<String>,
}

#[tauri::command]
fn get_system_diagnostics() -> Result<SystemDiagnostics, String> {
    let platform = current_platform();
    let codec = current_hw_codec();
    let paths = platform.app_paths().map_err(|e| e.to_string())?;
    let hardware = platform.hardware_profile();
    let ffmpeg_version = detect_ffmpeg_version().ok();

    let (gpu, gpu_error) = match probe_gpu_adapter() {
        Ok(summary) => (Some(summary), None),
        Err(err) => (None, Some(err.to_string())),
    };

    Ok(SystemDiagnostics {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        hardware,
        paths,
        preferred_h264_encoder: codec.preferred_h264_encoder().to_string(),
        preferred_hevc_encoder: codec.preferred_hevc_encoder().to_string(),
        preferred_hwaccel_decoder: codec.preferred_hwaccel_decoder().to_string(),
        ffmpeg_version,
        gpu,
        gpu_error,
    })
}

#[tauri::command]
fn list_projects(state: State<'_, AppState>) -> Result<Vec<ProjectSummary>, String> {
    state.store.list_projects().map_err(|e| e.to_string())
}

#[tauri::command]
fn create_project(state: State<'_, AppState>, name: String) -> Result<ProjectDoc, String> {
    let trimmed = name.trim();
    let final_name = if trimmed.is_empty() {
        "未命名工程"
    } else {
        trimmed
    };
    let doc = state
        .store
        .create_project(final_name)
        .map_err(|e| e.to_string())?;
    let _ = state.store.set_kv("lastProjectId", &doc.id);
    *state.mcp.active_project_id.lock().expect("active lock") = Some(doc.id.clone());
    Ok(doc)
}

#[tauri::command]
fn load_project(state: State<'_, AppState>, id: String) -> Result<Option<ProjectDoc>, String> {
    let doc = state.store.load_project(&id).map_err(|e| e.to_string())?;
    if doc.is_some() {
        let _ = state.store.set_kv("lastProjectId", &id);
        *state.mcp.active_project_id.lock().expect("active lock") = Some(id);
    }
    Ok(doc)
}

#[tauri::command]
fn save_project(
    state: State<'_, AppState>,
    doc: ProjectDoc,
    expected_revision: Option<u64>,
) -> Result<ProjectDoc, String> {
    state
        .store
        .save_project(doc, expected_revision)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn rename_project(
    state: State<'_, AppState>,
    id: String,
    name: String,
) -> Result<ProjectDoc, String> {
    state
        .store
        .rename_project(&id, name)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn duplicate_project(state: State<'_, AppState>, id: String) -> Result<ProjectDoc, String> {
    state
        .store
        .duplicate_project(&id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn delete_project(state: State<'_, AppState>, id: String) -> Result<bool, String> {
    state.store.delete_project(&id).map_err(|e| e.to_string())
}

/// 回收站里的工程（30 天后自动彻底清除）
#[tauri::command]
fn list_trash(state: State<'_, AppState>) -> Result<Vec<opencut_core::TrashedProject>, String> {
    state.store.list_trash().map_err(|e| e.to_string())
}

#[tauri::command]
fn restore_project(state: State<'_, AppState>, id: String) -> Result<bool, String> {
    state.store.restore_project(&id).map_err(|e| e.to_string())
}

/// 彻底删除（只对回收站里的工程有效）
#[tauri::command]
fn purge_project(state: State<'_, AppState>, id: String) -> Result<bool, String> {
    state.store.purge_project(&id).map_err(|e| e.to_string())
}

#[tauri::command]
fn get_last_project_id(state: State<'_, AppState>) -> Result<Option<String>, String> {
    state
        .store
        .get_kv("lastProjectId")
        .map_err(|e| e.to_string())
}

/// HEIC 照片转换后的 JPEG 副本存放目录
fn converted_dir(state: &State<'_, AppState>) -> Result<PathBuf, String> {
    state.diag_dir.parent().map(|p| p.join("converted")).ok_or_else(|| "数据目录异常".to_string())
}

#[tauri::command]
async fn import_local_media(state: State<'_, AppState>, paths: Vec<String>) -> Result<Vec<MediaAsset>, String> {
    let converted = converted_dir(&state)?;
    tokio::task::spawn_blocking(move || {
        let mut assets = Vec::with_capacity(paths.len());
        for raw in paths {
            let path = PathBuf::from(raw);
            let asset = register_import(&path, &converted).map_err(|e| e.to_string())?;
            assets.push(asset);
        }
        Ok(assets)
    })
    .await
    .map_err(|e| format!("导入媒体任务异常: {e}"))?
}

#[tauri::command]
fn reveal_in_file_manager(path: String) -> Result<(), String> {
    let platform = current_platform();
    platform
        .reveal_in_file_manager(&PathBuf::from(path))
        .map_err(|e| e.to_string())
}

/// 渲染预览帧并以二进制直接返回（取代 PNG 编码 + base64 data URL）。
///
/// 返回布局（小端）：`u32 width | u32 height | u32 active_layers | f32 render_ms | u32 backend_len | backend utf8 | RGBA 像素`。
/// `doc` 为空时复用上次下发的工程快照。
#[tauri::command]
async fn render_preview_frame(
    state: State<'_, AppState>,
    doc: Option<ProjectDoc>,
    frame: i64,
    width: u32,
    height: u32,
) -> Result<tauri::ipc::Response, String> {
    let compositor = Arc::clone(&state.compositor);
    let preview_doc = Arc::clone(&state.preview_doc);
    let proxies = state.proxies.clone();
    let use_proxies = state.preview_use_proxies.load(Ordering::Relaxed);
    tokio::task::spawn_blocking(move || {
        let mut doc = {
            let mut cached = preview_doc
                .lock()
                .map_err(|_| "预览工程快照锁异常".to_string())?;
            if let Some(d) = doc {
                *cached = Some(d);
            }
            cached
                .clone()
                .ok_or_else(|| "预览工程快照尚未下发".to_string())?
        };
        if use_proxies {
            // 预览改用已生成的剪辑代理（短 GOP 720p，拖动 / 倒放解码快）；导出不经过这里，始终用原片
            for asset in doc.assets.iter_mut() {
                let raw = asset.original_file_path.clone().unwrap_or_else(|| asset.src.clone());
                if let Some(p) = proxies.ready_path_cached(std::path::Path::new(&raw)) {
                    let p = p.to_string_lossy().into_owned();
                    asset.original_file_path = Some(p.clone());
                    asset.src = p;
                }
            }
        }
        let mut guard = compositor
            .lock()
            .map_err(|_| "GPU 合成器锁异常".to_string())?;
        if guard.is_none() {
            *guard = Some(GpuCompositor::new().map_err(|e| e.to_string())?);
        }
        let comp = guard.as_mut().expect("compositor initialized");
        let w = width.clamp(160, 1920);
        let h = height.clamp(90, 1080);

        let rendered = comp
            .render_timeline_frame(&doc, frame, w, h)
            .map_err(|e| e.to_string())?;
        let backend = rendered.backend.as_bytes();
        let mut out = Vec::with_capacity(20 + backend.len() + rendered.frame.data.len());
        out.extend_from_slice(&rendered.frame.width.to_le_bytes());
        out.extend_from_slice(&rendered.frame.height.to_le_bytes());
        out.extend_from_slice(&(rendered.active_layers as u32).to_le_bytes());
        out.extend_from_slice(&(rendered.render_ms as f32).to_le_bytes());
        out.extend_from_slice(&(backend.len() as u32).to_le_bytes());
        out.extend_from_slice(backend);
        out.extend_from_slice(&rendered.frame.data);
        Ok(tauri::ipc::Response::new(out))
    })
    .await
    .map_err(|e| format!("预览渲染任务异常: {e}"))?
}

/// 实时预览音频：混出时间轴 `[start_frame, start_frame + frame_count)` 的 48kHz 立体声，
/// 以交错 f32 小端字节直接返回（前端 Web Audio 无缝排队播放）。`doc` 为空时复用缓存的工程快照。
#[tauri::command]
async fn mix_preview_audio(
    state: State<'_, AppState>,
    doc: Option<ProjectDoc>,
    start_frame: i64,
    frame_count: i64,
) -> Result<tauri::ipc::Response, String> {
    let preview_doc = Arc::clone(&state.preview_doc);
    let mixer = Arc::clone(&state.audio_mixer);
    tokio::task::spawn_blocking(move || {
        let doc = {
            let mut cached = preview_doc
                .lock()
                .map_err(|_| "预览工程快照锁异常".to_string())?;
            if let Some(d) = doc {
                mixer.prewarm(&d);
                *cached = Some(d);
            }
            cached
                .clone()
                .ok_or_else(|| "预览工程快照尚未下发".to_string())?
        };
        let pcm = mixer.mix_window(&doc, start_frame.max(0), frame_count.clamp(1, 60 * 60));
        let mut bytes = Vec::with_capacity(pcm.len() * 4);
        for s in pcm {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        Ok(tauri::ipc::Response::new(bytes))
    })
    .await
    .map_err(|e| format!("预览混音任务异常: {e}"))?
}

/// 前端按钮直接调用的工程级工具（白名单内的 MCP 工具，如响度标准化）；完成后通过 project-updated 同步
#[tauri::command]
async fn run_project_tool(
    state: State<'_, AppState>,
    project_id: String,
    name: String,
    args: serde_json::Value,
) -> Result<String, String> {
    const ALLOWED: &[&str] = &[
        "normalize_loudness",
        "refine_cuts",
        "set_track_ducking",
        "auto_place_captions",
        "reframe_timeline",
        "read_transcript_view",
        "apply_transcript_deletions",
        "apply_transcript_edits",
        "edit_captions",
    ];
    if !ALLOWED.contains(&name.as_str()) {
        return Err(format!("不允许从界面调用的工具: {name}"));
    }
    let mcp = state.mcp.clone();
    tokio::task::spawn_blocking(move || {
        // 只对指定工程操作，不改变其他调用方的目标
        let mcp = mcp.for_project(&project_id);
        let res = opencut_mcp_server::tools::handle_tool_call(&mcp, &name, &args);
        let text = res["content"][0]["text"].as_str().unwrap_or_default().to_string();
        if res.get("isError").and_then(|v| v.as_bool()).unwrap_or(false) {
            Err(text)
        } else {
            Ok(text)
        }
    })
    .await
    .map_err(|e| format!("工具执行异常: {e}"))?
}

/// 一键修复当前工程口播轨的切点（吸附到真实静音，补回被吞掉的字尾）；完成后通过 project-updated 通知前端刷新
#[tauri::command]
async fn refine_timeline_cuts(state: State<'_, AppState>, project_id: String) -> Result<String, String> {
    let mcp = state.mcp.clone();
    tokio::task::spawn_blocking(move || {
        // 只对指定工程操作，不改变其他调用方的目标
        let mcp = mcp.for_project(&project_id);
        let res = opencut_mcp_server::tools::handle_tool_call(&mcp, "refine_cuts", &serde_json::json!({}));
        let text = res["content"][0]["text"].as_str().unwrap_or_default().to_string();
        if res.get("isError").and_then(|v| v.as_bool()).unwrap_or(false) {
            Err(text)
        } else {
            Ok(text)
        }
    })
    .await
    .map_err(|e| format!("切点修复任务异常: {e}"))?
}

#[tauri::command]
async fn get_asset_waveform(
    state: State<'_, AppState>,
    path: String,
    buckets: usize,
) -> Result<Vec<f32>, String> {
    let cache = Arc::clone(&state.cache);
    tokio::task::spawn_blocking(move || {
        cache
            .get_or_build_waveform(&PathBuf::from(path), buckets)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("提取波形任务异常: {e}"))?
}

#[tauri::command]
async fn get_asset_thumbnail(state: State<'_, AppState>, path: String) -> Result<String, String> {
    use base64::Engine;
    let cache = Arc::clone(&state.cache);
    tokio::task::spawn_blocking(move || {
        let out = cache
            .get_or_build_thumbnail(&PathBuf::from(path), 0.2, 320, 180)
            .map_err(|e| e.to_string())?;
        // 直接返回 data URL（320x180 PNG 仅数十 KB），彻底规避 WebView assetProtocol 对隐藏目录 `.opencut` 的权限拦截
        let bytes = std::fs::read(&out).map_err(|e| format!("读取缩略图缓存失败: {e}"))?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        Ok(format!("data:image/png;base64,{encoded}"))
    })
    .await
    .map_err(|e| format!("生成缩略图任务异常: {e}"))?
}

/// 视频第一帧画面的时间（秒）：录屏常比声音晚几十毫秒，预览停在它之前会是黑屏
#[tauri::command]
async fn get_video_first_frame_sec(path: String) -> Result<f64, String> {
    tokio::task::spawn_blocking(move || {
        opencut_media_io::video_first_frame_sec(&PathBuf::from(path)).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("读取视频起始时间任务异常: {e}"))?
}

/// 一条文字画好后的图：用导出同一套光栅化，裁掉透明边；位置与尺寸为占画面的比例
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct RenderedText {
    data_url: String,
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

/// 预览用文字图层。`style` 为空 = 普通文字层的默认样式；文字全透明时返回 None
#[tauri::command]
async fn render_text_layer(
    text: String,
    style: Option<opencut_core::CaptionStyle>,
    width: u32,
    height: u32,
) -> Result<Option<RenderedText>, String> {
    use base64::Engine;
    tokio::task::spawn_blocking(move || {
        let (w, h) = (width.clamp(2, 4096), height.clamp(2, 4096));
        let frame = match &style {
            Some(style) => opencut_gpu_engine::rasterize_caption(w, h, &text, style),
            None => opencut_gpu_engine::rasterize_text_overlay(w, h, &text),
        };
        let Some((x, y, cropped)) = opencut_gpu_engine::crop_to_visible(&frame) else {
            return Ok(None);
        };
        let png = opencut_media_io::encode_rgba_to_png(&cropped).map_err(|e| e.to_string())?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&png);
        Ok(Some(RenderedText {
            data_url: format!("data:image/png;base64,{encoded}"),
            left: x as f32 / w as f32,
            top: y as f32 / h as f32,
            width: cropped.width as f32 / w as f32,
            height: cropped.height as f32 / h as f32,
        }))
    })
    .await
    .map_err(|e| format!("绘制文字任务异常: {e}"))?
}

#[tauri::command]
async fn get_asset_playable_audio(
    state: State<'_, AppState>,
    path: String,
) -> Result<String, String> {
    let cache = Arc::clone(&state.cache);
    tokio::task::spawn_blocking(move || {
        let out = cache
            .get_or_build_playable_audio(&PathBuf::from(path))
            .map_err(|e| e.to_string())?;
        Ok(out.to_string_lossy().to_string())
    })
    .await
    .map_err(|e| format!("提取实时播放音频任务异常: {e}"))?
}

#[tauri::command]
async fn get_asset_playable_video(
    state: State<'_, AppState>,
    path: String,
) -> Result<String, String> {
    let cache = Arc::clone(&state.cache);
    tokio::task::spawn_blocking(move || {
        let out = cache
            .get_or_build_playable_video(&PathBuf::from(path))
            .map_err(|e| e.to_string())?;
        Ok(out.to_string_lossy().to_string())
    })
    .await
    .map_err(|e| format!("生成实时播放视频代理任务异常: {e}"))?
}

/// 请求生成剪辑代理：返回每个源路径的当前状态；`force = false` 时只为拖动不流畅的素材生成
#[tauri::command]
async fn request_edit_proxies(
    state: State<'_, AppState>,
    paths: Vec<String>,
    force: bool,
) -> Result<std::collections::HashMap<String, ProxyStatus>, String> {
    let proxies = state.proxies.clone();
    tokio::task::spawn_blocking(move || {
        paths
            .into_iter()
            .map(|p| {
                let status = proxies.request(std::path::Path::new(&p), force);
                (p, status)
            })
            .collect()
    })
    .await
    .map_err(|e| format!("代理任务异常: {e}"))
}

#[tauri::command]
async fn get_edit_proxy_statuses(
    state: State<'_, AppState>,
    paths: Vec<String>,
) -> Result<std::collections::HashMap<String, ProxyStatus>, String> {
    let proxies = state.proxies.clone();
    tokio::task::spawn_blocking(move || {
        paths
            .into_iter()
            .map(|p| {
                let status = proxies.status(std::path::Path::new(&p));
                (p, status)
            })
            .collect()
    })
    .await
    .map_err(|e| format!("代理任务异常: {e}"))
}

/// 播放诊断配置：环境变量 OPENCUT_PLAYBACK_DIAG=秒数 时启动后自动从头播放并写报告（OPENCUT_DIAG_EXIT=1 写完退出）
#[tauri::command]
fn playback_diag_config() -> Option<serde_json::Value> {
    let secs: u32 = std::env::var("OPENCUT_PLAYBACK_DIAG").ok()?.trim().parse().ok()?;
    let exit = std::env::var("OPENCUT_DIAG_EXIT").is_ok_and(|v| v == "1");
    let start_frame: i64 = std::env::var("OPENCUT_DIAG_START").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    Some(serde_json::json!({ "seconds": secs.clamp(3, 600), "exitAfter": exit, "startFrame": start_frame }))
}

/// 写播放诊断报告（diagnostics/playback-latest.json + 带时间戳的副本），返回路径
#[tauri::command]
fn write_playback_diag(state: State<'_, AppState>, report: serde_json::Value) -> Result<String, String> {
    std::fs::create_dir_all(&state.diag_dir).map_err(|e| e.to_string())?;
    let raw = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let latest = state.diag_dir.join("playback-latest.json");
    std::fs::write(&latest, &raw).map_err(|e| e.to_string())?;
    let _ = std::fs::write(state.diag_dir.join(format!("playback-{ts}.json")), &raw);
    Ok(latest.to_string_lossy().into_owned())
}

/// 定格帧：从原片 time_sec 处按原分辨率截一帧 PNG，存到 ~/.opencut/stills（工程会长期引用），返回路径
#[tauri::command]
async fn extract_still_frame(
    state: State<'_, AppState>,
    path: String,
    time_sec: f64,
    width: u32,
    height: u32,
) -> Result<String, String> {
    let dir = state.diag_dir.parent().map(|p| p.join("stills")).ok_or_else(|| "数据目录异常".to_string())?;
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        // 最长边限制 3840，避免超大素材截出巨大的 PNG
        let scale = (3840.0 / width.max(height).max(1) as f64).min(1.0);
        let w = ((width.max(2) as f64 * scale) as u32) & !1;
        let h = ((height.max(2) as f64 * scale) as u32) & !1;
        let frame = opencut_media_io::decode_frame_rgba(std::path::Path::new(&path), time_sec.max(0.0), w, h)
            .map_err(|e| e.to_string())?;
        let png = opencut_media_io::encode_rgba_to_png(&frame).map_err(|e| e.to_string())?;
        let out = dir.join(format!("still_{}.png", uuid::Uuid::new_v4().simple()));
        std::fs::write(&out, png).map_err(|e| e.to_string())?;
        Ok(out.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| format!("截取定格帧任务异常: {e}"))?
}

/// 倒放：把原素材 [start_sec, start_sec + duration_sec) 倒放成新文件（~/.opencut/reversed），返回路径
#[tauri::command]
async fn reverse_clip(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    path: String,
    start_sec: f64,
    duration_sec: f64,
) -> Result<String, String> {
    if duration_sec > 600.0 {
        return Err("倒放片段最长 10 分钟，请先分割成更短的片段".into());
    }
    let dir = state.diag_dir.parent().map(|p| p.join("reversed")).ok_or_else(|| "数据目录异常".to_string())?;
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let out = dir.join(format!("rev_{}.mp4", uuid::Uuid::new_v4().simple()));
        opencut_media_io::reverse::reverse_segment(std::path::Path::new(&path), &out, start_sec, duration_sec, |p| {
            let _ = app.emit("reverse-progress", p);
        })
        .map_err(|e| e.to_string())?;
        Ok(out.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| format!("倒放任务异常: {e}"))?
}

/// 工程历史版本列表（新到旧）
#[tauri::command]
async fn list_snapshots(state: State<'_, AppState>, project_id: String) -> Result<Vec<SnapshotInfo>, String> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || store.list_snapshots(&project_id).map_err(|e| e.to_string()))
        .await
        .map_err(|e| e.to_string())?
}

/// 手动存一个版本（存的是已保存的状态，前端调用前先落盘）
#[tauri::command]
async fn create_snapshot(state: State<'_, AppState>, project_id: String, label: Option<String>) -> Result<Option<i64>, String> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || {
        store
            .create_snapshot(&project_id, "manual", label.as_deref().filter(|l| !l.trim().is_empty()), 0)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 保存冲突时把编辑器里未保存的修改存成历史版本（不改变工程当前内容）
#[tauri::command]
async fn keep_local_copy(state: State<'_, AppState>, doc: ProjectDoc) -> Result<i64, String> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || store.keep_copy(&doc, "工程被别处修改时未保存的本地修改").map_err(|e| e.to_string()))
        .await
        .map_err(|e| e.to_string())?
}

/// 恢复到某个版本（先自动存下当前状态），返回恢复后的工程
#[tauri::command]
async fn restore_snapshot(state: State<'_, AppState>, snapshot_id: i64) -> Result<ProjectDoc, String> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || store.restore_snapshot(snapshot_id).map_err(|e| e.to_string()))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn rename_snapshot(state: State<'_, AppState>, snapshot_id: i64, label: String) -> Result<(), String> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || store.rename_snapshot(snapshot_id, &label).map_err(|e| e.to_string()))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_snapshot(state: State<'_, AppState>, snapshot_id: i64) -> Result<bool, String> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || store.delete_snapshot(snapshot_id).map_err(|e| e.to_string()))
        .await
        .map_err(|e| e.to_string())?
}

/// 前端未捕获异常写进日志（发布版看不到控制台）
#[tauri::command]
fn report_frontend_error(message: String) {
    tracing::error!("前端异常: {message}");
}

#[tauri::command]
fn exit_app(app: tauri::AppHandle) {
    EXIT_ALLOWED.store(true, Ordering::SeqCst);
    app.exit(0);
}

/// 前端已落盘（或超时）后才真正退出
static EXIT_ALLOWED: AtomicBool = AtomicBool::new(false);
static EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);
/// 前端已收到退出通知（之后由前端负责落盘并调用 exit_app / cancel_exit）
static EXIT_ACKED: AtomicBool = AtomicBool::new(false);

/// 关闭窗口 / ⌘Q：先通知前端把未保存的修改写入，再由前端调用 exit_app；前端 5 秒内没有响应（界面卡死）则直接退出
fn request_exit_after_flush(app: &tauri::AppHandle) {
    if EXIT_REQUESTED.swap(true, Ordering::SeqCst) {
        return;
    }
    EXIT_ACKED.store(false, Ordering::SeqCst);
    let _ = app.emit("app-exit-requested", ());
    let handle = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(5));
        if EXIT_REQUESTED.load(Ordering::SeqCst) && !EXIT_ACKED.load(Ordering::SeqCst) {
            EXIT_ALLOWED.store(true, Ordering::SeqCst);
            handle.exit(0);
        }
    });
}

#[tauri::command]
fn ack_exit() {
    EXIT_ACKED.store(true, Ordering::SeqCst);
}

/// 用户选择不退出（例如保存失败后想留下来处理）
#[tauri::command]
fn cancel_exit() {
    EXIT_REQUESTED.store(false, Ordering::SeqCst);
}

/// 素材离线检测：返回每个路径的文件是否存在
#[tauri::command]
fn check_media_paths(paths: Vec<String>) -> Vec<bool> {
    check_paths_exist(&paths)
}

/// 为旧工程素材补算内容指纹（只读首尾各 1MB）
#[tauri::command]
async fn fingerprint_files(paths: Vec<String>) -> Result<Vec<Option<String>>, String> {
    tokio::task::spawn_blocking(move || paths.iter().map(|p| file_fingerprint(std::path::Path::new(p))).collect())
        .await
        .map_err(|e| format!("计算指纹任务异常: {e}"))
}

/// 在文件夹中为离线素材查找替代文件（指纹 / 同名 + 时长）
#[tauri::command]
async fn find_relink_candidates_in(folder: String, targets: Vec<RelinkTarget>) -> Result<RelinkReport, String> {
    tokio::task::spawn_blocking(move || find_relink_candidates(std::path::Path::new(&folder), &targets))
        .await
        .map_err(|e| format!("查找素材任务异常: {e}"))
}

/// 批量读取画面实际显示的宽高（已计入旋转），用于校正旧工程里记反的素材尺寸
#[tauri::command]
async fn probe_media_sizes(paths: Vec<String>) -> Result<Vec<Option<(u32, u32)>>, String> {
    tokio::task::spawn_blocking(move || {
        paths
            .iter()
            .map(|p| {
                let info = opencut_media_io::probe_media_file(std::path::Path::new(p)).ok()?;
                Some((info.width?, info.height?))
            })
            .collect()
    })
    .await
    .map_err(|e| format!("读取素材尺寸任务异常: {e}"))
}

/// 重新链接前探测新文件（时长 / 分辨率 / 指纹），供前端校验与更新素材信息
#[tauri::command]
async fn probe_relink_file(state: State<'_, AppState>, path: String) -> Result<MediaAsset, String> {
    let converted = converted_dir(&state)?;
    tokio::task::spawn_blocking(move || register_import(std::path::Path::new(&path), &converted).map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("探测素材任务异常: {e}"))?
}

#[tauri::command]
fn delete_edit_proxy(state: State<'_, AppState>, path: String) {
    state.proxies.delete(std::path::Path::new(&path));
}

#[tauri::command]
fn cancel_edit_proxy(state: State<'_, AppState>, path: String) {
    state.proxies.cancel(std::path::Path::new(&path));
}

#[tauri::command]
fn set_preview_use_proxies(state: State<'_, AppState>, enabled: bool) {
    state.preview_use_proxies.store(enabled, Ordering::Relaxed);
}

#[tauri::command]
fn get_local_asr_status() -> LocalAsrStatus {
    local_asr_status()
}

/// 一键下载的推荐语音模型（macOS 使用系统内置 Apple SpeechAnalyzer，无需下载 GGML；Windows 保留 Whisper 模型下载）
#[tauri::command]
fn list_asr_models() -> Vec<serde_json::Value> {
    #[cfg(target_os = "macos")]
    {
        Vec::new()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let dir = PathBuf::from(local_asr_status().models_dir);
        opencut_inference::model_download::CATALOG
            .iter()
            .map(|m| {
                let path = dir.join(m.file);
                let partial = std::fs::metadata(dir.join(format!("{}.part", m.file)))
                    .map(|x| x.len())
                    .unwrap_or(0);
                let mut v = serde_json::to_value(m).unwrap_or_default();
                v["downloaded"] = serde_json::json!(path.is_file());
                v["path"] = serde_json::json!(path.to_string_lossy());
                v["partialBytes"] = serde_json::json!(partial);
                v
            })
            .collect()
    }
}

#[cfg(not(target_os = "macos"))]
static MODEL_DOWNLOADS: std::sync::LazyLock<Mutex<std::collections::HashMap<String, Arc<AtomicBool>>>> =
    std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

/// 下载模型（source: hf | mirror），进度通过 `model-download-progress` 事件推送；返回模型路径
#[tauri::command]
async fn download_asr_model(
    #[allow(unused_variables)] app: tauri::AppHandle,
    #[allow(unused_variables)] id: String,
    #[allow(unused_variables)] source: String,
) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        Err("macOS 使用系统内置 Apple SpeechAnalyzer，无需手动下载 Whisper 模型".into())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let spec = opencut_inference::model_download::find_spec(&id)
            .ok_or_else(|| format!("未知模型 {id}"))?;
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut map = MODEL_DOWNLOADS.lock().expect("downloads lock");
            if map.contains_key(&id) {
                return Err("该模型正在下载".into());
            }
            map.insert(id.clone(), Arc::clone(&cancel));
        }
        let dir = PathBuf::from(local_asr_status().models_dir);
        let id2 = id.clone();
        let res = tauri::async_runtime::spawn_blocking(move || {
            opencut_inference::model_download::download_model(spec, &source, &dir, &cancel, |p| {
                let _ = app.emit("model-download-progress", p);
            })
        })
        .await
        .map_err(|e| format!("下载任务异常: {e}"));
        MODEL_DOWNLOADS.lock().expect("downloads lock").remove(&id2);
        Ok(res??.to_string_lossy().into_owned())
    }
}

#[tauri::command]
fn cancel_asr_model_download(#[allow(unused_variables)] id: String) {
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(flag) = MODEL_DOWNLOADS.lock().expect("downloads lock").get(&id) {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

#[tauri::command]
fn get_asr_settings(state: State<'_, AppState>) -> Result<AsrSettings, String> {
    let settings = state
        .store
        .get_kv("asr_settings")
        .map_err(|e| e.to_string())?
        .and_then(|raw| serde_json::from_str::<AsrSettings>(&raw).ok())
        .unwrap_or_default();
    Ok(settings)
}

#[tauri::command]
fn save_asr_settings(
    state: State<'_, AppState>,
    settings: AsrSettings,
) -> Result<AsrSettings, String> {
    let raw = serde_json::to_string(&settings).map_err(|e| e.to_string())?;
    state
        .store
        .set_kv("asr_settings", &raw)
        .map_err(|e| e.to_string())?;
    Ok(settings)
}

#[tauri::command]
async fn transcribe_media_local(
    state: State<'_, AppState>,
    req: LocalTranscribeRequest,
    asset_id: Option<String>,
) -> Result<LocalTranscribeResponse, String> {
    let settings: AsrSettings = state
        .store
        .get_kv("asr_settings")
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let store = Arc::clone(&state.store);

    let resp = tokio::task::spawn_blocking(move || transcribe_with_settings(&req, &settings))
        .await
        .map_err(|e| format!("ASR 转写任务异常: {e}"))?
        .map_err(|e| e.to_string())?;

    if let Some(aid) = asset_id.filter(|s| !s.trim().is_empty()) {
        if let Ok(raw) = serde_json::to_string(&resp) {
            opencut_mcp_server::caption_sync::store_transcript(&store, &aid, &raw)?;
        }
    }
    Ok(resp)
}

#[tauri::command]
fn import_srt_from_path(path: String) -> Result<Vec<CaptionCue>, String> {
    let content = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    Ok(parse_srt(&content))
}

#[tauri::command]
fn export_srt_to_path(path: String, cues: Vec<CaptionCue>) -> Result<usize, String> {
    let text = format_srt(&cues);
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    Ok(cues.len())
}

#[tauri::command]
fn get_mcp_connection_info(state: State<'_, AppState>) -> McpConnectionInfo {
    state.mcp.connection_info()
}

#[tauri::command]
async fn discover_agents(
    state: State<'_, AppState>,
    force_refresh: Option<bool>,
) -> Result<Vec<AgentProviderInfo>, String> {
    Ok(discover_agents_impl(&state.mcp, force_refresh.unwrap_or(false)).await)
}

#[tauri::command]
fn auto_connect_agent(
    state: State<'_, AppState>,
    agent_id: String,
) -> Result<AutoConnectResult, String> {
    auto_connect_agent_impl(&state.mcp, &agent_id)
}

#[tauri::command]
async fn run_external_agent_turn(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    req: ExternalAgentTurnRequest,
) -> Result<ExternalAgentTurnResponse, String> {
    let pid_slot = Arc::clone(&state.agent_pid);
    // 内置 Agent 的执行步骤（「调用工具 xxx」）实时推给前端
    let progress: Arc<opencut_mcp_server::builtin_agent::ProgressFn> = Arc::new(move |step: &str| {
        let _ = app.emit("agent-progress", step.to_string());
    });
    opencut_mcp_server::agent_bridge::run_external_agent_turn_with_progress(&state.mcp, req, pid_slot, progress).await
}

/// 当前工程的草稿会话（摘要 + 草稿文档），没有则为 null
#[tauri::command]
fn get_edit_session(state: State<'_, AppState>, project_id: String) -> Option<serde_json::Value> {
    opencut_mcp_server::edit_session::view(&state.mcp.store, &project_id)
}

/// 用户确认应用草稿：写回工程并通知前端（前端按外部修改载入，可 ⌘Z 撤回）
#[tauri::command]
fn commit_edit_session(state: State<'_, AppState>, project_id: String) -> Result<u64, String> {
    let saved = opencut_mcp_server::edit_session::commit(&state.mcp.store, &project_id)?;
    let _ = state.mcp.change_tx.send(saved.id.clone());
    let _ = state.mcp.change_tx.send(format!("draft:{}", saved.id));
    Ok(saved.revision)
}

#[tauri::command]
fn discard_edit_session(state: State<'_, AppState>, project_id: String) -> bool {
    let discarded = opencut_mcp_server::edit_session::discard(&project_id);
    let _ = state.mcp.change_tx.send(format!("draft:{project_id}"));
    discarded
}

#[tauri::command]
fn get_agent_approval_mode(state: State<'_, AppState>) -> String {
    opencut_mcp_server::edit_session::approval_mode(&state.mcp.store)
}

#[tauri::command]
fn set_agent_approval_mode(state: State<'_, AppState>, mode: String) -> Result<(), String> {
    opencut_mcp_server::edit_session::set_approval_mode(&state.mcp.store, &mode)
}

#[tauri::command]
fn get_builtin_agent_settings(
    state: State<'_, AppState>,
) -> opencut_mcp_server::builtin_agent::BuiltinAgentSettingsView {
    opencut_mcp_server::builtin_agent::settings_view(&state.mcp)
}

/// 保存内置 Agent 设置；api_key 为 null 表示不修改，空字符串表示删除（存于 macOS 钥匙串）
#[tauri::command]
async fn save_builtin_agent_settings(
    state: State<'_, AppState>,
    settings: opencut_mcp_server::builtin_agent::BuiltinAgentSettings,
    api_key: Option<String>,
) -> Result<opencut_mcp_server::builtin_agent::BuiltinAgentSettingsView, String> {
    let mcp = state.mcp.clone();
    tokio::task::spawn_blocking(move || {
        opencut_mcp_server::builtin_agent::save_settings(&mcp, &settings, api_key.as_deref())?;
        Ok(opencut_mcp_server::builtin_agent::settings_view(&mcp))
    })
    .await
    .map_err(|e| format!("保存设置异常: {e}"))?
}

#[tauri::command]
fn cancel_external_agent_turn(state: State<'_, AppState>) -> bool {
    cancel_running_agent(&state.agent_pid)
}

#[tauri::command]
fn list_skills(state: State<'_, AppState>) -> Vec<SkillSummary> {
    list_skills_fs(&state.mcp.skills_dir)
}

#[tauri::command]
fn load_skill(state: State<'_, AppState>, slug: String) -> Result<LoadedSkill, String> {
    load_skill_fs(&state.mcp.skills_dir, &slug).ok_or_else(|| format!("未找到技能: {slug}"))
}

#[tauri::command]
async fn export_project_mp4(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    doc: ProjectDoc,
    output_path: String,
    width: Option<u32>,
    height: Option<u32>,
    use_hardware_encoder: bool,
    fps: Option<u32>,
    video_bitrate_kbps: Option<u32>,
    audio_only: Option<bool>,
) -> Result<ExportSummary, String> {
    let cancel_flag = Arc::clone(&state.export_cancel);
    cancel_flag.store(false, Ordering::Relaxed);
    let req = ExportRequest {
        output_path: PathBuf::from(output_path),
        width,
        height,
        use_hardware_encoder,
        fps,
        video_bitrate_kbps,
        audio_only: audio_only.unwrap_or(false),
    };

    tokio::task::spawn_blocking(move || {
        export_project_to_mp4(&doc, &req, &cancel_flag, |progress| {
            let _ = app.emit("export-progress", &progress);
        })
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn cancel_export(state: State<'_, AppState>) {
    state.export_cancel.store(true, Ordering::Relaxed);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "opencut=info".into()),
        )
        .init();

    let platform = current_platform();
    let hw = platform.hardware_profile();
    let paths = platform
        .ensure_app_dirs()
        .expect("初始化 ~/.opencut 数据目录失败");
    let db_path = paths.data_dir.join("opencut-v1.sqlite3");
    let store = Arc::new(ProjectStore::open(&db_path).expect("打开 SQLite 工程数据库失败"));
    let cache = Arc::new(
        DerivativeCache::new(paths.cache_dir.clone()).expect("初始化衍生缓存目录失败"),
    );
    let compositor = Arc::new(Mutex::new(None));
    let inference = InferenceScheduler::from_hardware(&hw);

    let mcp_token = load_or_create_mcp_token(&paths.mcp_token_file)
        .expect("初始化 MCP Bearer Token 失败");
    let (change_tx, _) = broadcast::channel::<String>(32);

    let mcp_state = McpServerState {
        store: Arc::clone(&store),
        compositor: Arc::clone(&compositor),
        token: mcp_token,
        skills_dir: paths.skills_dir.clone(),
        bound_port: Arc::new(Mutex::new(DEFAULT_MCP_PORT)),
        active_project_id: Arc::new(Mutex::new(None)),
        caller: Default::default(),
        change_tx: change_tx.clone(),
    };
    let mcp_for_bg = mcp_state.clone();
    let port_file = paths.mcp_port_file.clone();

    let audio_mixer = Arc::new(PreviewAudioMixer::new(Arc::clone(&cache)));
    // 代理状态变化推送给前端（AppHandle 在 setup 中才可用）
    let proxy_app: Arc<std::sync::OnceLock<tauri::AppHandle>> = Arc::default();
    let proxy_app_for_listener = Arc::clone(&proxy_app);
    let proxies = ProxyQueue::new(
        ProxyStore::new(cache.root_dir().join("proxies")).expect("初始化剪辑代理目录失败"),
        move |event| {
            if let Some(app) = proxy_app_for_listener.get() {
                let _ = app.emit("proxy-status", &event);
            }
        },
    );
    tauri::Builder::default()
        .manage(AppState {
            store,
            cache,
            compositor,
            preview_doc: Arc::new(Mutex::new(None)),
            audio_mixer,
            inference,
            mcp: mcp_state,
            export_cancel: Arc::new(AtomicBool::new(false)),
            agent_pid: Arc::new(Mutex::new(None)),
            proxies,
            preview_use_proxies: Arc::new(AtomicBool::new(true)),
            diag_dir: paths.data_dir.join("diagnostics"),
        })
        .setup(move |app| {
            let _ = proxy_app.set(app.handle().clone());
            // Agent 执行过程（工具调用 / 阶段说明）实时推给 AI 面板
            let activity_app = app.handle().clone();
            opencut_mcp_server::activity::set_sink(Arc::new(move |event: &serde_json::Value| {
                let _ = activity_app.emit("agent-activity", event.clone());
            }));
            let app_handle = app.handle().clone();
            let mut rx = change_tx.subscribe();
            tauri::async_runtime::spawn(async move {
                while let Ok(msg) = rx.recv().await {
                    // 草稿会话变化单独通知（真实工程未改动）
                    if let Some(project_id) = msg.strip_prefix("draft:") {
                        let _ = app_handle.emit("project-draft-updated", project_id.to_string());
                    } else {
                        let _ = app_handle.emit("project-updated", msg);
                    }
                }
            });

            tauri::async_runtime::spawn(async move {
                match bind_affinity_listener(&port_file).await {
                    Ok((listener, port)) => {
                        *mcp_for_bg.bound_port.lock().expect("port lock") = port;
                        tracing::info!(
                            "OpenCut MCP Server listening on http://127.0.0.1:{port}/api/external-mcp/mcp"
                        );
                        let router = build_router(mcp_for_bg);
                        if let Err(err) = axum::serve(listener, router).await {
                            tracing::error!("MCP Server 退出异常: {err}");
                        }
                    }
                    Err(err) => {
                        tracing::error!("无法启动 MCP Server: {err}");
                    }
                }
            });
            Ok(())
        })
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            get_system_diagnostics,
            request_edit_proxies,
            check_media_paths,
            fingerprint_files,
            playback_diag_config,
            write_playback_diag,
            exit_app,
            report_frontend_error,
            extract_still_frame,
            reverse_clip,
            list_snapshots,
            create_snapshot,
            keep_local_copy,
            restore_snapshot,
            rename_snapshot,
            delete_snapshot,
            find_relink_candidates_in,
            probe_relink_file,
            probe_media_sizes,
            get_edit_proxy_statuses,
            delete_edit_proxy,
            cancel_edit_proxy,
            set_preview_use_proxies,
            list_projects,
            create_project,
            load_project,
            save_project,
            rename_project,
            duplicate_project,
            delete_project,
            list_trash,
            restore_project,
            purge_project,
            get_last_project_id,
            import_local_media,
            reveal_in_file_manager,
            render_preview_frame,
            mix_preview_audio,
            refine_timeline_cuts,
            run_project_tool,
            get_asset_waveform,
            get_asset_thumbnail,
            render_text_layer,
            get_video_first_frame_sec,
            get_asset_playable_audio,
            get_asset_playable_video,
            get_local_asr_status,
            ack_exit,
            cancel_exit,
            list_asr_models,
            download_asr_model,
            cancel_asr_model_download,
            get_asr_settings,
            save_asr_settings,
            transcribe_media_local,
            import_srt_from_path,
            export_srt_to_path,
            get_mcp_connection_info,
            discover_agents,
            auto_connect_agent,
            run_external_agent_turn,
            get_builtin_agent_settings,
            get_edit_session,
            commit_edit_session,
            discard_edit_session,
            get_agent_approval_mode,
            set_agent_approval_mode,
            save_builtin_agent_settings,
            cancel_external_agent_turn,
            list_skills,
            load_skill,
            export_project_mp4,
            cancel_export,
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if !EXIT_ALLOWED.load(Ordering::SeqCst) {
                    api.prevent_close();
                    request_exit_after_flush(tauri::Manager::app_handle(window));
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("启动 OpenCut Tauri 应用失败")
        .run(|app, event| {
            // ⌘Q / 菜单退出：同样先落盘
            if let tauri::RunEvent::ExitRequested { api, code, .. } = &event {
                if code.is_none() && !EXIT_ALLOWED.load(Ordering::SeqCst) {
                    api.prevent_exit();
                    request_exit_after_flush(app);
                }
            }
        });
}
