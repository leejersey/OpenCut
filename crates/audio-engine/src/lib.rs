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

pub const INTERNAL_SAMPLE_RATE: u32 = 48_000;
pub const INTERNAL_CHANNELS: u16 = 2;
/// 剪辑切点自动去爆音微淡化时长（秒）：片段首尾无显式淡入淡出、且与相邻片段源不连续时生效
pub const AUTO_DECLICK_SEC: f64 = 0.004;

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
        let src_pos = src_pos - self.src_offset_frames as f64;
        let frames = self.total_frames();
        if frames == 0 || src_pos < 0.0 || src_pos >= frames as f64 {
            return (0.0, 0.0);
        }
        let idx0 = src_pos.floor() as usize;
        let idx1 = (idx0 + 1).min(frames - 1);
        let frac = (src_pos - idx0 as f64) as f32;
        let ch = self.channels as usize;

        let read_lr = |i: usize| -> (f32, f32) {
            if ch == 1 {
                let v = self.interleaved[i];
                (v, v)
            } else {
                let base = i * ch;
                (self.interleaved[base], self.interleaved[base + 1])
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

    let window_end_frame = start_frame + frame_count;
    let declick_samples = AUTO_DECLICK_SEC * spec.sample_rate as f64;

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

        let item_end = item.start_frame + item.duration_in_frames;
        let overlap_start = start_frame.max(item.start_frame);
        let overlap_end = window_end_frame.min(item_end);
        if overlap_end <= overlap_start {
            continue;
        }

        let out_start_sample = (((overlap_start - start_frame) as f64) * samples_per_frame).floor() as usize;
        let out_end_sample = ((((overlap_end - start_frame) as f64) * samples_per_frame).ceil() as usize)
            .min(total_out_samples);

        let item_duration_samples = (item.duration_in_frames as f64) * samples_per_frame;
        let fade_in_samples = (item.fade_in_frames.max(0) as f64) * samples_per_frame;
        let fade_out_samples = (item.fade_out_frames.max(0) as f64) * samples_per_frame;
        let src_in_samples = (item.src_in_frame.max(0) as f64) * ((source.sample_rate as f64) / fps);
        let rate_ratio =
            item.playback_rate.max(0.05) * (source.sample_rate as f64) / (spec.sample_rate as f64);
        let (declick_in, declick_out) = declick_edges(timeline, item);

        for out_idx in out_start_sample..out_end_sample {
            let timeline_sample = (start_frame as f64) * samples_per_frame + out_idx as f64;
            let local_sample = timeline_sample - (item.start_frame as f64) * samples_per_frame;
            if local_sample < 0.0 || local_sample >= item_duration_samples {
                continue;
            }

            let mut gain = item.volume;
            if fade_in_samples > 1.0 && local_sample < fade_in_samples {
                gain *= (local_sample / fade_in_samples) as f32;
            } else if declick_in && local_sample < declick_samples {
                gain *= (local_sample / declick_samples) as f32;
            }
            let dist_to_end = item_duration_samples - local_sample;
            if fade_out_samples > 1.0 && dist_to_end < fade_out_samples {
                gain *= (dist_to_end / fade_out_samples) as f32;
            } else if declick_out && dist_to_end < declick_samples {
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

/// 判断片段首/尾是否需要自动去爆音：与同轨相邻片段在时间轴和源素材上都连续（原地切分）时不淡化，避免产生音量凹陷
fn declick_edges(timeline: &Timeline, item: &opencut_core::TimelineItem) -> (bool, bool) {
    let item_end = item.start_frame + item.duration_in_frames;
    let src_continuous = |a: &opencut_core::TimelineItem, b: &opencut_core::TimelineItem| {
        // a 紧接在 b 之前
        let a_src_end = a.src_in_frame as f64 + a.duration_in_frames as f64 * a.playback_rate;
        a.source_asset_id == b.source_asset_id
            && (a.playback_rate - b.playback_rate).abs() < 1e-6
            && (a_src_end - b.src_in_frame as f64).abs() < 1.0
    };
    let mut declick_in = true;
    let mut declick_out = true;
    for other in &timeline.items {
        if other.id == item.id || other.track_id != item.track_id || other.disabled {
            continue;
        }
        let other_end = other.start_frame + other.duration_in_frames;
        if other_end == item.start_frame && src_continuous(other, item) {
            declick_in = false;
        }
        if other.start_frame == item_end && src_continuous(item, other) {
            declick_out = false;
        }
    }
    (declick_in, declick_out)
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
    fn cut_points_get_declick_but_in_place_splits_stay_flat() {
        let mut map = HashMap::new();
        map.insert(
            "asset_a".to_string(),
            DecodedAudioSource {
                sample_rate: 48_000,
                channels: 2,
                interleaved: vec![0.5_f32; 48_000 * 2 * 4],
                kept_segments: None,
                src_offset_frames: 0,
            },
        );
        let spec = AudioEngineSpec::default();

        // 跳剪：a 播源 0-30 帧，b 播源 60-90 帧 → 切点两侧应有微淡化
        let mut tl = Timeline::new_default("tl_1", "主轴");
        tl.fps = 30;
        tl.items.push(clip("a", 0, 30, 0));
        tl.items.push(clip("b", 30, 30, 60));
        let out = mix_timeline_window(&tl, &map, 0, 60, &spec);
        let at_cut = 48_000; // 第 1 秒处（立体声样本索引 = 帧 * 2）
        assert!(out[at_cut * 2].abs() < 0.05, "切点处应被淡到接近 0");
        assert!((out[(at_cut + 1000) * 2] - 0.5).abs() < 1e-3, "淡化只影响几毫秒");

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
            },
        );
        let mut tl3 = Timeline::new_default("tl_3", "主轴");
        tl3.fps = 30;
        tl3.items.push(clip("a", 0, 30, 60)); // 源从第 2 秒开始
        let out3 = mix_timeline_window(&tl3, &map3, 0, 30, &spec);
        assert!((out3[24_000 * 2] - 0.25).abs() < 1e-3);
    }
}
