//! 独立帧级音频混音引擎（内部统一 48kHz / f32 / Stereo）
//!
//! 预览播放与离线导出共用同一混音图，支持：
//! - 多轨混音与轨道静音（muted）
//! - Clip 音量、淡入淡出包络（fadeInFrames / fadeOutFrames）
//! - `srcInFrame` 与 `playbackRate` 线性插值重采样
//! - 口播非破坏性剪辑的 `KeptSegment` 连续切片重映射
//! - 标准 PCM16 WAV 落盘输出

use opencut_core::Timeline;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use thiserror::Error;

pub mod preview;
pub mod stretch;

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
    /// 源上基本连续、但接缝处采样不完全相同（变速片段原地切分）：等增益交叉淡化，音量保持平直
    SmoothJoin,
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

/// 自动闪避：人声检测门限（10ms 块 RMS，dBFS）
const DUCK_THRESHOLD_DB: f32 = -40.0;
/// 人声出现前提前开始压低的时长（前瞻）
const DUCK_ATTACK_SEC: f64 = 0.15;
/// 人声停下后保持压低的时长（避免字与字之间忽高忽低）
const DUCK_HOLD_SEC: f64 = 0.25;
/// 保持结束后恢复原音量的时长
const DUCK_RELEASE_SEC: f64 = 0.5;
const DUCK_BLOCK_SAMPLES: usize = 480;

/// 闪避需要的侧链前后余量（帧）：窗口外的人声也会影响窗口内的增益
pub fn ducking_margin_frames(fps: u32) -> (i64, i64) {
    let fps = fps.max(1) as f64;
    (
        ((DUCK_HOLD_SEC + DUCK_RELEASE_SEC) * fps).ceil() as i64 + 1,
        (DUCK_ATTACK_SEC * fps).ceil() as i64 + 1,
    )
}

/// 混音指定帧窗口 `[start_frame, start_frame + frame_count)`，返回 48kHz 交错立体声 f32 缓冲。
/// 开启「闪避」的轨道（背景音乐）在其他轨道有人声时按轨道设置压低。
pub fn mix_timeline_window(
    timeline: &Timeline,
    asset_audio: &HashMap<String, DecodedAudioSource>,
    start_frame: i64,
    frame_count: i64,
    spec: &AudioEngineSpec,
) -> Vec<f32> {
    // 限幅要看到窗口前后一小段声音，才能保证分窗与整段结果一致
    let margin = limiter_margin_frames(timeline.fps);
    let spf = spec.sample_rate as f64 / timeline.fps.max(1) as f64;
    let origin = |f: i64| (f as f64 * spf).round() as i64;
    let mixed = mix_timeline_window_raw(timeline, asset_audio, start_frame - margin, frame_count + margin * 2, spec);
    let skip = (origin(start_frame) - origin(start_frame - margin)) as usize;
    let total = (frame_count.max(0) as f64 * spf).round() as usize;
    let mut out = limit_peaks(&mixed, spec.sample_rate);
    out.drain(..(skip * 2).min(out.len()));
    out.resize(total * 2, 0.0);
    out
}

/// 限幅器：峰值前后保持压低的时长。10ms 覆盖 50Hz 以上的半个周期，低音不会被逐周期地忽大忽小
const LIMIT_HOLD_SEC: f64 = 0.010;
/// 增益平滑的半宽（必须不大于保持时长，才能保证峰值处已压到位）
const LIMIT_SMOOTH_SEC: f64 = 0.005;

/// 限幅需要的窗口前后余量（帧）
pub fn limiter_margin_frames(fps: u32) -> i64 {
    ((LIMIT_HOLD_SEC + LIMIT_SMOOTH_SEC) * fps.max(1) as f64).ceil() as i64
}

