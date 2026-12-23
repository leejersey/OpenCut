//! 预览画面 / 声音的生成逻辑：Tauri 命令与预览回归测试（`examples/preview_server.rs`）共用

use base64::Engine;
use opencut_audio_engine::preview::PreviewAudioMixer;
use opencut_core::{CaptionStyle, ProjectDoc};
use opencut_gpu_engine::GpuCompositor;
use std::path::Path;

/// 精绘一帧，打包成前端 `decodePreviewFrame` 读取的格式（头部 + 后端名 + RGBA）
pub fn frame_bytes(comp: &mut GpuCompositor, doc: &ProjectDoc, frame: i64, width: u32, height: u32) -> Result<Vec<u8>, String> {
    let rendered = comp
        .render_timeline_frame(doc, frame, width.clamp(160, 1920), height.clamp(90, 1080))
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
    Ok(out)
}

/// 混出一段预览声音：48kHz 交错立体声 f32 小端
pub fn audio_bytes(mixer: &PreviewAudioMixer, doc: &ProjectDoc, start_frame: i64, frame_count: i64) -> Vec<u8> {
    let pcm = mixer.mix_window(doc, start_frame.max(0), frame_count.clamp(1, 60 * 60));
    pcm.iter().flat_map(|s| s.to_le_bytes()).collect()
}

/// 一条文字画好后的图：用导出同一套光栅化，裁掉透明边；位置与尺寸为占画面的比例
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderedText {
    data_url: String,
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

/// `style` 为空 = 普通文字层的默认样式；没有可见内容时返回 None
pub fn text_layer(text: &str, style: Option<&CaptionStyle>, width: u32, height: u32) -> Result<Option<RenderedText>, String> {
    let (w, h) = (width.clamp(2, 4096), height.clamp(2, 4096));
    let frame = match style {
        Some(style) => opencut_gpu_engine::rasterize_caption(w, h, text, style),
        None => opencut_gpu_engine::rasterize_text_overlay(w, h, text),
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
}

/// 定格帧 PNG：最长边限制 3840，避免超大素材截出巨大的文件
pub fn still_png(path: &Path, time_sec: f64, width: u32, height: u32) -> Result<Vec<u8>, String> {
    let scale = (3840.0 / width.max(height).max(1) as f64).min(1.0);
    let w = ((width.max(2) as f64 * scale) as u32) & !1;
    let h = ((height.max(2) as f64 * scale) as u32) & !1;
    let frame = opencut_media_io::decode_frame_rgba(path, time_sec.max(0.0), w, h).map_err(|e| e.to_string())?;
    opencut_media_io::encode_rgba_to_png(&frame).map_err(|e| e.to_string())
}
