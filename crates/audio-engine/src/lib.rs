//! 独立帧级音频混音引擎（内部统一 48kHz / f32 / Stereo）
//!
//! 预览播放与离线导出共用同一混音图，支持：
//! - 多轨混音与轨道静音（muted）
//! - Clip 音量、淡入淡出包络（fadeInFrames / fadeOutFrames）
//! - `srcInFrame` 与 `playbackRate` 线性插值重采样
//! - 口播非破坏性剪辑的 `KeptSegment` 连续切片重映射
//! - 标准 PCM16 WAV 落盘输出

use opencut_core::{ClipKind, Timeline};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use thiserror::Error;

pub mod preview;

pub const INTERNAL_SAMPLE_RATE: u32 = 48_000;
pub const INTERNAL_CHANNELS: u16 = 2;
/// 片段首尾没有相邻片段时的去爆音微淡化时长（秒）
pub const AUTO_DECLICK_SEC: f64 = 0.004;
/// 跳剪点（与相邻片段源不连续）的等功率交叉淡化总时长（秒）：前段越过切点多播一半、后段提前一半开始，
/// 用源素材在切点外的余量（handle）互相重叠，平滑掉环境底噪 / 呼吸的突变
pub const CUT_CROSSFADE_SEC: f64 = 0.015;

/// 片段一侧边缘的处理方式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EdgeMode {
    /// 与相邻片段在时间轴和源上都连续（原地切分）：不做任何处理
    Continuous,
    /// 跳剪：与相邻片段等功率交叉淡化（越过边缘使用源 handle）
    Crossfade,
    /// 没有相邻片段：边缘内侧短淡入 / 淡出
    Fade,
}

/// 等功率淡化曲线：x 从 0 到 1，增益从 0 到 1（与对侧 cos 曲线功率和恒定）
fn equal_power(x: f64) -> f32 {
    (x.clamp(0.0, 1.0) * std::f64::consts::FRAC_PI_2).sin() as f32
}

#[derive(Debug, Error)]
pub enum AudioEngineError {
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
}

pub type AudioResult<T> = Result<T, AudioEngineError>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioEngineSpec {
    pub sample_rate: u32,
    pub channels: u16,
}

impl Default for AudioEngineSpec {
    fn default() -> Self {
        Self {
            sample_rate: INTERNAL_SAMPLE_RATE,
            channels: INTERNAL_CHANNELS,
        }
    }
}

/// 口播非破坏性删词/去静音后的保留采样区间（按源素材采样索引定义）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KeptSegment {
    pub src_start_sample: usize,
    pub src_end_sample: usize,
}

/// 已解码为内部 48kHz stereo f32 的音频源缓冲
#[derive(Debug, Clone)]
pub struct DecodedAudioSource {
    pub sample_rate: u32,
    pub channels: u16,
    /// 交错布局：[L0, R0, L1, R1, ...]
    pub interleaved: Vec<f32>,
    pub kept_segments: Option<Vec<KeptSegment>>,
    /// `interleaved[0]` 对应的源素材采样帧序号（仅解码部分区间时非 0）
    pub src_offset_frames: usize,
    /// 额外的不连续源区间（预览按窗口只解码用到的若干段，如跳剪 / 调换语序后同一素材相距很远的两段）
    pub extra_spans: Vec<PcmSpan>,
}

/// 一段已解码的源区间：`interleaved[0]` 对应源采样帧 `src_offset_frames`
#[derive(Debug, Clone)]
pub struct PcmSpan {
    pub src_offset_frames: usize,
    pub interleaved: Vec<f32>,
}

impl DecodedAudioSource {
    pub fn total_frames(&self) -> usize {
        if self.channels == 0 {
            return 0;
        }
        self.interleaved.len() / (self.channels as usize)
    }