/// 前瞻限幅：超过 0 dBFS 的地方提前平滑压低音量，不改变波形形状（没有超限的声音原样返回）。
/// 增益只取决于前后固定范围内的采样（无状态），左右声道用同一增益以保持声像。
fn limit_peaks(input: &[f32], sample_rate: u32) -> Vec<f32> {
    if input.iter().all(|s| s.abs() <= 1.0) {
        return input.to_vec();
    }
    let n = input.len() / 2;
    let hold = (LIMIT_HOLD_SEC * sample_rate as f64) as usize;
    let half = (LIMIT_SMOOTH_SEC * sample_rate as f64 / 2.0) as usize;
    // 1) 每个采样需要的压低量（1 - 增益），取前后 hold 范围内的最大值（单调队列）
    let need = |i: usize| (1.0 - 1.0 / (input[i * 2].abs().max(input[i * 2 + 1].abs()) as f64).max(1.0)).max(0.0);
    let mut queue: std::collections::VecDeque<(usize, f64)> = std::collections::VecDeque::new();
    let mut cut = vec![0.0_f64; n];
    let mut next = 0;
    for (i, c) in cut.iter_mut().enumerate() {
        while next < n && next <= i + hold {
            let v = need(next);
            while queue.back().is_some_and(|b| b.1 <= v) {
                queue.pop_back();
            }
            queue.push_back((next, v));
            next += 1;
        }
        while queue.front().is_some_and(|f| f.0 + hold < i) {
            queue.pop_front();
        }
        *c = queue.front().map_or(0.0, |f| f.1);
    }
    // 2) 两次滑动平均（合起来是三角窗）：增益变化连续、没有折角
    for _ in 0..2 {
        let mut sums = Vec::with_capacity(n + 1);
        sums.push(0.0_f64);
        for v in &cut {
            sums.push(sums[sums.len() - 1] + v);
        }
        let width = (half * 2 + 1) as f64;
        for (i, c) in cut.iter_mut().enumerate() {
            *c = (sums[(i + half + 1).min(n)] - sums[i.saturating_sub(half)]) / width;
        }
    }
    input
        .iter()
        .enumerate()
        .map(|(i, s)| (*s as f64 * (1.0 - cut[i / 2])).clamp(-1.0, 1.0) as f32)
        .collect()
}

/// 同 `mix_timeline_window`，但不做限幅：用于测量混音是否超过 0 dBFS（爆音检测）
pub fn mix_timeline_window_raw(
    timeline: &Timeline,
    asset_audio: &HashMap<String, DecodedAudioSource>,
    start_frame: i64,
    frame_count: i64,
    spec: &AudioEngineSpec,
) -> Vec<f32> {
    let ducked: Vec<(&str, f32)> = timeline
        .tracks
        .iter()
        .filter(|(_, t)| t.ducking && !t.muted)
        .map(|(id, t)| (id.as_str(), 10f32.powf(t.ducking_db.min(0.0) / 20.0)))
        .collect();
    let is_ducked = |item: &opencut_core::TimelineItem| ducked.iter().any(|(id, _)| *id == item.track_id);

    let out = if ducked.is_empty() {
        mix_items(timeline, asset_audio, start_frame, frame_count, spec, |_| true)
    } else {
        // 侧链：非闪避轨道（人声）在含前后余量的范围内混音，用于检测人声并给闪避轨计算增益
        let fps = timeline.fps.max(1) as f64;
        let spf = spec.sample_rate as f64 / fps;
        let (back, ahead) = ducking_margin_frames(timeline.fps);
        let side_start = start_frame - back;
        let side = mix_items(timeline, asset_audio, side_start, frame_count + back + ahead, spec, |i| !is_ducked(i));
        let side_origin = (side_start as f64 * spf).round() as i64;
        let window_origin = (start_frame as f64 * spf).round() as i64;
        let total = ((frame_count.max(0) as f64) * spf).round() as usize;
        let skip = (window_origin - side_origin).max(0) as usize;
        let mut out: Vec<f32> = side[skip * 2..(skip + total) * 2].to_vec();
        let activity = duck_activity(&side, side_origin);
        for (track_id, duck_gain) in &ducked {
            let music = mix_items(timeline, asset_audio, start_frame, frame_count, spec, |i| i.track_id == *track_id);
            for n in 0..total {
                let g = duck_gain_at(&activity, window_origin + n as i64, *duck_gain, spec.sample_rate);
                out[n * 2] += music[n * 2] * g;
                out[n * 2 + 1] += music[n * 2 + 1] * g;
            }
        }
        out
    };
    out
}

