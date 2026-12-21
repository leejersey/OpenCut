//! 离线渲染与导出管线：
//! Rust `wgpu` 逐帧合成（视频/变换/调色/单一真值字幕）+ 48kHz 音频全轨混音 + 平台硬件编码封装 MP4
//!
//! 自动适配 `crates/pal` 硬件编码策略（macOS `h264_videotoolbox`，Windows 预留 `h264_mf`/`h264_nvenc`），
//! 超 4K 或硬件编码失败时自动无缝回退至 `libx264`，确保 100% 导出成功率。

use opencut_audio_engine::{
    mix_timeline_window, AudioEngineSpec, DecodedAudioSource, WavStreamWriter, INTERNAL_CHANNELS,
    INTERNAL_SAMPLE_RATE,
};
use opencut_core::ProjectDoc;
use opencut_gpu_engine::GpuCompositor;
use opencut_media_io::{extract_pcm_f32_range, resolve_ffmpeg_bin};
use opencut_pal::current_hw_codec;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ExportError {
    #[error("工程中未找到可导出的时间轴")]
    MissingTimeline,
    #[error("导出已被用户取消")]
    Cancelled,
    #[error("GPU 合成失败: {0}")]
    Gpu(String),
    #[error("音频混音失败: {0}")]
    Audio(String),
    #[error("FFmpeg 编码封装失败: {0}")]
    Encoder(String),
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
}