    /// 将“剪辑后逻辑采样偏移”映射回源素材真实采样位置（支持 kept_segments 跳过删词段）
    fn map_logical_sample(&self, logical_sample: f64) -> Option<f64> {
        if logical_sample < 0.0 {
            return None;
        }
        let Some(ref segs) = self.kept_segments else {
            return Some(logical_sample);
        };
        let mut cursor = logical_sample;
        for seg in segs {
            if seg.src_end_sample <= seg.src_start_sample {
                continue;
            }
            let len = (seg.src_end_sample - seg.src_start_sample) as f64;
            if cursor < len {
                return Some(seg.src_start_sample as f64 + cursor);
            }
            cursor -= len;
        }
        None
    }

    /// 线性插值采样立体声 (L, R)
    pub fn sample_stereo(&self, logical_sample: f64) -> (f32, f32) {
        let Some(src_pos) = self.map_logical_sample(logical_sample) else {
            return (0.0, 0.0);
        };
        let primary_frames = self.total_frames();
        let primary_pos = src_pos - self.src_offset_frames as f64;
        let (data, src_pos, frames) = if primary_pos >= 0.0 && primary_pos < primary_frames as f64 {
            (&self.interleaved, primary_pos, primary_frames)
        } else if let Some(span) = self.extra_spans.iter().find(|sp| {
            let rel = src_pos - sp.src_offset_frames as f64;
            let ch = self.channels.max(1) as usize;
            rel >= 0.0 && rel < (sp.interleaved.len() / ch) as f64
        }) {
            let ch = self.channels.max(1) as usize;
            (&span.interleaved, src_pos - span.src_offset_frames as f64, span.interleaved.len() / ch)
        } else {
            return (0.0, 0.0);
        };
        if frames == 0 {
            return (0.0, 0.0);
        }
        let idx0 = src_pos.floor() as usize;
        let idx1 = (idx0 + 1).min(frames - 1);
        let frac = (src_pos - idx0 as f64) as f32;
        let ch = self.channels as usize;

        let read_lr = |i: usize| -> (f32, f32) {
            if ch == 1 {
                let v = data[i];
                (v, v)
            } else {
                let base = i * ch;
                (data[base], data[base + 1])
            }
        };

        let (l0, r0) = read_lr(idx0);
        let (l1, r1) = read_lr(idx1);
        (l0 + (l1 - l0) * frac, r0 + (r1 - r0) * frac)
    }
}