/// 侧链人声检测：按绝对样本网格（与窗口位置无关）切 10ms 块，返回 (首块序号, 每块是否有人声)
fn duck_activity(side: &[f32], side_origin: i64) -> (i64, Vec<bool>) {
    let frames = side.len() / 2;
    let first_block = side_origin.div_euclid(DUCK_BLOCK_SAMPLES as i64) + 1;
    let mut flags = Vec::new();
    let mut b = first_block;
    loop {
        let s0 = b * DUCK_BLOCK_SAMPLES as i64 - side_origin;
        let s1 = s0 + DUCK_BLOCK_SAMPLES as i64;
        if s1 as usize > frames {
            break;
        }
        let seg = &side[s0 as usize * 2..s1 as usize * 2];
        let rms = (seg.iter().map(|x| x * x).sum::<f32>() / seg.len().max(1) as f32).sqrt();
        flags.push(20.0 * rms.max(1e-9).log10() > DUCK_THRESHOLD_DB);
        b += 1;
    }
    (first_block, flags)
}

/// 某绝对样本处闪避轨的增益：只取决于离最近人声块的距离（无状态，分窗与整段结果一致）
fn duck_gain_at(activity: &(i64, Vec<bool>), abs_sample: i64, duck_gain: f32, sample_rate: u32) -> f32 {
    let (first_block, flags) = activity;
    let block_sec = DUCK_BLOCK_SAMPLES as f64 / sample_rate as f64;
    let attack = (DUCK_ATTACK_SEC / block_sec).ceil() as i64;
    let hold = (DUCK_HOLD_SEC / block_sec).ceil() as i64;
    let release = (DUCK_RELEASE_SEC / block_sec).ceil() as i64;
    let pos = abs_sample as f64 / DUCK_BLOCK_SAMPLES as f64 - 0.5;
    let amount_at = |b: i64| -> f64 {
        let idx = |k: i64| -> bool {
            let i = k - first_block;
            i >= 0 && (i as usize) < flags.len() && flags[i as usize]
        };
        if idx(b) {
            return 1.0;
        }
        let mut amount: f64 = 0.0;
        // 之前的人声：保持后线性恢复
        for d in 1..=(hold + release) {
            if idx(b - d) {
                amount = amount.max(if d <= hold { 1.0 } else { 1.0 - (d - hold) as f64 / release as f64 });
                break;
            }
        }
        // 之后的人声：提前线性压低
        for d in 1..=attack {
            if idx(b + d) {
                amount = amount.max(1.0 - d as f64 / (attack + 1) as f64);
                break;
            }
        }
        amount
    };
    let b0 = pos.floor() as i64;
    let frac = pos - b0 as f64;
    let amount = amount_at(b0) * (1.0 - frac) + amount_at(b0 + 1) * frac;
    (1.0 - amount * (1.0 - duck_gain as f64)) as f32
}

