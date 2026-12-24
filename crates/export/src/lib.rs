//! 离线渲染与导出管线：
//! Rust `wgpu` 逐帧合成（视频/变换/调色/单一真值字幕）+ 48kHz 音频全轨混音 + 平台硬件编码封装 MP4
//!
//! 自动适配 `crates/pal` 硬件编码策略（macOS `h264_videotoolbox`，Windows 按显卡选 `h264_nvenc` / `h264_amf` / `h264_qsv` / `h264_mf`），
//! 超 4K 或硬件编码失败时自动回退软件编码（x264 或苹果自带软件编码器），确保 100% 导出成功率。

use opencut_audio_engine::{
    mix_timeline_window, AudioEngineSpec, DecodedAudioSource, PcmSpan, WavStreamWriter, INTERNAL_CHANNELS,
    INTERNAL_SAMPLE_RATE,
};
use opencut_core::ProjectDoc;
use opencut_gpu_engine::GpuCompositor;
use opencut_media_io::color::{BT709_TAG_ARGS, RGB_TO_BT709_FILTER};
use opencut_media_io::{
    extract_pcm_f32_range_to_file, h264_encoder_args, hardware_h264_encoder, probe_media_file, read_pcm_f32_file, resolve_ffmpeg_bin, software_h264_encoder,
};
use opencut_pal::current_hw_codec;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use opencut_pal::command;
use std::process::Stdio;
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
    #[error("素材缺失，无法完整导出：{0}")]
    MissingMedia(String),
    #[error("画面解码失败，为避免成片缺画面已停止导出：{0}")]
    Decode(String),
    #[error("导出文件校验未通过：{0}")]
    Verify(String),
    #[error("导出路径是工程正在使用的素材「{0}」，为保护原素材已拒绝覆盖，请换一个文件名")]
    OverwritesSource(String),
}

pub type ExportResult<T> = Result<T, ExportError>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportRequest {
    pub output_path: PathBuf,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub use_hardware_encoder: bool,
    /// 输出帧率（缺省跟随时间轴）：按时间换算取时间轴帧
    #[serde(default)]
    pub fps: Option<u32>,
    /// 视频码率（kbps，缺省按分辨率与帧率估算）
    #[serde(default)]
    pub video_bitrate_kbps: Option<u32>,
    /// 只导出声音（按输出文件扩展名：.wav 无损，其余 AAC）
    #[serde(default)]
    pub audio_only: bool,
}

/// 自动码率：约 0.12 bit/像素/帧，最低 4Mbps（1080p30 ≈ 7.5Mbps，4K30 ≈ 30Mbps）
pub fn auto_bitrate_kbps(width: u32, height: u32, fps: u32) -> u32 {
    ((width as f64 * height as f64 * fps as f64 * 0.12 / 1000.0) as u32).max(4000)
}