/// 混音指定帧窗口 `[start_frame, start_frame + frame_count)`，返回 48kHz 交错立体声 f32 缓冲
pub fn mix_timeline_window(
    timeline: &Timeline,
    asset_audio: &HashMap<String, DecodedAudioSource>,
    start_frame: i64,
    frame_count: i64,
    spec: &AudioEngineSpec,
) -> Vec<f32> {
    let fps = timeline.fps.max(1) as f64;
    let samples_per_frame = (spec.sample_rate as f64) / fps;
    let total_out_samples = ((frame_count.max(0) as f64) * samples_per_frame).round() as usize;
    let mut out = vec![0.0_f32; total_out_samples * 2];

    if total_out_samples == 0 {
        return out;
    }

    let declick_samples = AUTO_DECLICK_SEC * spec.sample_rate as f64;
    let half_xfade = CUT_CROSSFADE_SEC * spec.sample_rate as f64 / 2.0;
    // 有转场的切点：音频交叉淡化与画面转场同长、同样以切点为中心（切点前 / 后各占多少采样）
    let mut transition_out: HashMap<&str, (f64, f64)> = HashMap::new();
    let mut transition_in: HashMap<&str, (f64, f64)> = HashMap::new();
    for t in timeline.resolved_transitions() {
        let before = (t.cut_frame - t.start_frame) as f64 * samples_per_frame;
        let after = (t.end_frame - t.cut_frame) as f64 * samples_per_frame;
        transition_out.insert(t.outgoing.id.as_str(), (before, after));
        transition_in.insert(t.incoming.id.as_str(), (before, after));
    }

    for item in &timeline.items {
        if item.disabled || (item.kind != ClipKind::Audio && item.kind != ClipKind::Video) {
            continue;
        }
        let Some(track) = timeline.tracks.get(&item.track_id) else {
            continue;
        };
        if track.muted || item.volume <= 0.0001 {
            continue;
        }
        let Some(ref asset_id) = item.source_asset_id else {
            continue;
        };
        let Some(source) = asset_audio.get(asset_id) else {
            continue;
        };

        let (edge_in, edge_out) = edge_modes(timeline, item);
        let fade_in_samples = (item.fade_in_frames.max(0) as f64) * samples_per_frame;
        let fade_out_samples = (item.fade_out_frames.max(0) as f64) * samples_per_frame;
        // 显式淡入淡出优先；否则跳剪点交叉淡化，需要越过片段边缘渲染 handle
        let tr_in = transition_in.get(item.id.as_str()).copied();
        let tr_out = transition_out.get(item.id.as_str()).copied();
        let crossfade_in = fade_in_samples <= 1.0 && (tr_in.is_some() || edge_in == EdgeMode::Crossfade);
        let crossfade_out = fade_out_samples <= 1.0 && (tr_out.is_some() || edge_out == EdgeMode::Crossfade);
        // (切点前, 切点后) 的淡化采样数：跳剪默认各半个 CUT_CROSSFADE，转场按转场时间窗
        let (in_before, in_after) = tr_in.unwrap_or((half_xfade, half_xfade));
        let (out_before, out_after) = tr_out.unwrap_or((half_xfade, half_xfade));
        let ext_in = if crossfade_in { in_before } else { 0.0 };
        let ext_out = if crossfade_out { out_after } else { 0.0 };

        let item_start_sample = (item.start_frame as f64) * samples_per_frame;
        let item_duration_samples = (item.duration_in_frames as f64) * samples_per_frame;
        let window_start_sample = (start_frame as f64) * samples_per_frame;
        let render_start = (item_start_sample - ext_in - window_start_sample).floor().max(0.0) as usize;
        let render_end = ((item_start_sample + item_duration_samples + ext_out - window_start_sample).ceil().max(0.0)
            as usize)
            .min(total_out_samples);
        if render_end <= render_start {
            continue;
        }

        let src_in_samples = (item.src_in_frame.max(0) as f64) * ((source.sample_rate as f64) / fps);
        let rate_ratio =
            item.playback_rate.max(0.05) * (source.sample_rate as f64) / (spec.sample_rate as f64);

        for out_idx in render_start..render_end {
            let local_sample = window_start_sample + out_idx as f64 - item_start_sample;
            if local_sample < -ext_in || local_sample >= item_duration_samples + ext_out {
                continue;
            }
            let dist_to_end = item_duration_samples - local_sample;

            let mut gain = item.volume;
            if fade_in_samples > 1.0 {
                if local_sample < 0.0 {
                    continue;
                }
                if local_sample < fade_in_samples {
                    gain *= (local_sample / fade_in_samples) as f32;
                }
            } else if crossfade_in {
                if local_sample < in_after {
                    gain *= equal_power((local_sample + in_before) / (in_before + in_after).max(1.0));
                }
            } else if local_sample < 0.0 {
                continue;
            } else if edge_in == EdgeMode::Fade && local_sample < declick_samples {
                gain *= (local_sample / declick_samples) as f32;
            }

            if fade_out_samples > 1.0 {
                if dist_to_end <= 0.0 {
                    continue;
                }
                if dist_to_end < fade_out_samples {
                    gain *= (dist_to_end / fade_out_samples) as f32;
                }
            } else if crossfade_out {
                if dist_to_end < out_before {
                    gain *= equal_power((dist_to_end + out_after) / (out_before + out_after).max(1.0));
                }
            } else if dist_to_end <= 0.0 {
                continue;
            } else if edge_out == EdgeMode::Fade && dist_to_end < declick_samples {
                gain *= (dist_to_end / declick_samples) as f32;
            }

            let src_sample = src_in_samples + local_sample * rate_ratio;
            let (l, r) = source.sample_stereo(src_sample);
            out[out_idx * 2] += l * gain;
            out[out_idx * 2 + 1] += r * gain;
        }
    }

    // 软削波保护
    for s in &mut out {
        if *s > 1.0 || *s < -1.0 {
            *s = s.tanh();
        }
    }
    out
}