/// 混入 `include` 选中的片段（不做削波），返回窗口内的交错立体声缓冲
fn mix_items<F>(
    timeline: &Timeline,
    asset_audio: &HashMap<String, DecodedAudioSource>,
    start_frame: i64,
    frame_count: i64,
    spec: &AudioEngineSpec,
    include: F,
) -> Vec<f32>
where
    F: Fn(&opencut_core::TimelineItem) -> bool,
{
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
        if !item.emits_audio() || !include(item) {
            continue;
        }
        let Some(track) = timeline.tracks.get(&item.track_id) else {
            continue;
        };
        // 音量包络（有音量关键帧时逐采样求值）
        let envelope = opencut_core::VolumeEnvelope::new(item);
        if track.muted || envelope.max() <= 0.0001 {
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
        let overlaps = |e: EdgeMode| matches!(e, EdgeMode::Crossfade | EdgeMode::SmoothJoin);
        let crossfade_in = fade_in_samples <= 1.0 && (tr_in.is_some() || overlaps(edge_in));
        let crossfade_out = fade_out_samples <= 1.0 && (tr_out.is_some() || overlaps(edge_out));
        // 两侧是同一段声音时用等增益（等功率会在切点处鼓起 3 dB）
        let curve = |smooth: bool, x: f64| if smooth { x.clamp(0.0, 1.0) as f32 } else { equal_power(x) };
        let smooth_in = tr_in.is_none() && edge_in == EdgeMode::SmoothJoin;
        let smooth_out = tr_out.is_none() && edge_out == EdgeMode::SmoothJoin;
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

        // 变速不变调：倍速明显偏离 1 时用 WSOLA 取样，否则直接线性插值
        // 速度曲线：输出采样 → 源采样的映射（匀速时即 local × rate_ratio）
        let speed = opencut_core::SpeedMap::new(item);
        let src_samples_per_frame = source.sample_rate as f64 / fps;
        let map_src = |local_sample: f64| -> f64 {
            if speed.is_variable() {
                speed.src_offset(local_sample / samples_per_frame) * src_samples_per_frame
            } else {
                local_sample * rate_ratio
            }
        };
        let mut stretcher = (item.preserve_pitch && ((item.playback_rate - 1.0).abs() > 0.01 || speed.is_variable())).then(|| {
            stretch::Stretcher::with_map(
                source,
                src_in_samples,
                Box::new(map_src),
                source.sample_rate as f64 / spec.sample_rate as f64,
            )
        });
        for out_idx in render_start..render_end {
            let local_sample = window_start_sample + out_idx as f64 - item_start_sample;
            if local_sample < -ext_in || local_sample >= item_duration_samples + ext_out {
                continue;
            }
            let dist_to_end = item_duration_samples - local_sample;

            let mut gain = if envelope.is_animated() {
                envelope.at((local_sample / samples_per_frame) as f32)
            } else {
                item.volume
            };
            if fade_in_samples > 1.0 {
                if local_sample < 0.0 {
                    continue;
                }
                if local_sample < fade_in_samples {
                    gain *= (local_sample / fade_in_samples) as f32;
                }
            } else if crossfade_in {
                if local_sample < in_after {
                    gain *= curve(smooth_in, (local_sample + in_before) / (in_before + in_after).max(1.0));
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
                    gain *= curve(smooth_out, (dist_to_end + out_after) / (out_before + out_after).max(1.0));
                }
            } else if dist_to_end <= 0.0 {
                continue;
            } else if edge_out == EdgeMode::Fade && dist_to_end < declick_samples {
                gain *= (dist_to_end / declick_samples) as f32;
            }

            let (l, r) = match stretcher.as_mut() {
                Some(st) => st.sample(local_sample),
                None => source.sample_stereo(src_in_samples + map_src(local_sample)),
            };
            out[out_idx * 2] += l * gain;
            out[out_idx * 2 + 1] += r * gain;
        }
    }

    out
}

/// 判断片段首 / 尾的处理方式：同轨紧邻片段源连续 → 不处理；紧邻但源不连续（跳剪）→ 交叉淡化；无紧邻片段 → 短淡化
fn edge_modes(timeline: &Timeline, item: &opencut_core::TimelineItem) -> (EdgeMode, EdgeMode) {
    let item_end = item.start_frame + item.duration_in_frames;
    // a 紧接在 b 之前
    let join = |a: &opencut_core::TimelineItem, b: &opencut_core::TimelineItem| {
        let (sa, sb) = (opencut_core::SpeedMap::new(a), opencut_core::SpeedMap::new(b));
        let n = a.duration_in_frames as f64;
        let gap = (a.src_in_frame as f64 + sa.src_offset(n) - b.src_in_frame as f64).abs();
        // 接缝两侧的瞬时速度
        let (va, vb) = (sa.src_offset(n) - sa.src_offset(n - 1.0), sb.src_offset(1.0));
        let variable = sa.is_variable() || sb.is_variable();
        let same_speed = if variable { (va - vb).abs() < 0.15 * va.max(vb) } else { (va - vb).abs() < 1e-6 };
        if a.source_asset_id != b.source_asset_id || !same_speed || gap >= 1.0 {
            EdgeMode::Crossfade
        } else if !variable && gap < 1e-6 && (a.playback_rate - 1.0).abs() < 1e-6 {
            EdgeMode::Continuous
        } else {
            EdgeMode::SmoothJoin
        }
    };
    let mut edge_in = EdgeMode::Fade;
    let mut edge_out = EdgeMode::Fade;
    for other in &timeline.items {
        if other.id == item.id
            || other.track_id != item.track_id
            || !other.emits_audio()
        {
            continue;
        }
        let other_end = other.start_frame + other.duration_in_frames;
        if other_end == item.start_frame {
            edge_in = join(other, item);
        }
        if other.start_frame == item_end {
            edge_out = join(item, other);
        }
    }
    (edge_in, edge_out)
}