pub type ExportResult<T> = Result<T, ExportError>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportRequest {
    pub output_path: PathBuf,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub use_hardware_encoder: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportProgress {
    pub current_frame: i64,
    pub total_frames: i64,
    pub percent: f32,
    pub encoder: String,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportSummary {
    pub output_path: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub total_frames: i64,
    pub used_encoder: String,
    pub elapsed_ms: u64,
    pub file_size_bytes: u64,
}

fn ensure_even(v: u32) -> u32 {
    let clamped = v.max(160);
    if clamped % 2 == 0 {
        clamped
    } else {
        clamped + 1
    }
}

fn compute_timeline_end_frame(doc: &ProjectDoc) -> ExportResult<(u32, u32, u32, i64)> {
    let tl = doc
        .timelines
        .iter()
        .find(|t| t.id == doc.active_timeline_id)
        .or_else(|| doc.timelines.first())
        .ok_or(ExportError::MissingTimeline)?;

    let mut end = 0_i64;
    for item in &tl.items {
        end = end.max(item.start_frame + item.duration_in_frames);
    }
    let total_frames = end.max(tl.fps.max(1) as i64);
    Ok((tl.width, tl.height, tl.fps.max(1), total_frames))
}

fn prepare_mixed_audio_wav(
    doc: &ProjectDoc,
    total_frames: i64,
    wav_path: &Path,
) -> ExportResult<()> {
    let tl = doc
        .timelines
        .iter()
        .find(|t| t.id == doc.active_timeline_id)
        .or_else(|| doc.timelines.first())
        .ok_or(ExportError::MissingTimeline)?;

    let asset_map: HashMap<&str, &opencut_core::MediaAsset> =
        doc.assets.iter().map(|a| (a.id.as_str(), a)).collect();

    // 按素材汇总时间轴实际用到的源区间，只解码该区间（前后留余量），避免整片长素材全量入内存
    let fps = tl.fps.max(1) as f64;
    let mut used_spans: HashMap<&str, (f64, f64)> = HashMap::new();
    for item in &tl.items {
        if !item.emits_audio() {
            continue;
        }
        let Some(ref asset_id) = item.source_asset_id else {
            continue;
        };
        let src_start = item.src_in_frame.max(0) as f64 / fps;
        let src_end = src_start + item.duration_in_frames.max(0) as f64 * item.playback_rate.max(0.05) / fps;
        let span = used_spans.entry(asset_id.as_str()).or_insert((src_start, src_end));
        span.0 = span.0.min(src_start);
        span.1 = span.1.max(src_end);
    }

    let mut decoded_audio: HashMap<String, DecodedAudioSource> = HashMap::new();
    for (asset_id, (span_start, span_end)) in used_spans {
        let Some(asset) = asset_map.get(asset_id) else {
            continue;
        };
        let path_str = asset
            .original_file_path
            .as_deref()
            .unwrap_or(asset.src.as_str());
        // 前后各留 3 秒：覆盖交叉淡化 / 转场越过切点所需的源余量
        let decode_start = (span_start - 3.0).max(0.0);
        let decode_dur = span_end - decode_start + 3.0;
        if let Ok(pcm) = extract_pcm_f32_range(
            Path::new(path_str),
            INTERNAL_SAMPLE_RATE,
            INTERNAL_CHANNELS,
            decode_start,
            Some(decode_dur),
        ) {
            decoded_audio.insert(
                asset_id.to_string(),
                DecodedAudioSource {
                    sample_rate: INTERNAL_SAMPLE_RATE,
                    channels: INTERNAL_CHANNELS,
                    interleaved: pcm,
                    kept_segments: None,
                    src_offset_frames: (decode_start * INTERNAL_SAMPLE_RATE as f64).round() as usize,
                    extra_spans: Vec::new(),
                },
            );
        }
    }

    // 分窗（10 秒）混音并流式写 WAV，混音缓冲内存与时间轴总时长无关
    let spec = AudioEngineSpec::default();
    let window_frames = (tl.fps.max(1) as i64) * 10;
    let mut writer = WavStreamWriter::create(wav_path, spec.sample_rate, spec.channels)
        .map_err(|e| ExportError::Audio(e.to_string()))?;
    let mut window_start = 0_i64;
    while window_start < total_frames {
        let count = window_frames.min(total_frames - window_start);
        let mixed = mix_timeline_window(tl, &decoded_audio, window_start, count, &spec);
        writer
            .write_samples(&mixed)
            .map_err(|e| ExportError::Audio(e.to_string()))?;
        window_start += count;
    }
    writer.finish().map_err(|e| ExportError::Audio(e.to_string()))?;
    Ok(())
}

fn run_encode_pass<F>(
    doc: &ProjectDoc,
    compositor: &mut GpuCompositor,
    wav_path: &Path,
    output_path: &Path,
    width: u32,
    height: u32,
    fps: u32,
    total_frames: i64,
    video_encoder: &str,
    cancel_flag: &AtomicBool,
    started: Instant,
    on_progress: &mut F,
) -> ExportResult<()>
where
    F: FnMut(ExportProgress),
{
    let size_arg = format!("{width}x{height}");
    let fps_arg = fps.to_string();

    let mut args: Vec<String> = vec![
        "-y".into(),
        "-v".into(),
        "error".into(),
        "-f".into(),
        "rawvideo".into(),
        "-pix_fmt".into(),
        "rgba".into(),
        "-s".into(),
        size_arg,
        "-r".into(),
        fps_arg,
        "-i".into(),
        "pipe:0".into(),
        "-i".into(),
        wav_path.to_string_lossy().to_string(),
        "-c:v".into(),
        video_encoder.into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
    ];

    if video_encoder == "libx264" {
        args.extend(["-preset".into(), "medium".into(), "-crf".into(), "19".into()]);
    } else if video_encoder.contains("videotoolbox") {
        args.extend(["-b:v".into(), "8M".into()]);
    }

    args.extend([
        "-c:a".into(),
        "aac".into(),
        "-b:a".into(),
        "192k".into(),
        "-movflags".into(),
        "+faststart".into(),
        "-shortest".into(),
        output_path.to_string_lossy().to_string(),
    ]);

    let mut child = Command::new(resolve_ffmpeg_bin())
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| ExportError::Encoder("无法打开 ffmpeg stdin 管道".into()))?;

    // 三级流水线：解码（流式解码器后台线程预读）→ GPU 合成回读（当前线程）→ 编码管道写入（写线程）
    let (frame_tx, frame_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(3);
    let writer = std::thread::Builder::new()
        .name("opencut-export-writer".into())
        .spawn(move || -> Option<String> {
            for buf in frame_rx {
                if let Err(err) = stdin.write_all(&buf) {
                    return Some(err.to_string());
                }
            }
            None
        })?;

    let abort = |child: &mut std::process::Child| {
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(output_path);
    };

    let mut write_err: Option<String> = None;
    for frame in 0..total_frames {
        if cancel_flag.load(Ordering::Relaxed) {
            drop(frame_tx);
            abort(&mut child);
            let _ = writer.join();
            compositor.release_decoders();
            return Err(ExportError::Cancelled);
        }

        let rendered = match compositor.render_timeline_frame(doc, frame, width, height) {
            Ok(r) => r,
            Err(e) => {
                drop(frame_tx);
                abort(&mut child);
                let _ = writer.join();
                compositor.release_decoders();
                return Err(ExportError::Gpu(e.to_string()));
            }
        };

        if frame_tx.send(rendered.frame.data).is_err() {
            // 写线程已因编码器退出而结束，具体错误在 join 时取回
            break;
        }

        if frame == 0 || (frame + 1) % 3 == 0 || frame + 1 == total_frames {
            on_progress(ExportProgress {
                current_frame: frame + 1,
                total_frames,
                percent: (((frame + 1) as f32) / (total_frames.max(1) as f32) * 100.0)
                    .clamp(0.0, 100.0),
                encoder: video_encoder.to_string(),
                elapsed_ms: started.elapsed().as_millis() as u64,
            });
        }
    }

    drop(frame_tx);
    if let Ok(Some(err)) = writer.join() {
        write_err = Some(err);
    }
    compositor.release_decoders();
    let output = child.wait_with_output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(ExportError::Encoder(format!(
            "{} (write_err={:?})",
            stderr, write_err
        )));
    }
    Ok(())
}

/// 完整离线导出 MP4：GPU 逐帧合成 + 音频混音 + 硬件编码（自动回退 libx264）
pub fn export_project_to_mp4<F>(
    doc: &ProjectDoc,
    req: &ExportRequest,
    cancel_flag: &AtomicBool,
    mut on_progress: F,
) -> ExportResult<ExportSummary>
where
    F: FnMut(ExportProgress),
{
    let started = Instant::now();
    let (tl_w, tl_h, fps, total_frames) = compute_timeline_end_frame(doc)?;
    let width = ensure_even(req.width.unwrap_or(tl_w));
    let height = ensure_even(req.height.unwrap_or(tl_h));

    if let Some(parent) = req.output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let tmp_wav = std::env::temp_dir().join(format!(
        "opencut_export_mix_{}.wav",
        uuid::Uuid::new_v4().simple()
    ));
    prepare_mixed_audio_wav(doc, total_frames, &tmp_wav)?;

    let mut compositor = GpuCompositor::new().map_err(|e| ExportError::Gpu(e.to_string()))?;
    let codec = current_hw_codec();

    let mut used_encoder = if req.use_hardware_encoder && width <= codec.max_hardware_width() {
        codec.preferred_h264_encoder().to_string()
    } else {
        "libx264".to_string()
    };

    let first_attempt = run_encode_pass(
        doc,
        &mut compositor,
        &tmp_wav,
        &req.output_path,
        width,
        height,
        fps,
        total_frames,
        &used_encoder,
        cancel_flag,
        started,
        &mut on_progress,
    );

    if let Err(err) = first_attempt {
        if matches!(err, ExportError::Cancelled) || used_encoder == "libx264" {
            let _ = std::fs::remove_file(&tmp_wav);
            return Err(err);
        }
        // 硬件编码失败自动回退 libx264 软编
        used_encoder = "libx264".to_string();
        let fallback = run_encode_pass(
            doc,
            &mut compositor,
            &tmp_wav,
            &req.output_path,
            width,
            height,
            fps,
            total_frames,
            &used_encoder,
            cancel_flag,
            started,
            &mut on_progress,
        );
        if let Err(fb_err) = fallback {
            let _ = std::fs::remove_file(&tmp_wav);
            return Err(fb_err);
        }
    }

    let _ = std::fs::remove_file(&tmp_wav);
    let file_size_bytes = std::fs::metadata(&req.output_path)?.len();

    Ok(ExportSummary {
        output_path: req.output_path.to_string_lossy().to_string(),
        width,
        height,
        fps,
        total_frames,
        used_encoder,
        elapsed_ms: started.elapsed().as_millis() as u64,
        file_size_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencut_core::{ClipFilters, ClipKind, ClipTransform, TimelineItem};
    use opencut_media_io::{probe_media_file, register_local_media};

    #[test]
    fn end_to_end_gpu_hardware_export_and_ffprobe_verify() {
        // 1. 合成 1.0 秒 320x180 带 440Hz 音频的测试源 MP4
        let id = uuid::Uuid::new_v4().simple().to_string();
        let src_mp4 = std::env::temp_dir().join(format!("opencut_e2e_src_{id}.mp4"));
        let out_mp4 = std::env::temp_dir().join(format!("opencut_e2e_out_{id}.mp4"));

        let synth = Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=0x2563eb:s=320x180:d=1.0:r=30",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1.0",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&src_mp4)
            .output()
            .expect("synthesize source mp4");
        assert!(synth.status.success());

        // 2. 构建含视频调色 + 中英文字幕层的真实 ProjectDoc
        let asset = register_local_media(&src_mp4).expect("register source");
        let mut doc = ProjectDoc::new("E2E 导出校验");
        doc.assets.push(asset.clone());
        {
            let tl = &mut doc.timelines[0];
            tl.fps = 30;
            tl.width = 640;
            tl.height = 360;
            tl.items.push(TimelineItem {
                id: "v1".into(),
                kind: ClipKind::Video,
                track_id: "V1".into(),
                start_frame: 0,
                duration_in_frames: 30,
                src_in_frame: 0,
                playback_rate: 1.0,
                source_asset_id: Some(asset.id),
                text: None,
                transform: ClipTransform::default(),
                filters: ClipFilters {
                    brightness: 1.08,
                    contrast: 1.05,
                    saturation: 1.15,
                    blur: 0.0,
                    ..ClipFilters::default()
                },
                volume: 0.9,
                fade_in_frames: 5,
                fade_out_frames: 5,
                disabled: false,
                label: Some("测试源视频".into()),
                link_group: None,
                audio_detached: false,
                preserve_pitch: true,
                reversed_from: None,
            });
            tl.items.push(TimelineItem {
                id: "c1".into(),
                kind: ClipKind::Text,
                track_id: "C1".into(),
                start_frame: 0,
                duration_in_frames: 30,
                src_in_frame: 0,
                playback_rate: 1.0,
                source_asset_id: None,
                text: Some("OpenCut GPU 硬件导出验收".into()),
                transform: ClipTransform::default(),
                filters: ClipFilters::default(),
                volume: 1.0,
                fade_in_frames: 0,
                fade_out_frames: 0,
                disabled: false,
                label: Some("字幕".into()),
                link_group: None,
                audio_detached: false,
                preserve_pitch: true,
                reversed_from: None,
            });
        }

        // 3. 运行真实 Metal GPU 合成 + VideoToolbox/x264 编码导出
        let cancel = AtomicBool::new(false);
        let mut progress_hits = 0_usize;
        let summary = export_project_to_mp4(
            &doc,
            &ExportRequest {
                output_path: out_mp4.clone(),
                width: Some(640),
                height: Some(360),
                use_hardware_encoder: true,
            },
            &cancel,
            |_p| progress_hits += 1,
        )
        .expect("export mp4");

        // 4. 用 ffprobe 严格校验导出的 MP4 分辨率、音视频双轨与时长
        let probed = probe_media_file(&out_mp4).expect("ffprobe exported mp4");
        let _ = std::fs::remove_file(&src_mp4);
        let _ = std::fs::remove_file(&out_mp4);

        assert!(summary.file_size_bytes > 5_000);
        assert!(progress_hits >= 2);
        assert!(probed.has_video);
        assert!(probed.has_audio);
        assert_eq!(probed.width, Some(640));
        assert_eq!(probed.height, Some(360));
        assert!(probed.duration_sec.unwrap_or(0.0) >= 0.85);
    }

    #[test]
    fn export_with_more_clips_than_decoder_sessions_completes() {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let src = std::env::temp_dir().join(format!("opencut_many_src_{id}.mp4"));
        let out = std::env::temp_dir().join(format!("opencut_many_out_{id}.mp4"));
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=30:d=3", "-f", "lavfi", "-i", "sine=duration=3", "-shortest", "-pix_fmt", "yuv420p"])
            .arg(&src)
            .status()
            .unwrap();
        assert!(ok.success());
        let asset = register_local_media(&src).unwrap();
        let mut doc = ProjectDoc::new("多片段导出");
        doc.assets.push(asset.clone());
        let tl = &mut doc.timelines[0];
        tl.fps = 30;
        tl.width = 320;
        tl.height = 180;
        // 20 个 3 帧跳剪片段（超过 12 个常驻解码会话上限，会触发会话淘汰）
        for k in 0..20_i64 {
            tl.items.push(TimelineItem {
                id: format!("c{k}"),
                kind: ClipKind::Video,
                track_id: "V1".into(),
                start_frame: k * 3,
                duration_in_frames: 3,
                src_in_frame: (k * 37) % 80,
                playback_rate: 1.0,
                source_asset_id: Some(asset.id.clone()),
                text: None,
                transform: ClipTransform::default(),
                filters: ClipFilters::default(),
                volume: 1.0,
                fade_in_frames: 0,
                fade_out_frames: 0,
                disabled: false,
                label: None,
                link_group: None,
                audio_detached: false,
                preserve_pitch: true,
                reversed_from: None,
            });
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let out_clone = out.clone();
        std::thread::spawn(move || {
            let cancel = AtomicBool::new(false);
            let r = export_project_to_mp4(
                &doc,
                &ExportRequest { output_path: out_clone, width: Some(320), height: Some(180), use_hardware_encoder: true },
                &cancel,
                |_| {},
            );
            let _ = tx.send(r.map(|s| s.total_frames));
        });
        let frames = rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("导出不得卡死")
            .expect("导出成功");
        assert_eq!(frames, 60);
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&out);
    }
}