/// 判断片段首 / 尾的处理方式：同轨紧邻片段源连续 → 不处理；紧邻但源不连续（跳剪）→ 交叉淡化；无紧邻片段 → 短淡化
fn edge_modes(timeline: &Timeline, item: &opencut_core::TimelineItem) -> (EdgeMode, EdgeMode) {
    let item_end = item.start_frame + item.duration_in_frames;
    let src_continuous = |a: &opencut_core::TimelineItem, b: &opencut_core::TimelineItem| {
        // a 紧接在 b 之前
        let a_src_end = a.src_in_frame as f64 + a.duration_in_frames as f64 * a.playback_rate;
        a.source_asset_id == b.source_asset_id
            && (a.playback_rate - b.playback_rate).abs() < 1e-6
            && (a_src_end - b.src_in_frame as f64).abs() < 1.0
    };
    let mut edge_in = EdgeMode::Fade;
    let mut edge_out = EdgeMode::Fade;
    for other in &timeline.items {
        if other.id == item.id
            || other.track_id != item.track_id
            || other.disabled
            || !matches!(other.kind, ClipKind::Audio | ClipKind::Video)
        {
            continue;
        }
        let other_end = other.start_frame + other.duration_in_frames;
        if other_end == item.start_frame {
            edge_in = if src_continuous(other, item) { EdgeMode::Continuous } else { EdgeMode::Crossfade };
        }
        if other.start_frame == item_end {
            edge_out = if src_continuous(item, other) { EdgeMode::Continuous } else { EdgeMode::Crossfade };
        }
    }
    (edge_in, edge_out)
}

/// 流式写 16-bit WAV：分窗混音时逐块追加，结束时回填 RIFF / data 长度
pub struct WavStreamWriter {
    file: std::io::BufWriter<std::fs::File>,
    data_bytes: u64,
}

impl WavStreamWriter {
    pub fn create(path: &Path, sample_rate: u32, channels: u16) -> AudioResult<Self> {
        let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
        write_wav_header(&mut file, sample_rate, channels, 0)?;
        Ok(Self { file, data_bytes: 0 })
    }

    pub fn write_samples(&mut self, interleaved_f32: &[f32]) -> AudioResult<()> {
        let mut buf = Vec::with_capacity(interleaved_f32.len() * 2);
        for &s in interleaved_f32 {
            let q = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            buf.extend_from_slice(&q.to_le_bytes());
        }
        self.file.write_all(&buf)?;
        self.data_bytes += buf.len() as u64;
        Ok(())
    }

    pub fn finish(mut self) -> AudioResult<()> {
        use std::io::{Seek, SeekFrom};
        self.file.flush()?;
        let data_bytes = self.data_bytes.min(u32::MAX as u64 - 36) as u32;
        let mut file = self.file.into_inner().map_err(|e| e.into_error())?;
        file.seek(SeekFrom::Start(4))?;
        file.write_all(&(36 + data_bytes).to_le_bytes())?;
        file.seek(SeekFrom::Start(40))?;
        file.write_all(&data_bytes.to_le_bytes())?;
        file.flush()?;
        Ok(())
    }
}

fn write_wav_header<W: Write>(w: &mut W, sample_rate: u32, channels: u16, data_bytes: u32) -> AudioResult<()> {
    let byte_rate = sample_rate * (channels as u32) * 2;
    let block_align = channels * 2;
    w.write_all(b"RIFF")?;
    w.write_all(&(36 + data_bytes).to_le_bytes())?;
    w.write_all(b"WAVE")?;
    w.write_all(b"fmt ")?;
    w.write_all(&16_u32.to_le_bytes())?;
    w.write_all(&1_u16.to_le_bytes())?; // PCM
    w.write_all(&channels.to_le_bytes())?;
    w.write_all(&sample_rate.to_le_bytes())?;
    w.write_all(&byte_rate.to_le_bytes())?;
    w.write_all(&block_align.to_le_bytes())?;
    w.write_all(&16_u16.to_le_bytes())?;
    w.write_all(b"data")?;
    w.write_all(&data_bytes.to_le_bytes())?;
    Ok(())
}