/// 同一素材两段所需区间相距小于该秒数时合并读取
const SPAN_MERGE_GAP_SEC: f64 = 2.0;
/// 每段读取前后各留的余量（秒），覆盖线性插值与取整误差
const SPAN_MARGIN_SEC: f64 = 0.05;
/// 变速不变调按约 0.5 秒一组对齐波形，窗口两侧要多读一组才能与整段混音一致
const STRETCH_MARGIN_SEC: f64 = 0.6;

/// 混音 `[start_frame, start_frame + frame_count)` 时每个素材需要的源区间（秒，已合并、按时间排序）
pub fn window_source_ranges(tl: &Timeline, start_frame: i64, frame_count: i64) -> HashMap<String, Vec<(f64, f64)>> {
    let fps = tl.fps.max(1) as f64;
    let transition_frames = tl
        .resolved_transitions()
        .iter()
        .map(|t| (t.cut_frame - t.start_frame).max(t.end_frame - t.cut_frame))
        .max()
        .unwrap_or(0);
    // 闪避的侧链要看到窗口前后的人声
    let ducking_frames = if tl.tracks.values().any(|t| t.ducking) {
        let (back, ahead) = ducking_margin_frames(tl.fps);
        back.max(ahead)
    } else {
        0
    };
    let handle_frames = 1 + transition_frames.max(ducking_frames) + limiter_margin_frames(tl.fps);

    let mut needed: HashMap<String, Vec<(f64, f64)>> = HashMap::new();
    for item in &tl.items {
        if !item.emits_audio()
            || tl.tracks.get(&item.track_id).is_none_or(|t| t.muted)
            || opencut_core::VolumeEnvelope::new(item).max() <= 0.0001
        {
            continue;
        }
        let Some(asset_id) = item.source_asset_id.clone() else {
            continue;
        };
        // 窗口与片段都向外多看几帧：紧邻窗口的片段会把淡化 handle 渲染进本窗口，限幅与闪避也要看到窗口外的声音
        let item_end = item.start_frame + item.duration_in_frames;
        let ov_start = (start_frame - handle_frames).max(item.start_frame - handle_frames);
        let ov_end = (start_frame + frame_count + handle_frames).min(item_end + handle_frames);
        if ov_end <= ov_start {
            continue;
        }
        let speed = opencut_core::SpeedMap::new(item);
        let stretched = item.preserve_pitch && ((item.playback_rate - 1.0).abs() > 0.01 || speed.is_variable());
        let extra = if stretched { STRETCH_MARGIN_SEC } else { 0.0 };
        let src = |f: f64| (item.src_in_frame as f64 + speed.src_offset(f - item.start_frame as f64)) / fps;
        let from = (src(ov_start as f64 - extra * fps) - SPAN_MARGIN_SEC).max(0.0);
        let to = src(ov_end as f64 + extra * fps) + SPAN_MARGIN_SEC;
        if to > from {
            needed.entry(asset_id).or_default().push((from, to));
        }
    }
    for ranges in needed.values_mut() {
        ranges.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut merged: Vec<(f64, f64)> = Vec::new();
        for &(s, e) in ranges.iter() {
            match merged.last_mut() {
                Some(last) if s <= last.1 + SPAN_MERGE_GAP_SEC => last.1 = last.1.max(e),
                _ => merged.push((s, e)),
            }
        }
        *ranges = merged;
    }
    needed
}