/// 输出第 k 帧对应的时间轴帧（输出帧率与时间轴帧率不同时按时间换算）
pub fn timeline_frame_for_output(k: i64, tl_fps: u32, out_fps: u32) -> i64 {
    (k as f64 * tl_fps.max(1) as f64 / out_fps.max(1) as f64 + 1e-6).floor() as i64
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

/// 解码前后留的源余量（秒）：覆盖交叉淡化 / 转场越过切点所需的源素材
const AUDIO_SPAN_MARGIN_SEC: f64 = 3.0;
/// 同一素材两段用到的区间相距小于这个值就合并解码（避免过多零碎解码进程）
const AUDIO_SPAN_MERGE_GAP_SEC: f64 = 20.0;

/// 把片段用到的源区间（秒）加上余量后合并：相距很远的区间分开解码，长素材只用开头结尾时不会解码中间整段
pub fn merge_audio_spans(mut spans: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    spans.retain(|(a, b)| b > a);
    spans.sort_by(|x, y| x.0.total_cmp(&y.0));
    let mut out: Vec<(f64, f64)> = Vec::new();
    for (a, b) in spans {
        let (a, b) = ((a - AUDIO_SPAN_MARGIN_SEC).max(0.0), b + AUDIO_SPAN_MARGIN_SEC);
        match out.last_mut() {
            Some(last) if a - last.1 <= AUDIO_SPAN_MERGE_GAP_SEC => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

fn fmt_sec(sec: f64) -> String {
    let s = sec.max(0.0);
    format!("{:02}:{:04.1}", (s / 60.0).floor() as u64, s % 60.0)
}

/// 已解码到临时文件的音频源：混音时按窗口只读需要的部分，内存占用与素材时长无关
pub struct AudioSourceFiles {
    dir: PathBuf,
    /// 素材 ID → 若干段（起始采样帧, 采样帧数, 文件）
    spans: HashMap<String, Vec<(u64, u64, PathBuf)>>,
}

impl Drop for AudioSourceFiles {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl AudioSourceFiles {
    /// 读取混音 `[start_frame, start_frame + frame_count)` 需要的源声音
    fn window(&self, tl: &opencut_core::Timeline, start_frame: i64, frame_count: i64) -> ExportResult<HashMap<String, DecodedAudioSource>> {
        let sr = INTERNAL_SAMPLE_RATE as f64;
        let mut out = HashMap::new();
        for (asset_id, ranges) in opencut_audio_engine::window_source_ranges(tl, start_frame, frame_count) {
            let Some(files) = self.spans.get(&asset_id) else { continue };
            let mut pieces = Vec::new();
            for (s, e) in ranges {
                let (s, e) = ((s * sr).floor() as u64, (e * sr).ceil() as u64);
                for (offset, len, file) in files {
                    let (from, to) = (s.max(*offset), e.min(offset + len));
                    if to > from {
                        pieces.push(PcmSpan {
                            src_offset_frames: from as usize,
                            interleaved: read_pcm_f32_file(file, INTERNAL_CHANNELS, from - offset, to - from)
                                .map_err(|e| ExportError::Audio(format!("读取临时声音文件失败：{e}")))?,
                        });
                    }
                }
            }
            if let Some(source) = opencut_audio_engine::source_from_spans(pieces) {
                out.insert(asset_id, source);
            }
        }
        Ok(out)
    }
}

/// 解码时间轴实际用到的音频源区间到临时文件，供混音使用。
/// 解码失败时报错（指出素材与时间点），不会静默丢掉一段声音；素材本身没有音轨（无声视频）时跳过。
pub fn decode_timeline_audio(
    doc: &ProjectDoc,
    tl: &opencut_core::Timeline,
) -> ExportResult<AudioSourceFiles> {
    let asset_map: HashMap<&str, &opencut_core::MediaAsset> =
        doc.assets.iter().map(|a| (a.id.as_str(), a)).collect();

    let fps = tl.fps.max(1) as f64;
    let mut used: HashMap<&str, Vec<(f64, f64)>> = HashMap::new();
    for item in &tl.items {
        if !item.emits_audio() {
            continue;
        }
        let Some(ref asset_id) = item.source_asset_id else {
            continue;
        };
        let src_start = item.src_in_frame.max(0) as f64 / fps;
        let speed = opencut_core::SpeedMap::new(item);
        let src_end = src_start + speed.src_offset(item.duration_in_frames.max(0) as f64 + 1.0) / fps;
        used.entry(asset_id.as_str()).or_default().push((src_start, src_end));
    }

    let dir = std::env::temp_dir().join(format!("opencut_audio_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir)?;
    // 先建好再解码：中途报错时由 Drop 清理已写出的临时文件
    let mut decoded = AudioSourceFiles { dir, spans: HashMap::new() };
    for (asset_id, spans) in used {
        let Some(asset) = asset_map.get(asset_id) else {
            return Err(ExportError::Audio(format!("时间轴引用的素材不存在（{asset_id}），请重新链接或删除该片段")));
        };
        let path_str = asset.original_file_path.as_deref().unwrap_or(asset.src.as_str());
        let path = Path::new(path_str);
        let mut pieces: Vec<(u64, u64, PathBuf)> = Vec::new();
        let mut audio_range: Option<Option<(f64, f64)>> = None;
        for (start, end) in merge_audio_spans(spans) {
            let file = decoded.dir.join(format!("{}.f32", uuid::Uuid::new_v4().simple()));
            match extract_pcm_f32_range_to_file(path, INTERNAL_SAMPLE_RATE, INTERNAL_CHANNELS, start, end - start, &file) {
                Ok(frames) => {
                    // 文件中途损坏 / 截断时 ffmpeg 会正常结束但声音变短：按「声音流自身」的时长核对
                    // （声音流可以比画面短，例如只录了前一段声音，不能用整个文件的时长判断）
                    let got = frames as f64 / INTERNAL_SAMPLE_RATE as f64;
                    let short = asset.duration_sec.is_none_or(|t| got + 0.5 < (end.min(t) - start));
                    let range = if short {
                        *audio_range.get_or_insert_with(|| {
                            probe_media_file(path).ok().and_then(|p| Some((p.audio_start_sec.unwrap_or(0.0), p.audio_end_sec?)))
                        })
                    } else {
                        None
                    };
                    if let Some((audio_start, total)) = range {
                        let want = (end.min(total) - start).max(0.0);
                        // 整段都在声音开始之前（声音比画面晚开始）本来就没有声音
                        let before_audio = got < 0.01 && end - 0.1 <= audio_start;
                        if got + 0.5 < want && !before_audio {
                            return Err(ExportError::Audio(format!(
                                "素材「{}」的声音在 {} 之后读不出来（文件可能损坏或不完整）。为避免成片缺声音已停止导出",
                                asset.name,
                                fmt_sec(start + got)
                            )));
                        }
                    }
                    pieces.push(((start * INTERNAL_SAMPLE_RATE as f64).round() as u64, frames, file));
                }
                Err(err) => {
                    if !path.is_file() {
                        return Err(ExportError::Audio(format!("素材「{}」的文件不存在：{path_str}，请在素材池重新链接", asset.name)));
                    }
                    // 没有音轨的素材（无声视频）本来就不出声
                    if probe_media_file(path).is_ok_and(|p| !p.has_audio) {
                        break;
                    }
                    return Err(ExportError::Audio(format!(
                        "素材「{}」的声音在 {} 附近解码失败：{err}。为避免成片缺声音已停止导出",
                        asset.name,
                        fmt_sec(start + AUDIO_SPAN_MARGIN_SEC)
                    )));
                }
            }
        }
        if !pieces.is_empty() {
            decoded.spans.insert(asset_id.to_string(), pieces);
        }
    }
    Ok(decoded)
}

/// 混音响度扫描结果
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MixPeakScan {
    /// 整体峰值（dBFS，未削波前；> 0 表示爆音）
    pub peak_db: f32,
    /// 超过 0 dBFS 的区间（时间轴帧，按秒合并）
    pub clipping_spans: Vec<(i64, i64, f32)>,
}

/// 扫描活跃时间轴混音（含复合片段）的峰值，找出会爆音的区间
pub fn scan_mix_peaks(doc: &ProjectDoc) -> ExportResult<MixPeakScan> {
    let flat = opencut_core::compound::flatten_active(doc);
    let doc = flat.as_ref().unwrap_or(doc);
    let (_, _, fps, total_frames) = compute_timeline_end_frame(doc)?;
    let tl = doc
        .timelines
        .iter()
        .find(|t| t.id == doc.active_timeline_id)
        .or_else(|| doc.timelines.first())
        .ok_or(ExportError::MissingTimeline)?;
    let decoded = decode_timeline_audio(doc, tl)?;
    let spec = AudioEngineSpec::default();
    let fps = fps.max(1) as i64;
    let samples_per_frame = spec.sample_rate as f64 / fps as f64;
    let mut peak = 0_f32;
    let mut spans: Vec<(i64, i64, f32)> = Vec::new();
    let mut window_start = 0_i64;
    while window_start < total_frames {
        let count = (fps * 10).min(total_frames - window_start);
        let mixed = opencut_audio_engine::mix_timeline_window_raw(tl, &decoded.window(tl, window_start, count)?, window_start, count, &spec);
        // 每秒一个桶
        let mut sec = 0_i64;
        while sec * fps < count {
            let f0 = window_start + sec * fps;
            let f1 = (f0 + fps).min(window_start + count);
            let s0 = (((f0 - window_start) as f64 * samples_per_frame) as usize * 2).min(mixed.len());
            let s1 = (((f1 - window_start) as f64 * samples_per_frame) as usize * 2).min(mixed.len());
            let p = mixed[s0..s1].iter().fold(0_f32, |m, v| m.max(v.abs()));
            peak = peak.max(p);
            if p > 1.0 {
                match spans.last_mut() {
                    Some(last) if last.1 == f0 => {
                        last.1 = f1;
                        last.2 = last.2.max(p);
                    }
                    _ => spans.push((f0, f1, p)),
                }
            }
            sec += 1;
        }
        window_start += count;
    }
    let db = |v: f32| if v <= 1e-6 { -120.0 } else { 20.0 * v.log10() };
    Ok(MixPeakScan {
        peak_db: (db(peak) * 10.0).round() / 10.0,
        clipping_spans: spans.into_iter().map(|(a, b, p)| (a, b, (db(p) * 10.0).round() / 10.0)).collect(),
    })
}

fn prepare_mixed_audio_wav(
    doc: &ProjectDoc,
    total_frames: i64,
    wav_path: &Path,
    cancel_flag: &AtomicBool,
) -> ExportResult<()> {
    let tl = doc
        .timelines
        .iter()
        .find(|t| t.id == doc.active_timeline_id)
        .or_else(|| doc.timelines.first())
        .ok_or(ExportError::MissingTimeline)?;

    let decoded_audio = decode_timeline_audio(doc, tl)?;
    if cancel_flag.load(Ordering::Relaxed) {
        return Err(ExportError::Cancelled);
    }

    // 分窗（10 秒）混音并流式写 WAV，混音缓冲内存与时间轴总时长无关
    let spec = AudioEngineSpec::default();
    let window_frames = (tl.fps.max(1) as i64) * 10;
    let mut writer = WavStreamWriter::create(wav_path, spec.sample_rate, spec.channels)
        .map_err(|e| ExportError::Audio(e.to_string()))?;
    let mut window_start = 0_i64;
    while window_start < total_frames {
        if cancel_flag.load(Ordering::Relaxed) {
            return Err(ExportError::Cancelled);
        }
        let count = window_frames.min(total_frames - window_start);
        let mixed = mix_timeline_window(tl, &decoded_audio.window(tl, window_start, count)?, window_start, count, &spec);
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
    tl_fps: u32,
    bitrate_kbps: u32,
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
        "-vf".into(),
        RGB_TO_BT709_FILTER.into(),
    ];

    let kbps = format!("{bitrate_kbps}k");
    let (maxrate, bufsize) = (format!("{}k", bitrate_kbps * 3 / 2), format!("{}k", bitrate_kbps * 2));
    args.extend(h264_encoder_args(
        video_encoder,
        &kbps,
        &["-preset", "medium", "-b:v", &kbps, "-maxrate", &maxrate, "-bufsize", &bufsize],
    ));

    args.extend(BT709_TAG_ARGS.map(String::from));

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

    let mut child = command(resolve_ffmpeg_bin())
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
    let _ = compositor.take_decode_failures();
    for frame in 0..total_frames {
        if cancel_flag.load(Ordering::Relaxed) {
            drop(frame_tx);
            abort(&mut child);
            let _ = writer.join();
            compositor.release_decoders();
            return Err(ExportError::Cancelled);
        }

        let rendered = match compositor.render_timeline_frame(doc, timeline_frame_for_output(frame, tl_fps, fps), width, height) {
            Ok(r) => r,
            Err(e) => {
                drop(frame_tx);
                abort(&mut child);
                let _ = writer.join();
                compositor.release_decoders();
                return Err(ExportError::Gpu(e.to_string()));
            }
        };

        let failures = compositor.take_decode_failures();
        if let Some(first) = failures.first() {
            drop(frame_tx);
            abort(&mut child);
            let _ = writer.join();
            compositor.release_decoders();
            let sec = timeline_frame_for_output(frame, tl_fps, fps) as f64 / tl_fps.max(1) as f64;
            return Err(ExportError::Decode(format!("成片 {} 处：{first}", fmt_sec(sec))));
        }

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

/// 导出前检查：时间轴上会用到的素材文件都在（缺了就直接告诉用户是哪些，而不是导出一个缺画面 / 缺声音的成片）
pub fn missing_media(doc: &ProjectDoc) -> Vec<String> {
    let Some(tl) = doc.timelines.iter().find(|t| t.id == doc.active_timeline_id).or_else(|| doc.timelines.first()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in tl.items.iter().filter(|i| !i.disabled && !tl.tracks.get(&i.track_id).is_some_and(|t| t.hidden)) {
        if !matches!(item.kind, opencut_core::ClipKind::Video | opencut_core::ClipKind::Audio | opencut_core::ClipKind::Image) {
            continue;
        }
        let Some(id) = item.source_asset_id.as_deref() else { continue };
        let missing = match doc.assets.iter().find(|a| a.id == id) {
            None => Some(format!("片段「{}」引用的素材已从素材池删除", item.label.clone().unwrap_or_default())),
            Some(a) => {
                let path = a.original_file_path.as_deref().unwrap_or(a.src.as_str());
                let remote = path.starts_with("http://") || path.starts_with("https://") || path.starts_with("blob:");
                (!remote && !Path::new(path).is_file()).then(|| format!("「{}」（{path}）", a.name))
            }
        };
        if let Some(m) = missing {
            if !out.contains(&m) {
                out.push(m);
            }
        }
    }
    out
}

/// 两个路径是否指向同一个文件（规范化符号链接与 ..；macOS 默认文件系统不区分大小写）
fn same_file_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| -> Option<PathBuf> {
        if let Ok(c) = p.canonicalize() {
            return Some(c);
        }
        // 目标文件还不存在：规范化所在目录再接上文件名
        Some(p.parent()?.canonicalize().ok()?.join(p.file_name()?))
    };
    match (norm(a), norm(b)) {
        (Some(x), Some(y)) => {
            if cfg!(target_os = "macos") || cfg!(windows) {
                x.to_string_lossy().to_lowercase() == y.to_string_lossy().to_lowercase()
            } else {
                x == y
            }
        }
        _ => false,
    }
}

/// 写到同目录的临时文件，成功后再替换目标：导出失败 / 取消时不会破坏已有的同名文件
fn partial_path(output: &Path) -> PathBuf {
    let stem = output.file_stem().and_then(|s| s.to_str()).unwrap_or("export");
    let ext = output.extension().and_then(|s| s.to_str()).unwrap_or("mp4");
    output.with_file_name(format!(".{stem}.opencut-partial.{ext}"))
}

/// 替换目标文件，返回实际保存的位置。目标正被播放器打开时（Windows 不能覆盖）另存为「名字 (2)」，不让导出白跑
fn deliver(partial: &Path, target: &Path) -> std::io::Result<PathBuf> {
    let error = match opencut_pal::replace_file(partial, target) {
        Ok(()) => return Ok(target.to_path_buf()),
        Err(e) => e,
    };
    let stem = target.file_stem().and_then(|s| s.to_str()).unwrap_or("export");
    let ext = target.extension().and_then(|s| s.to_str()).unwrap_or("mp4");
    let spare = (2..100).map(|n| target.with_file_name(format!("{stem} ({n}).{ext}"))).find(|p| !p.exists());
    match spare {
        Some(p) if target.is_file() && std::fs::rename(partial, &p).is_ok() => Ok(p),
        _ => Err(error),
    }
}

/// 导出后校验：时长与预期一致、该有的画面 / 声音轨都在
fn verify_output(path: &Path, expected_sec: f64, expect_video: bool) -> ExportResult<()> {
    let info = probe_media_file(path).map_err(|e| ExportError::Verify(format!("无法读取导出的文件：{e}")))?;
    if expect_video && info.width.is_none() {
        return Err(ExportError::Verify("导出的文件里没有画面".into()));
    }
    if !info.has_audio {
        return Err(ExportError::Verify("导出的文件里没有声音轨".into()));
    }
    if let Some(d) = info.duration_sec {
        let tolerance = (expected_sec * 0.02).max(0.5);
        if (d - expected_sec).abs() > tolerance {
            return Err(ExportError::Verify(format!("导出时长 {d:.2}s 与时间轴 {expected_sec:.2}s 不一致")));
        }
    }
    Ok(())
}

/// 完整离线导出 MP4：GPU 逐帧合成 + 音频混音 + 硬件编码（自动回退软件编码）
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
    // 复合片段展开一次，后面整段导出都用展开后的工程
    let flat = opencut_core::compound::flatten_active(doc);
    let doc = flat.as_ref().unwrap_or(doc);
    let (tl_w, tl_h, tl_fps, tl_total_frames) = compute_timeline_end_frame(doc)?;
    let width = ensure_even(req.width.unwrap_or(tl_w));
    let height = ensure_even(req.height.unwrap_or(tl_h));
    let fps = req.fps.filter(|f| (1..=120).contains(f)).unwrap_or(tl_fps);
    // 输出帧数按时长换算
    let total_frames = ((tl_total_frames as f64) * fps as f64 / tl_fps as f64).round().max(1.0) as i64;
    let bitrate_kbps = req.video_bitrate_kbps.unwrap_or_else(|| auto_bitrate_kbps(width, height, fps));

    if let Some(parent) = req.output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    if cancel_flag.load(Ordering::Relaxed) {
        return Err(ExportError::Cancelled);
    }
    // 绝不覆盖工程正在使用的素材文件
    if let Some(asset) = doc.assets.iter().find(|a| {
        let src = a.original_file_path.as_deref().unwrap_or(a.src.as_str());
        same_file_path(Path::new(src), &req.output_path)
    }) {
        return Err(ExportError::OverwritesSource(asset.name.clone()));
    }
    let missing = missing_media(doc);
    if !missing.is_empty() {
        let more = if missing.len() > 5 { format!(" 等 {} 个", missing.len()) } else { String::new() };
        return Err(ExportError::MissingMedia(format!("{}{more}，请先在素材池重新链接", missing.iter().take(5).cloned().collect::<Vec<_>>().join("、"))));
    }
    let partial = partial_path(&req.output_path);
    let _ = std::fs::remove_file(&partial);
    let expected_sec = tl_total_frames as f64 / tl_fps.max(1) as f64;

    let tmp_wav = std::env::temp_dir().join(format!(
        "opencut_export_mix_{}.wav",
        uuid::Uuid::new_v4().simple()
    ));
    if let Err(e) = prepare_mixed_audio_wav(doc, tl_total_frames, &tmp_wav, cancel_flag) {
        let _ = std::fs::remove_file(&tmp_wav);
        return Err(e);
    }

    if req.audio_only {
        // 只导出声音：WAV 直接拷贝，其余编码为 AAC
        let wav_out = req.output_path.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav"));
        let result = if wav_out {
            std::fs::copy(&tmp_wav, &partial).map(|_| ()).map_err(ExportError::from)
        } else {
            let out = command(resolve_ffmpeg_bin())
                .args(["-y", "-v", "error", "-i"])
                .arg(&tmp_wav)
                .args(["-c:a", "aac", "-b:a", "256k", "-movflags", "+faststart", "-f", "mp4"])
                .arg(&partial)
                .output()?;
            if out.status.success() {
                Ok(())
            } else {
                Err(ExportError::Encoder(String::from_utf8_lossy(&out.stderr).trim().to_string()))
            }
        };
        let _ = std::fs::remove_file(&tmp_wav);
        let result = result
            .and_then(|_| if cancel_flag.load(Ordering::Relaxed) { Err(ExportError::Cancelled) } else { Ok(()) })
            .and_then(|_| verify_output(&partial, expected_sec, false));
        if let Err(e) = result {
            let _ = std::fs::remove_file(&partial);
            return Err(e);
        }
        let output_path = deliver(&partial, &req.output_path)?;
        return Ok(ExportSummary {
            output_path: output_path.to_string_lossy().to_string(),
            width: 0,
            height: 0,
            fps: tl_fps,
            total_frames: tl_total_frames,
            used_encoder: if wav_out { "pcm".into() } else { "aac".into() },
            elapsed_ms: started.elapsed().as_millis() as u64,
            file_size_bytes: std::fs::metadata(&output_path)?.len(),
        });
    }

    let mut compositor = GpuCompositor::new().map_err(|e| ExportError::Gpu(e.to_string()))?;
    let codec = current_hw_codec();

    let mut used_encoder = if req.use_hardware_encoder && width <= codec.max_hardware_width() {
        hardware_h264_encoder().to_string()
    } else {
        software_h264_encoder().to_string()
    };

    let first_attempt = run_encode_pass(
        doc,
        &mut compositor,
        &tmp_wav,
        &partial,
        width,
        height,
        fps,
        total_frames,
        tl_fps,
        bitrate_kbps,
        &used_encoder,
        cancel_flag,
        started,
        &mut on_progress,
    );

    if let Err(err) = first_attempt {
        if matches!(err, ExportError::Cancelled) || used_encoder == software_h264_encoder() {
            let _ = std::fs::remove_file(&tmp_wav);
            return Err(err);
        }
        // 硬件编码失败自动回退软件编码
        used_encoder = software_h264_encoder().to_string();
        let fallback = run_encode_pass(
            doc,
            &mut compositor,
            &tmp_wav,
            &partial,
            width,
            height,
            fps,
            total_frames,
            tl_fps,
            bitrate_kbps,
            &used_encoder,
            cancel_flag,
            started,
            &mut on_progress,
        );
        if let Err(fb_err) = fallback {
            let _ = std::fs::remove_file(&tmp_wav);
            return Err(match fb_err {
                ExportError::Encoder(e) if e.contains("could not create MFT") => ExportError::Encoder(
                    "系统里没有 H.264 编码组件。Windows N / KN 版请在「设置 → 可选功能」里安装「媒体功能包」后重试".into(),
                ),
                other => other,
            });
        }
    }

    let _ = std::fs::remove_file(&tmp_wav);
    let verified = if cancel_flag.load(Ordering::Relaxed) { Err(ExportError::Cancelled) } else { verify_output(&partial, expected_sec, true) };
    if let Err(e) = verified {
        let _ = std::fs::remove_file(&partial);
        return Err(e);
    }
    // 校验通过才替换目标文件
    let output_path = deliver(&partial, &req.output_path)?;
    let file_size_bytes = std::fs::metadata(&output_path)?.len();

    Ok(ExportSummary {
        output_path: output_path.to_string_lossy().to_string(),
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
    use std::process::Command;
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
                caption_source: None,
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
                caption_source: None,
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
                fps: None,
                video_bitrate_kbps: None,
                audio_only: false,
            },
            &cancel,
            |_p| progress_hits += 1,
        )
        .expect("export mp4");

        // 4b. 改帧率（30 → 15）：帧数减半、时长不变；仅导出声音
        let out15 = out_mp4.with_extension("15fps.mp4");
        let s15 = export_project_to_mp4(
            &doc,
            &ExportRequest {
                output_path: out15.clone(),
                width: Some(320),
                height: Some(180),
                use_hardware_encoder: true,
                fps: Some(15),
                video_bitrate_kbps: Some(2000),
                audio_only: false,
            },
            &cancel,
            |_| {},
        )
        .expect("export 15fps");
        assert_eq!(s15.fps, 15);
        assert_eq!(s15.total_frames, (summary.total_frames + 1) / 2);
        let p15 = probe_media_file(&out15).unwrap();
        assert!((p15.fps.unwrap_or(0.0) - 15.0).abs() < 0.5, "{:?}", p15.fps);
        assert!((p15.duration_sec.unwrap_or(0.0) - probe_media_file(&out_mp4).unwrap().duration_sec.unwrap_or(0.0)).abs() < 0.15);
        let _ = std::fs::remove_file(&out15);
        for ext in ["wav", "m4a"] {
            let out_a = out_mp4.with_extension(ext);
            let sa = export_project_to_mp4(
                &doc,
                &ExportRequest {
                    output_path: out_a.clone(),
                    width: None,
                    height: None,
                    use_hardware_encoder: true,
                    fps: None,
                    video_bitrate_kbps: None,
                    audio_only: true,
                },
                &cancel,
                |_| {},
            )
            .expect("export audio only");
            let pa = probe_media_file(&out_a).unwrap();
            assert!(pa.has_audio && !pa.has_video, "{ext} 只有声音");
            assert!(sa.file_size_bytes > 1000);
            let _ = std::fs::remove_file(&out_a);
        }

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
                caption_source: None,
            });
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let out_clone = out.clone();
        std::thread::spawn(move || {
            let cancel = AtomicBool::new(false);
            let r = export_project_to_mp4(
                &doc,
                &ExportRequest { output_path: out_clone, width: Some(320), height: Some(180), use_hardware_encoder: true, fps: None, video_bitrate_kbps: None, audio_only: false },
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

    #[test]
    fn audio_spans_only_cover_what_the_timeline_uses() {
        // 2 小时素材只用开头和结尾：分两段解码，不解码中间整段
        let spans = merge_audio_spans(vec![(7190.0, 7200.0), (0.0, 10.0), (12.0, 15.0)]);
        assert_eq!(spans, vec![(0.0, 18.0), (7187.0, 7203.0)]);
        // 相距不到 20 秒的合并
        assert_eq!(merge_audio_spans(vec![(0.0, 5.0), (25.0, 30.0)]), vec![(0.0, 33.0)]);
        assert!(merge_audio_spans(vec![(5.0, 5.0)]).is_empty());
    }

    fn one_clip_doc(asset: &opencut_core::MediaAsset, frames: i64) -> ProjectDoc {
        let mut doc = ProjectDoc::new("导出可靠性");
        doc.assets.push(asset.clone());
        let tl = &mut doc.timelines[0];
        tl.fps = 30;
        tl.width = 320;
        tl.height = 180;
        tl.items.push(serde_json::from_value(serde_json::json!({
            "id": "v", "kind": "video", "trackId": "V1", "startFrame": 0, "durationInFrames": frames,
            "srcInFrame": 0, "playbackRate": 1.0, "sourceAssetId": asset.id, "volume": 1.0,
            "fadeInFrames": 0, "fadeOutFrames": 0, "label": "测试片段"
        })).unwrap());
        doc
    }

    fn run_export(doc: &ProjectDoc, out: &Path) -> ExportResult<ExportSummary> {
        let cancel = AtomicBool::new(false);
        export_project_to_mp4(
            doc,
            &ExportRequest { output_path: out.to_path_buf(), width: Some(320), height: Some(180), use_hardware_encoder: true, fps: None, video_bitrate_kbps: None, audio_only: false },
            &cancel,
            |_| {},
        )
    }

    #[test]
    fn export_never_silently_drops_media_and_keeps_existing_file_on_failure() {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let dir = std::env::temp_dir().join(format!("opencut_reliab_{id}"));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.mp4");
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=30:d=4", "-f", "lavfi", "-i", "sine=duration=4", "-shortest", "-pix_fmt", "yuv420p", "-movflags", "+faststart"])
            .arg(&src)
            .status()
            .unwrap();
        assert!(ok.success());
        let asset = register_local_media(&src).unwrap();
        let out = dir.join("成片.mp4");
        std::fs::write(&out, b"OLD").unwrap();
        let untouched = || std::fs::read(&out).unwrap() == b"OLD" && !partial_path(&out).exists();

        // 1. 素材文件不在：导出前直接报出是哪个素材，旧文件不动
        let mut gone = asset.clone();
        gone.original_file_path = Some(dir.join("不存在.mp4").to_string_lossy().into_owned());
        gone.src = gone.original_file_path.clone().unwrap();
        let err = run_export(&one_clip_doc(&gone, 120), &out).unwrap_err();
        eprintln!("缺素材导出报错：{err}");
        assert!(matches!(err, ExportError::MissingMedia(_)), "{err}");
        assert!(untouched());

        // 2. 文件后半段损坏（截断）：报错指出素材与时间点，而不是导出一个后半段缺画面 / 缺声音的成片
        let bytes = std::fs::read(&src).unwrap();
        let broken = dir.join("broken.mp4");
        std::fs::write(&broken, &bytes[..bytes.len() * 2 / 5]).unwrap();
        let mut half = asset.clone();
        half.original_file_path = Some(broken.to_string_lossy().into_owned());
        half.src = half.original_file_path.clone().unwrap();
        let err = run_export(&one_clip_doc(&half, 120), &out).unwrap_err();
        eprintln!("截断文件导出报错：{err}");
        assert!(matches!(err, ExportError::Audio(_) | ExportError::Decode(_)), "{err}");
        assert!(err.to_string().contains("src.mp4") || err.to_string().contains("测试片段"), "错误里要指出素材: {err}");
        assert!(untouched());

        // 2b. 无声视频后半段损坏：声音本来就没有，靠逐帧画面检查拦下
        let silent = dir.join("silent.mp4");
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=30:d=4", "-an", "-pix_fmt", "yuv420p", "-movflags", "+faststart"])
            .arg(&silent)
            .status()
            .unwrap();
        assert!(ok.success());
        let silent_asset = register_local_media(&silent).unwrap();
        let sbytes = std::fs::read(&silent).unwrap();
        std::fs::write(&silent, &sbytes[..sbytes.len() * 2 / 5]).unwrap();
        let err = run_export(&one_clip_doc(&silent_asset, 120), &out).unwrap_err();
        eprintln!("无声视频截断导出报错：{err}");
        assert!(matches!(err, ExportError::Decode(_)), "{err}");
        assert!(untouched());

        // 3. 正常导出：校验通过后才替换旧文件
        let summary = run_export(&one_clip_doc(&asset, 120), &out).expect("正常导出");
        assert!(summary.file_size_bytes > 5_000);
        assert!(probe_media_file(&out).unwrap().has_video && !partial_path(&out).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_never_overwrites_sources_honors_cancel_and_accepts_short_audio_streams() {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let dir = std::env::temp_dir().join(format!("opencut_safety_{id}"));
        std::fs::create_dir_all(&dir).unwrap();

        // 1. 3 秒 WAV 剪成 1 秒，导出到原文件路径（含大小写不同的写法）：拒绝，原素材不变
        let wav = dir.join("voice.wav");
        assert!(Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "sine=duration=3"])
            .arg(&wav)
            .status()
            .unwrap()
            .success());
        let before = std::fs::read(&wav).unwrap();
        let asset = register_local_media(&wav).unwrap();
        let mut doc = ProjectDoc::new("保护原素材");
        doc.assets.push(asset.clone());
        doc.timelines[0].fps = 30;
        doc.timelines[0].items.push(serde_json::from_value(serde_json::json!({
            "id": "a", "kind": "audio", "trackId": "A1", "startFrame": 0, "durationInFrames": 30,
            "srcInFrame": 0, "playbackRate": 1.0, "sourceAssetId": asset.id, "volume": 1.0,
            "fadeInFrames": 0, "fadeOutFrames": 0
        })).unwrap());
        let cancel = AtomicBool::new(false);
        let audio_req = |out: PathBuf| ExportRequest { output_path: out, width: None, height: None, use_hardware_encoder: false, fps: None, video_bitrate_kbps: None, audio_only: true };
        for target in [wav.clone(), dir.join("VOICE.WAV")] {
            let err = export_project_to_mp4(&doc, &audio_req(target), &cancel, |_| {}).unwrap_err();
            assert!(matches!(err, ExportError::OverwritesSource(_)), "{err}");
        }
        assert_eq!(std::fs::read(&wav).unwrap(), before, "原素材一个字节都不变");

        // 2. 已经取消：仅导出声音也不产出文件
        let out = dir.join("out.wav");
        cancel.store(true, Ordering::SeqCst);
        let err = export_project_to_mp4(&doc, &audio_req(out.clone()), &cancel, |_| {}).unwrap_err();
        assert!(matches!(err, ExportError::Cancelled), "{err}");
        assert!(!out.exists() && !partial_path(&out).exists());
        cancel.store(false, Ordering::SeqCst);

        // 3. 3 秒视频、声音只有前 1 秒（合法素材）：用到 3 秒也能正常导出，不误报损坏
        let mp4 = dir.join("short_audio.mp4");
        assert!(Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=30:d=3", "-f", "lavfi", "-i", "sine=duration=1", "-pix_fmt", "yuv420p", "-c:a", "aac"])
            .arg(&mp4)
            .status()
            .unwrap()
            .success());
        let v = register_local_media(&mp4).unwrap();
        let probe = probe_media_file(&mp4).unwrap();
        assert!(probe.audio_duration_sec.unwrap_or(9.0) < 1.5, "声音流时长单独记录: {probe:?}");
        let summary = run_export(&one_clip_doc(&v, 90), &dir.join("成片.mp4")).expect("声音比画面短的合法素材能导出");
        assert_eq!(summary.total_frames, 90);

        // 4. 画面 2 秒、声音 4 秒（录屏常见）：用满 4 秒导出，后 2 秒停在最后一帧，不误报画面损坏
        let tail = dir.join("audio_tail.mp4");
        assert!(Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=30:d=2", "-f", "lavfi", "-i", "sine=duration=4", "-pix_fmt", "yuv420p", "-c:a", "aac"])
            .arg(&tail)
            .status()
            .unwrap()
            .success());
        let t = register_local_media(&tail).unwrap();
        assert!(t.duration_sec.unwrap_or(0.0) > 3.5, "文件时长按较长的声音流算");
        run_export(&one_clip_doc(&t, 120), &dir.join("成片2.mp4")).expect("画面比声音短的合法素材能导出");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 纯色素材导出后，按播放器的方式（BT.709）读回应与原色一致；HDR 素材应与代理一致
    #[test]
    fn exported_colors_match_source_and_hdr_matches_proxy() {
        let dir = std::env::temp_dir().join(format!("opencut_color_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let pixel = |p: &Path| -> [i32; 3] {
            let o = Command::new("ffmpeg")
                .args(["-v", "error", "-i"])
                .arg(p)
                .args(["-frames:v", "1", "-vf", "scale=in_color_matrix=bt709,format=rgb24,crop=2:2", "-f", "rawvideo", "-"])
                .output()
                .unwrap();
            [o.stdout[0] as i32, o.stdout[1] as i32, o.stdout[2] as i32]
        };
        let close = |a: [i32; 3], b: [i32; 3], tol: i32| a.iter().zip(&b).all(|(x, y)| (x - y).abs() <= tol);
        let synth = |name: &str, color: &str, vf: &str, extra: &[&str]| -> PathBuf {
            let p = dir.join(name);
            let ok = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i", &format!("color=c={color}:s=1280x720:r=30:d=0.5,format=rgb24"), "-vf", vf])
                .args(extra)
                .arg(&p)
                .status()
                .unwrap()
                .success();
            assert!(ok, "{name}");
            p
        };
        let export = |src: &Path, software: bool| -> PathBuf {
            let asset = register_local_media(src).unwrap();
            let mut doc = ProjectDoc::new("色彩");
            let tl = &mut doc.timelines[0];
            (tl.width, tl.height, tl.fps) = (1280, 720, 30);
            tl.items.push(
                serde_json::from_value(serde_json::json!({
                    "id": "v1", "kind": "video", "trackId": "V1", "startFrame": 0, "durationInFrames": 10,
                    "srcInFrame": 0, "playbackRate": 1.0, "sourceAssetId": asset.id,
                    "transform": ClipTransform::default(), "filters": ClipFilters::default(),
                    "volume": 1.0, "fadeInFrames": 0, "fadeOutFrames": 0, "disabled": false
                }))
                .unwrap(),
            );
            doc.assets.push(asset);
            let out = src.with_extension(if software { "sw.out.mp4" } else { "out.mp4" });
            let req = ExportRequest {
                output_path: out.clone(),
                width: None,
                height: None,
                use_hardware_encoder: !software,
                fps: None,
                video_bitrate_kbps: None,
                audio_only: false,
            };
            export_project_to_mp4(&doc, &req, &AtomicBool::new(false), |_| {}).unwrap();
            out
        };

        let want = [198, 58, 37];
        let tag709 = "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv";
        let untagged = "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=colorspace=unknown:color_primaries=unknown:color_trc=unknown:range=unknown";
        let x264 = ["-c:v", "libx264", "-qp", "4"];
        for (name, vf) in [("tagged.mp4", tag709), ("untagged.mp4", untagged)] {
            let src = synth(name, "0xC63A25", vf, &x264);
            for software in [false, true] {
                let out = export(&src, software);
                let got = pixel(&out);
                assert!(close(got, want, 4), "{name} software={software}: {got:?}");
                let tags = Command::new(opencut_media_io::resolve_ffprobe_bin())
                    .args(["-v", "error", "-select_streams", "v:0", "-of", "csv=p=0"])
                    .args(["-show_entries", "stream=color_range,color_space,color_transfer,color_primaries"])
                    .arg(&out)
                    .output()
                    .unwrap();
                assert_eq!(String::from_utf8_lossy(&tags.stdout).trim(), "tv,bt709,bt709,bt709", "成片应写明色彩标记");
            }
        }

        for (name, trc) in [("hlg.mp4", "arib-std-b67"), ("pq.mp4", "smpte2084")] {
            let vf = format!("scale=out_color_matrix=bt2020:out_range=tv,format=yuv420p,setparams=colorspace=bt2020nc:color_primaries=bt2020:color_trc={trc}:range=tv");
            let src = synth(name, "0x907060", &vf, &x264);
            let store = opencut_media_io::ProxyStore::new(dir.join("proxies")).unwrap();
            let proxy = store.build(&src, &AtomicBool::new(false), |_| {}).unwrap();
            let (p, e) = (pixel(&proxy), pixel(&export(&src, false)));
            assert!(close(p, e, 4), "{name}: 代理 {p:?} 与成片 {e:?} 应一致");
            assert!(!close(e, [0x90, 0x70, 0x60], 8), "{name}: 应做过色调映射 {e:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 声音比画面晚 1.2 秒开始的素材：成片里声音仍在 1.2 秒处；只用到声音开始前的片段也能导出
    #[test]
    fn late_audio_stays_in_place_after_export() {
        let dir = std::env::temp_dir().join(format!("opencut_late_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("late.mp4");
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=s=160x90:r=30:d=4", "-itsoffset", "1.2", "-f", "lavfi", "-i", "sine=frequency=440:duration=2.8"])
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
            .arg(&src)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let first_sound = |p: &Path| -> Option<f64> {
            let pcm = opencut_media_io::extract_pcm_f32(p, 48_000, 1).unwrap();
            pcm.iter().position(|v| v.abs() > 0.02).map(|i| i as f64 / 48_000.0)
        };
        let reversed = dir.join("rev.mp4");
        opencut_media_io::reverse::reverse_segment(&src, &reversed, 0.0, 4.0, |_| {}).unwrap();
        // 倒放：原 1.2~4.0 秒有声 → 倒放后 0~2.8 秒有声，之后静音
        let pcm = opencut_media_io::extract_pcm_f32(&reversed, 48_000, 1).unwrap();
        let rms = |a: f64, b: f64| {
            let s = &pcm[((a * 48_000.0) as usize).min(pcm.len())..((b * 48_000.0) as usize).min(pcm.len())];
            (s.iter().map(|v| v * v).sum::<f32>() / s.len().max(1) as f32).sqrt()
        };
        assert!(rms(0.1, 2.7) > 0.05 && rms(2.9, 3.9) < 1e-3, "倒放声音位置: {} {}", rms(0.1, 2.7), rms(2.9, 3.9));

        for (frames, want) in [(90_i64, Some(1.2)), (30, None)] {
            let asset = register_local_media(&src).unwrap();
            let mut doc = ProjectDoc::new("晚到的声音");
            let tl = &mut doc.timelines[0];
            (tl.width, tl.height, tl.fps) = (160, 90, 30);
            tl.items.push(
                serde_json::from_value(serde_json::json!({
                    "id": "v1", "kind": "video", "trackId": "V1", "startFrame": 0, "durationInFrames": frames,
                    "srcInFrame": 0, "playbackRate": 1.0, "sourceAssetId": asset.id,
                    "transform": ClipTransform::default(), "filters": ClipFilters::default(),
                    "volume": 1.0, "fadeInFrames": 0, "fadeOutFrames": 0, "disabled": false
                }))
                .unwrap(),
            );
            doc.assets.push(asset);
            let out = dir.join(format!("out{frames}.mp4"));
            let req = ExportRequest {
                output_path: out.clone(),
                width: None,
                height: None,
                use_hardware_encoder: true,
                fps: None,
                video_bitrate_kbps: None,
                audio_only: false,
            };
            export_project_to_mp4(&doc, &req, &AtomicBool::new(false), |_| {}).unwrap();
            match (first_sound(&out), want) {
                (Some(got), Some(w)) => assert!((got - w).abs() < 0.04, "声音应在 {w}s，实际 {got}s"),
                (None, None) => {}
                (got, _) => panic!("{frames} 帧：{got:?} / 期望 {want:?}"),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod real_project {
    use super::*;

    /// 用真实工程跑一遍严格导出（手动运行：OPENCUT_REAL_DOC=/path/doc.json cargo test -p opencut-export -- --ignored real_project）
    #[test]
    #[ignore]
    fn real_project_exports_without_false_alarms() {
        let Ok(path) = std::env::var("OPENCUT_REAL_DOC") else { return };
        let doc: ProjectDoc = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let out = std::env::temp_dir().join("opencut_real_project_check.mp4");
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let res = export_project_to_mp4(
            &doc,
            &ExportRequest { output_path: out.clone(), width: Some(320), height: Some(180), use_hardware_encoder: true, fps: None, video_bitrate_kbps: Some(600), audio_only: false },
            &cancel,
            |_| {},
        );
        eprintln!("真实工程导出：{:?}，用时 {:.1}s", res.as_ref().map(|s| (s.total_frames, s.file_size_bytes)), started.elapsed().as_secs_f64());
        res.expect("真实工程应能完整导出");
        let _ = std::fs::remove_file(&out);
    }
}