/// 将交错 f32 PCM 写成标准 16-bit WAV 文件（离线导出与校验通用）
pub fn write_wav_i16(
    path: &Path,
    interleaved_f32: &[f32],
    sample_rate: u32,
    channels: u16,
) -> AudioResult<()> {
    let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
    write_wav_header(&mut file, sample_rate, channels, (interleaved_f32.len() * 2) as u32)?;
    let mut buf = Vec::with_capacity(interleaved_f32.len() * 2);
    for &s in interleaved_f32 {
        let q = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        buf.extend_from_slice(&q.to_le_bytes());
    }
    file.write_all(&buf)?;
    file.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencut_core::{ClipFilters, ClipTransform, TimelineItem};

    #[test]
    fn audio_mix_handles_fade_mute_and_kept_segments() {
        let mut tl = Timeline::new_default("tl_1", "主轴");
        tl.fps = 30;
        tl.items.push(TimelineItem {
            id: "a1".into(),
            kind: ClipKind::Audio,
            track_id: "A1".into(),
            start_frame: 0,
            duration_in_frames: 30,
            src_in_frame: 0,
            playback_rate: 1.0,
            source_asset_id: Some("asset_a".into()),
            text: None,
            transform: ClipTransform::default(),
            filters: ClipFilters::default(),
            volume: 0.5,
            fade_in_frames: 15,
            fade_out_frames: 0,
            disabled: false,
            label: None,
        });

        // 源音频前半秒为 0.2，后半秒为 0.8；通过 kept_segments 跳过前半秒直接读 0.8
        let mut pcm = vec![0.2_f32; 48_000]; // 0.5s stereo = 48_000 floats
        pcm.extend(vec![0.8_f32; 48_000]);
        let mut map = HashMap::new();
        map.insert(
            "asset_a".to_string(),
            DecodedAudioSource {
                sample_rate: 48_000,
                channels: 2,
                interleaved: pcm,
                src_offset_frames: 0,
                extra_spans: Vec::new(),
                kept_segments: Some(vec![KeptSegment {
                    src_start_sample: 24_000,
                    src_end_sample: 48_000,
                }]),
            },
        );

        let mixed = mix_timeline_window(&tl, &map, 0, 15, &AudioEngineSpec::default());
        assert_eq!(mixed.len(), 24_000 * 2);
        // 第 0 个采样因淡入应接近 0，末尾接近 0.8 * 0.5 = 0.4
        assert!(mixed[0].abs() < 0.01);
        assert!((mixed[mixed.len() - 2] - 0.4).abs() < 0.02);

        // 静音 A1 后输出全 0
        tl.tracks.get_mut("A1").unwrap().muted = true;
        let muted = mix_timeline_window(&tl, &map, 0, 15, &AudioEngineSpec::default());
        assert!(muted.iter().all(|&s| s == 0.0));
    }

    fn clip(id: &str, start: i64, dur: i64, src_in: i64) -> TimelineItem {
        TimelineItem {
            id: id.into(),
            kind: ClipKind::Audio,
            track_id: "A1".into(),
            start_frame: start,
            duration_in_frames: dur,
            src_in_frame: src_in,
            playback_rate: 1.0,
            source_asset_id: Some("asset_a".into()),
            text: None,
            transform: ClipTransform::default(),
            filters: ClipFilters::default(),
            volume: 1.0,
            fade_in_frames: 0,
            fade_out_frames: 0,
            disabled: false,
            label: None,
        }
    }

    #[test]
    fn jump_cuts_crossfade_and_in_place_splits_stay_flat() {
        let mut map = HashMap::new();
        map.insert(
            "asset_a".to_string(),
            DecodedAudioSource {
                sample_rate: 48_000,
                channels: 2,
                interleaved: vec![0.5_f32; 48_000 * 2 * 4],
                kept_segments: None,
                src_offset_frames: 0,
                extra_spans: Vec::new(),
            },
        );
        let spec = AudioEngineSpec::default();

        // 跳剪：a 播源 0-30 帧，b 播源 60-90 帧 → 切点等功率交叉淡化（无凹陷、无突变）
        let mut tl = Timeline::new_default("tl_1", "主轴");
        tl.fps = 30;
        tl.items.push(clip("a", 0, 30, 0));
        tl.items.push(clip("b", 30, 30, 60));
        let out = mix_timeline_window(&tl, &map, 0, 60, &spec);
        let at_cut = 48_000; // 第 1 秒处（立体声样本索引 = 帧 * 2）
        assert!(out[at_cut * 2] > 0.45, "交叉淡化不应在切点处凹陷: {}", out[at_cut * 2]);
        let max_step = (at_cut - 600..at_cut + 600)
            .map(|i| (out[(i + 1) * 2] - out[i * 2]).abs())
            .fold(0.0_f32, f32::max);
        assert!(max_step < 0.01, "切点附近相邻采样不应突变: {max_step}");
        assert!((out[(at_cut + 1000) * 2] - 0.5).abs() < 1e-3, "交叉淡化只影响 ±7.5ms");
        assert!((out[(at_cut - 1000) * 2] - 0.5).abs() < 1e-3);
        // 时间轴末尾（无相邻片段）仍短淡出到接近 0
        let last = 60 * 1600 - 1;
        assert!(out[last * 2].abs() < 0.05, "无相邻片段的结尾应淡出");

        // 原地切分：b 源接续 a → 切点不应凹陷
        let mut tl2 = Timeline::new_default("tl_2", "主轴");
        tl2.fps = 30;
        tl2.items.push(clip("a", 0, 30, 0));
        tl2.items.push(clip("b", 30, 30, 30));
        let out2 = mix_timeline_window(&tl2, &map, 0, 60, &spec);
        assert!((out2[at_cut * 2] - 0.5).abs() < 1e-3);
        assert!((out2[(at_cut - 1) * 2] - 0.5).abs() < 1e-3);

        // 部分区间解码：偏移后读到的采样一致
        let mut map3 = HashMap::new();
        map3.insert(
            "asset_a".to_string(),
            DecodedAudioSource {
                sample_rate: 48_000,
                channels: 2,
                interleaved: vec![0.25_f32; 48_000 * 2],
                kept_segments: None,
                src_offset_frames: 96_000,
                extra_spans: Vec::new(),
            },
        );
        let mut tl3 = Timeline::new_default("tl_3", "主轴");
        tl3.fps = 30;
        tl3.items.push(clip("a", 0, 30, 60)); // 源从第 2 秒开始
        let out3 = mix_timeline_window(&tl3, &map3, 0, 30, &spec);
        assert!((out3[24_000 * 2] - 0.25).abs() < 1e-3);
    }

    #[test]
    fn transition_cut_uses_transition_length_crossfade() {
        let mut map = HashMap::new();
        map.insert(
            "asset_a".to_string(),
            DecodedAudioSource {
                sample_rate: 48_000,
                channels: 2,
                interleaved: vec![0.5_f32; 48_000 * 2 * 4],
                kept_segments: None,
                src_offset_frames: 0,
                extra_spans: Vec::new(),
            },
        );
        let mut tl = Timeline::new_default("tl_t", "主轴");
        tl.fps = 30;
        tl.items.push(clip("a", 0, 30, 0));
        tl.items.push(clip("b", 30, 30, 60));
        tl.transitions.push(opencut_core::TransitionItem {
            id: "t".into(),
            r#type: "crossfade".into(),
            duration_in_frames: 20,
            outgoing_item_id: "a".into(),
            incoming_item_id: "b".into(),
            track_id: "A1".into(),
            enabled: true,
        });
        let out = mix_timeline_window(&tl, &map, 0, 60, &AudioEngineSpec::default());
        // 切点前 5 帧：旧段增益 sin(0.75·π/2)≈0.924，新段 sin(0.25·π/2)≈0.383 → 0.5×1.307≈0.653
        let s = (25 * 1600) * 2;
        assert!((out[s] - 0.653).abs() < 0.01, "转场时间窗内应为长交叉淡化: {}", out[s]);
        // 时间窗外（切点前 12 帧）不受影响
        assert!((out[(18 * 1600) * 2] - 0.5).abs() < 1e-3);
    }
}