/// 把若干段已解码的源区间组成混音用的音频源；没有任何区间时返回 None
pub fn source_from_spans(mut spans: Vec<PcmSpan>) -> Option<DecodedAudioSource> {
    if spans.is_empty() {
        return None;
    }
    let first = spans.remove(0);
    Some(DecodedAudioSource {
        sample_rate: INTERNAL_SAMPLE_RATE,
        channels: INTERNAL_CHANNELS,
        interleaved: first.interleaved,
        kept_segments: None,
        src_offset_frames: first.src_offset_frames,
        extra_spans: spans,
    })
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
    use opencut_core::{ClipFilters, ClipKind, ClipTransform, TimelineItem};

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
            link_group: None,
            audio_detached: false,
            preserve_pitch: true,
            reversed_from: None,
            caption_source: None,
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

    #[test]
    fn volume_keyframes_shape_the_gain_even_when_static_volume_is_zero() {
        let mut tl = Timeline::new_default("tl_v", "音量");
        tl.fps = 30;
        let mut c = clip("v", 0, 60, 0);
        c.volume = 0.0; // 静态音量为 0，但关键帧从 0 渐强到 1：不能被当成静音跳过
        c.transform.keyframes = vec![
            opencut_core::TransformKeyframe { frame: 0, prop: "volume".into(), value: 0.0, easing: "linear".into() },
            opencut_core::TransformKeyframe { frame: 30, prop: "volume".into(), value: 1.0, easing: "linear".into() },
        ];
        tl.items.push(c);
        let mut map = HashMap::new();
        map.insert(
            "asset_a".to_string(),
            DecodedAudioSource {
                sample_rate: 48_000,
                channels: 2,
                interleaved: vec![0.5_f32; 48_000 * 2 * 2],
                src_offset_frames: 0,
                extra_spans: Vec::new(),
                kept_segments: None,
            },
        );
        let mixed = mix_timeline_window(&tl, &map, 0, 60, &AudioEngineSpec::default());
        let at = |frame: usize| mixed[frame * 1600 * 2];
        assert!(at(1).abs() < 0.05, "开头接近静音: {}", at(1));
        assert!((at(15) - 0.25).abs() < 0.03, "第 15 帧约 0.5 × 0.5: {}", at(15));
        assert!((at(45) - 0.5).abs() < 0.03, "关键帧之后保持 1.0: {}", at(45));
    }

    #[test]
    fn speed_change_keeps_pitch_unless_pitch_shift_is_requested() {
        let n = 48_000 * 6;
        let pcm: Vec<f32> = (0..n)
            .flat_map(|i| {
                let v = (2.0 * std::f64::consts::PI * 200.0 * i as f64 / 48_000.0).sin() as f32 * 0.5;
                [v, v]
            })
            .collect();
        let mut map = HashMap::new();
        map.insert(
            "asset_a".to_string(),
            DecodedAudioSource { sample_rate: 48_000, channels: 2, interleaved: pcm, src_offset_frames: 0, extra_spans: Vec::new(), kept_segments: None },
        );
        let freq = |preserve: bool| {
            let mut tl = Timeline::new_default("tl_s", "变速");
            tl.fps = 30;
            let mut c = clip("s", 0, 60, 0);
            c.playback_rate = 2.0;
            c.preserve_pitch = preserve;
            tl.items.push(c);
            let mixed = mix_timeline_window(&tl, &map, 0, 60, &AudioEngineSpec::default());
            let left: Vec<f32> = mixed.iter().step_by(2).copied().collect();
            let body = &left[4_800..left.len() - 4_800];
            body.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as f64 / (body.len() as f64 / 48_000.0)
        };
        let kept = freq(true);
        let shifted = freq(false);

        // 速度曲线（1 → 2 倍渐变）：保持音调时频率始终 ≈ 200Hz，且读到的源比匀速 1 倍更远
        let mut tl = Timeline::new_default("tl_c", "曲线");
        tl.fps = 30;
        let mut c = clip("ramp", 0, 60, 0);
        c.transform.keyframes = vec![
            opencut_core::TransformKeyframe { frame: 0, prop: "speed".into(), value: 1.0, easing: "linear".into() },
            opencut_core::TransformKeyframe { frame: 60, prop: "speed".into(), value: 2.0, easing: "linear".into() },
        ];
        tl.items.push(c);
        let mixed = mix_timeline_window(&tl, &map, 0, 60, &AudioEngineSpec::default());
        let left: Vec<f32> = mixed.iter().step_by(2).copied().collect();
        let tail = &left[60_000..92_000];
        let f = tail.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as f64 / (tail.len() as f64 / 48_000.0);
        assert!((f - 200.0).abs() < 10.0, "曲线变速仍保持音调: {f}Hz");
        assert!((kept - 200.0).abs() < 8.0, "默认保持音调: {kept}Hz");
        assert!((shifted - 400.0).abs() < 12.0, "勾选声音变调后随倍速升高: {shifted}Hz");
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
            link_group: None,
            audio_detached: false,
            preserve_pitch: true,
            reversed_from: None,
            caption_source: None,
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

    #[test]
    fn music_track_ducks_under_speech_and_windowing_is_exact() {
        // 人声：第 1~2 秒有声（0.5），其余静音；音乐：全程 0.2
        let speech: Vec<f32> = (0..48_000 * 4)
            .flat_map(|i| {
                let v = if (48_000..96_000).contains(&i) { 0.5 } else { 0.0 };
                [v, v]
            })
            .collect();
        let mut map = HashMap::new();
        map.insert("speech".to_string(), DecodedAudioSource { sample_rate: 48_000, channels: 2, interleaved: speech, kept_segments: None, src_offset_frames: 0, extra_spans: Vec::new() });
        map.insert("music".to_string(), DecodedAudioSource { sample_rate: 48_000, channels: 2, interleaved: vec![0.2; 48_000 * 2 * 4], kept_segments: None, src_offset_frames: 0, extra_spans: Vec::new() });

        let mut tl = Timeline::new_default("tl_d", "主轴");
        tl.fps = 30;
        let mut s = clip("s", 0, 120, 0);
        s.source_asset_id = Some("speech".into());
        let mut m = clip("m", 0, 120, 0);
        m.track_id = "A2".into();
        m.source_asset_id = Some("music".into());
        tl.items.push(s);
        tl.items.push(m);
        tl.tracks.get_mut("A2").unwrap().ducking = true; // 默认 -12dB → 增益 ≈ 0.251

        let spec = AudioEngineSpec::default();
        let full = mix_timeline_window(&tl, &map, 0, 120, &spec);
        let at = |sec: f64| full[((sec * 48_000.0) as usize) * 2];
        assert!((at(0.3) - 0.2).abs() < 1e-3, "远离人声：音乐原音量");
        assert!((at(1.5) - (0.5 + 0.2 * 0.251)).abs() < 2e-3, "人声期间音乐被压低: {}", at(1.5));
        assert!(at(0.92) < 0.2 - 0.02, "人声前 80ms 已开始提前压低: {}", at(0.92));
        assert!((at(2.15) - 0.2 * 0.251).abs() < 2e-3, "人声停下后保持压低: {}", at(2.15));
        assert!((at(3.2) - 0.2).abs() < 1e-3, "保持 + 恢复结束后回到原音量: {}", at(3.2));

        // 分窗（含切在人声边缘的窗口）与整段逐采样一致
        let mut windowed = Vec::new();
        for (a, b) in [(0, 13), (13, 30), (30, 61), (61, 64), (64, 120)] {
            windowed.extend(mix_timeline_window(&tl, &map, a, b - a, &spec));
        }
        let max_diff = windowed.iter().zip(&full).map(|(a, b)| (a - b).abs()).fold(0.0_f32, f32::max);
        assert!(max_diff < 1e-5, "分窗闪避应与整段一致: {max_diff}");
    }

    #[test]
    fn overload_is_limited_without_jumps_and_windowing_is_exact() {
        let sine = |hz: f64, amp: f64| -> Vec<f32> {
            (0..48_000 * 2)
                .flat_map(|i| {
                    let v = (amp * (std::f64::consts::TAU * hz * i as f64 / 48_000.0).sin()) as f32;
                    [v, v * 0.5]
                })
                .collect()
        };
        let spec = AudioEngineSpec::default();
        for hz in [60.0, 440.0, 1000.0] {
            let mut map = HashMap::new();
            map.insert("a".to_string(), DecodedAudioSource { sample_rate: 48_000, channels: 2, interleaved: sine(hz, 0.7), kept_segments: None, src_offset_frames: 0, extra_spans: Vec::new() });
            let mut tl = Timeline::new_default("tl_l", "主轴");
            tl.fps = 30;
            let mut quiet = clip("q", 0, 30, 0);
            quiet.source_asset_id = Some("a".into());
            let mut loud = clip("l", 30, 30, 30);
            loud.source_asset_id = Some("a".into());
            loud.volume = 1.6; // 峰值 1.12
            tl.items.push(quiet);
            tl.items.push(loud);

            let full = mix_timeline_window(&tl, &map, 0, 60, &spec);
            let raw = mix_timeline_window_raw(&tl, &map, 0, 60, &spec);
            let peak = full.iter().fold(0.0_f32, |m, v| m.max(v.abs()));
            assert!(peak <= 1.0 && peak > 0.98, "{hz}Hz 压到满幅以内且不过度压低: {peak}");
            // 相邻采样的跳变不超过波形本身的斜率（旧的 tanh 会跳 0.23）
            let step = |b: &[f32]| b.chunks_exact(2).zip(b[2..].chunks_exact(2)).map(|(x, y)| (y[0] - x[0]).abs()).fold(0.0_f32, f32::max);
            assert!(step(&full) <= step(&raw) + 1e-3, "{hz}Hz 不应有跳变: {} / {}", step(&full), step(&raw));
            // 没超限的部分原样保留；稳定超限段的波形只是等比缩小（不失真），左右声道比例不变
            assert_eq!(&full[..90_000], &raw[..90_000]);
            let (a, b) = (120_000, 170_000);
            let g = full[a..b].iter().zip(&raw[a..b]).map(|(x, y)| (x * y) as f64).sum::<f64>()
                / raw[a..b].iter().map(|y| (y * y) as f64).sum::<f64>();
            let err = full[a..b].iter().zip(&raw[a..b]).map(|(x, y)| (*x as f64 - *y as f64 * g).abs()).fold(0.0, f64::max);
            assert!(err < 2e-3, "{hz}Hz 失真 {err}");

            let mut windowed = Vec::new();
            for (s, e) in [(0, 7), (7, 30), (30, 31), (31, 45), (45, 60)] {
                windowed.extend(mix_timeline_window(&tl, &map, s, e - s, &spec));
            }
            let diff = windowed.iter().zip(&full).map(|(x, y)| (x - y).abs()).fold(0.0_f32, f32::max);
            assert!(windowed.len() == full.len() && diff < 1e-5, "{hz}Hz 分窗与整段一致: {diff}");
        }
    }

    #[test]
    fn retimed_clip_split_in_place_keeps_level_and_has_no_click() {
        let tone: Vec<f32> = (0..48_000 * 8)
            .flat_map(|i| {
                let v = (0.4 * (std::f64::consts::TAU * 440.0 * i as f64 / 48_000.0).sin()) as f32;
                [v, v]
            })
            .collect();
        let mut map = HashMap::new();
        map.insert("asset_a".to_string(), DecodedAudioSource { sample_rate: 48_000, channels: 2, interleaved: tone, kept_segments: None, src_offset_frames: 0, extra_spans: Vec::new() });
        let spec = AudioEngineSpec::default();
        let speed_key = |frame: i64, value: f32| -> opencut_core::keyframes::TransformKeyframe {
            serde_json::from_value(serde_json::json!({ "prop": "speed", "frame": frame, "value": value, "easing": "linear" })).unwrap()
        };
        for (name, keep_pitch, curve) in [("匀速 1.5x", true, false), ("匀速 1.5x 变调", false, false), ("曲线", true, true), ("曲线 变调", false, true)] {
            let mut tl = Timeline::new_default("tl_s", "主轴");
            tl.fps = 30;
            let mut whole = clip("w", 0, 61, 0);
            whole.preserve_pitch = keep_pitch;
            if curve {
                whole.transform.keyframes = vec![speed_key(0, 1.0), speed_key(61, 2.0)];
            } else {
                whole.playback_rate = 1.5;
            }
            tl.items.push(whole);
            let split = opencut_core::keyframes::SpeedMap::new(&tl.items[0]).src_offset(31.0);
            // 原地切成两半
            let mut a = tl.items[0].clone();
            a.id = "a".into();
            a.duration_in_frames = 31;
            let mut b = tl.items[0].clone();
            b.id = "b".into();
            (b.start_frame, b.duration_in_frames, b.src_in_frame) = (31, 30, split.round() as i64);
            if curve {
                let mid = 1.0 + 31.0 / 61.0;
                a.transform.keyframes = vec![speed_key(0, 1.0), speed_key(31, mid)];
                b.transform.keyframes = vec![speed_key(0, mid), speed_key(30, 2.0)];
            }
            tl.items = vec![a, b];
            let out = mix_timeline_window(&tl, &map, 0, 61, &spec);
            let cut = 31 * 1600;
            let seg = &out[(cut - 700) * 2..(cut + 700) * 2];
            let peak = seg.iter().fold(0.0_f32, |m, v| m.max(v.abs()));
            let step = seg.chunks_exact(2).zip(seg[2..].chunks_exact(2)).map(|(x, y)| (y[0] - x[0]).abs()).fold(0.0_f32, f32::max);
            assert!(peak < 0.4 * 1.06, "{name}: 切点处音量鼓起 {peak}");
            assert!(step < 0.06, "{name}: 切点处有突变 {step}");
        }
    }
}
