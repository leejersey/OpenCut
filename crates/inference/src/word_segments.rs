//! Whisper 词级时间戳解析与 CJK / 拉丁混合分词聚合器
//!
//! 直接吸收 OpenChatCut 生产经验：
//! - 过滤 `[...]` 特殊控制 token（如 `[_BEG_]`, `[_TT_123]`, `[BLANK_AUDIO]`）
//! - CJK / 假名 / 泰 / 缅等无空格脚本按完整 Unicode 字符（char）独立成词，防止 UTF-8/代理对撕裂
//! - 英文 / 拉丁 / 韩文按前导空格聚合完整单词
//! - 自动按句末标点、停顿间隙（>700ms）或最大展示字数分段生成干净的 `CaptionCue`

use opencut_core::CaptionCue;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptWord {
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptSegment {
    pub id: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    pub words: Vec<TranscriptWord>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WhisperJsonOutput {
    #[serde(default)]
    pub transcription: Vec<WhisperJsonSegment>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WhisperJsonSegment {
    #[serde(default)]
    pub offsets: WhisperOffsets,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub tokens: Vec<WhisperJsonToken>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct WhisperOffsets {
    #[serde(default)]
    pub from: u64,
    #[serde(default)]
    pub to: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WhisperJsonToken {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub offsets: WhisperOffsets,
}

fn is_no_space_script_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x3040..=0x30FF // 平假名、片假名
            | 0x3400..=0x4DBF // CJK 扩展 A
            | 0x4E00..=0x9FFF // CJK 统一表意文字
            | 0xF900..=0xFAFF // CJK 兼容表意文字
            | 0x0E00..=0x0E7F // 泰文
            | 0x0E80..=0x0EFF // 老挝文
            | 0x1000..=0x109F // 缅甸文
            | 0x1780..=0x17FF // 高棉文
    )
}

fn is_control_token(text: &str) -> bool {
    let t = text.trim();
    t.is_empty() || (t.starts_with('[') && t.ends_with(']'))
}

fn is_sentence_break(text: &str) -> bool {
    matches!(
        text.chars().last(),
        Some('。' | '！' | '？' | '!' | '?' | '.' | '；' | ';')
    )
}

/// `whisper.cpp --vad` 输出的 VAD 压缩时间 → 原始音频时间映射段
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VadSegmentMap {
    pub orig_start_ms: u64,
    pub orig_end_ms: u64,
    pub vad_start_ms: u64,
    pub vad_end_ms: u64,
}

/// 从 `whisper-cli --vad` 的 stderr 解析 `vad_segment_info` 时间映射表。
/// 格式示例：`whisper_vad: vad_segment_info: orig_start: 2.34, orig_end: 12.00, vad_start: 0.55, vad_end: 10.21`
pub fn parse_vad_time_map_from_stderr(stderr: &str) -> Vec<VadSegmentMap> {
    let parse_field = |line: &str, key: &str| -> Option<u64> {
        let idx = line.find(key)?;
        let rest = &line[idx + key.len()..];
        let num_str = rest
            .split(|c: char| c == ',' || c.is_whitespace())
            .find(|s| !s.is_empty())?;
        let sec: f64 = num_str.parse().ok()?;
        if sec.is_finite() && sec >= 0.0 {
            Some((sec * 1000.0).round() as u64)
        } else {
            None
        }
    };

    let mut out = Vec::new();
    for line in stderr.lines() {
        if !line.contains("vad_segment_info:") {
            continue;
        }
        if let (Some(orig_start_ms), Some(orig_end_ms), Some(vad_start_ms), Some(vad_end_ms)) = (
            parse_field(line, "orig_start:"),
            parse_field(line, "orig_end:"),
            parse_field(line, "vad_start:"),
            parse_field(line, "vad_end:"),
        ) {
            out.push(VadSegmentMap {
                orig_start_ms,
                orig_end_ms: orig_end_ms.max(orig_start_ms),
                vad_start_ms,
                vad_end_ms: vad_end_ms.max(vad_start_ms),
            });
        }
    }
    out.sort_by_key(|m| m.vad_start_ms);
    out
}

fn map_vad_ms_to_orig(vad_ms: u64, map: &[VadSegmentMap]) -> u64 {
    if map.is_empty() {
        return vad_ms;
    }
    if vad_ms <= map[0].vad_start_ms {
        return map[0].orig_start_ms;
    }
    for (i, seg) in map.iter().enumerate() {
        if vad_ms >= seg.vad_start_ms && vad_ms <= seg.vad_end_ms {
            let vad_span = seg.vad_end_ms.saturating_sub(seg.vad_start_ms);
            let orig_span = seg.orig_end_ms.saturating_sub(seg.orig_start_ms);
            if vad_span == 0 {
                return seg.orig_start_ms;
            }
            let delta = vad_ms - seg.vad_start_ms;
            return seg.orig_start_ms + (delta.saturating_mul(orig_span) / vad_span);
        }
        if let Some(next) = map.get(i + 1) {
            if vad_ms > seg.vad_end_ms && vad_ms < next.vad_start_ms {
                // 落在两个 VAD 语音段之间的拼接微间隙（通常 0.2s）：按距离靠拢对应真实段边界
                let dist_prev = vad_ms - seg.vad_end_ms;
                let dist_next = next.vad_start_ms - vad_ms;
                return if dist_prev <= dist_next {
                    seg.orig_end_ms
                } else {
                    next.orig_start_ms
                };
            }
        }
    }
    let last = map.last().unwrap();
    last.orig_end_ms.saturating_add(vad_ms.saturating_sub(last.vad_end_ms))
}

/// 修复 `whisper.cpp --vad -ojf` 上游 Bug：开启 VAD 后 `segment.offsets` 已映射回原片时间，
/// 但 `tokens[].offsets` 仍停留在 VAD 删静音后的压缩时间轴上（导致 37 分钟视频被压成 22 分钟）。
/// 自动对比 raw 与 mapped 到 `segment.offsets` 的对齐误差：
/// - 仅当确实存在压缩错位时才还原（若未来上游修复该 Bug 则自动跳过，绝不二次错位）；
/// - 若无 stderr 映射表但检测到 token 严重偏离 segment 范围，则按段内比例重映射回 `[seg.from, seg.to]`。
pub fn remap_vad_token_offsets(output: &mut WhisperJsonOutput, vad_map: &[VadSegmentMap]) {
    let mut raw_err_sum: u64 = 0;
    let mut mapped_err_sum: u64 = 0;
    let mut sample_count: u64 = 0;

    let dist_to_range = |v: u64, lo: u64, hi: u64| -> u64 {
        if v < lo {
            lo - v
        } else if v > hi {
            v - hi
        } else {
            0
        }
    };

    for seg in &output.transcription {
        if seg.offsets.to <= seg.offsets.from {
            continue;
        }
        for tok in &seg.tokens {
            if is_control_token(&tok.text) {
                continue;
            }
            let mid = (tok.offsets.from + tok.offsets.to) / 2;
            raw_err_sum = raw_err_sum.saturating_add(dist_to_range(mid, seg.offsets.from, seg.offsets.to));
            if !vad_map.is_empty() {
                let mapped_mid = map_vad_ms_to_orig(mid, vad_map);
                mapped_err_sum = mapped_err_sum
                    .saturating_add(dist_to_range(mapped_mid, seg.offsets.from, seg.offsets.to));
            }
            sample_count += 1;
        }
    }

    if sample_count == 0 {
        return;
    }

    let avg_raw_err = raw_err_sum / sample_count;
    // 平均偏差 <= 150ms 说明 token 时间戳已经对齐原片（非 VAD 或上游已修复），直接返回
    if avg_raw_err <= 150 {
        return;
    }

    // 优先使用精确的 VAD 时间映射表还原每个 token 的真实原片毫秒时间
    if !vad_map.is_empty() && mapped_err_sum * 2 < raw_err_sum {
        for seg in &mut output.transcription {
            let seg_lo = seg.offsets.from;
            let seg_hi = seg.offsets.to.max(seg_lo);
            for tok in &mut seg.tokens {
                if is_control_token(&tok.text) {
                    continue;
                }
                let mut nf = map_vad_ms_to_orig(tok.offsets.from, vad_map);
                let mut nt = map_vad_ms_to_orig(tok.offsets.to, vad_map);
                if seg_hi > seg_lo {
                    nf = nf.clamp(seg_lo, seg_hi);
                    nt = nt.clamp(nf, seg_hi);
                }
                tok.offsets.from = nf;
                tok.offsets.to = nt.max(nf);
            }
        }
        return;
    }

    // 兜底：若没有 stderr 映射表但 token 严重偏离 segment 区间，按段内相对比例映射回 [seg.from, seg.to]
    for seg in &mut output.transcription {
        let seg_lo = seg.offsets.from;
        let seg_hi = seg.offsets.to;
        if seg_hi <= seg_lo {
            continue;
        }
        let non_ctrl: Vec<(usize, u64, u64)> = seg
            .tokens
            .iter()
            .enumerate()
            .filter(|(_, t)| !is_control_token(&t.text))
            .map(|(i, t)| (i, t.offsets.from, t.offsets.to.max(t.offsets.from)))
            .collect();
        if non_ctrl.is_empty() {
            continue;
        }
        let tok_min = non_ctrl.iter().map(|x| x.1).min().unwrap_or(0);
        let tok_max = non_ctrl.iter().map(|x| x.2).max().unwrap_or(tok_min);
        let needs_fix = tok_max + 500 < seg_lo || tok_min > seg_hi + 500;
        if !needs_fix {
            continue;
        }
        let tok_span = tok_max.saturating_sub(tok_min);
        let seg_span = seg_hi - seg_lo;
        let count = non_ctrl.len() as u64;
        for (pos, (idx, tf, tt)) in non_ctrl.into_iter().enumerate() {
            let (nf, nt) = if tok_span > 0 {
                (
                    seg_lo + (tf.saturating_sub(tok_min).saturating_mul(seg_span) / tok_span),
                    seg_lo + (tt.saturating_sub(tok_min).saturating_mul(seg_span) / tok_span),
                )
            } else {
                (
                    seg_lo + (pos as u64 * seg_span) / count,
                    seg_lo + ((pos as u64 + 1) * seg_span) / count,
                )
            };
            seg.tokens[idx].offsets.from = nf;
            seg.tokens[idx].offsets.to = nt.max(nf);
        }
    }
}

/// 将包含多个无空格字符（如连续汉字词组）的词条按完整 Unicode 字符均匀拆分，便于逐字剪辑与字幕对齐
pub fn split_cjk_words_evenly(words: Vec<TranscriptWord>) -> Vec<TranscriptWord> {
    let mut out = Vec::with_capacity(words.len());
    for w in words {
        let cleaned = w.text.trim();
        if cleaned.is_empty() || is_control_token(cleaned) {
            continue;
        }
        let start_ms = w.start_ms;
        let end_ms = w.end_ms.max(start_ms + 20);
        if cleaned.chars().any(is_no_space_script_char) {
            let chars: Vec<char> = cleaned.chars().collect();
            let count = chars.len().max(1) as u64;
            let span = end_ms.saturating_sub(start_ms).max(1);
            for (idx, ch) in chars.into_iter().enumerate() {
                let s = start_ms + (span * (idx as u64)) / count;
                let e = start_ms + (span * ((idx as u64) + 1)) / count;
                out.push(TranscriptWord {
                    text: ch.to_string(),
                    start_ms: s,
                    end_ms: e.max(s + 20),
                });
            }
        } else {
            out.push(TranscriptWord {
                text: cleaned.to_string(),
                start_ms,
                end_ms,
            });
        }
    }
    out
}

/// 将 `whisper-cli -ojf` JSON 中的 tokens 聚合为精准词级列表
pub fn whisper_json_to_words(output: &WhisperJsonOutput) -> Vec<TranscriptWord> {
    let mut words: Vec<TranscriptWord> = Vec::new();

    for seg in &output.transcription {
        if seg.tokens.is_empty() {
            let trimmed = seg.text.trim();
            if !is_control_token(trimmed) {
                words.push(TranscriptWord {
                    text: trimmed.to_string(),
                    start_ms: seg.offsets.from,
                    end_ms: seg.offsets.to.max(seg.offsets.from + 100),
                });
            }
            continue;
        }

        for tok in &seg.tokens {
            if is_control_token(&tok.text) {
                continue;
            }
            let starts_with_space = tok.text.starts_with(' ') || tok.text.starts_with('\t');
            let cleaned = tok.text.trim();
            if cleaned.is_empty() {
                continue;
            }
            let start_ms = tok.offsets.from;
            let end_ms = tok.offsets.to.max(start_ms + 40);

            let has_no_space_script = cleaned.chars().any(is_no_space_script_char);
            if has_no_space_script {
                // CJK/假名等按完整 Unicode 字符拆分，按比例平摊时间戳
                let chars: Vec<char> = cleaned.chars().collect();
                let span = end_ms.saturating_sub(start_ms).max(1);
                let count = chars.len().max(1) as u64;
                for (idx, ch) in chars.into_iter().enumerate() {
                    let s = start_ms + (span * (idx as u64)) / count;
                    let e = start_ms + (span * ((idx as u64) + 1)) / count;
                    words.push(TranscriptWord {
                        text: ch.to_string(),
                        start_ms: s,
                        end_ms: e.max(s + 20),
                    });
                }
            } else if !starts_with_space
                && words
                    .last()
                    .map(|w| !w.text.chars().any(is_no_space_script_char))
                    .unwrap_or(false)
            {
                // BPE 子词合并到前一个拉丁词
                if let Some(last) = words.last_mut() {
                    last.text.push_str(cleaned);
                    last.end_ms = last.end_ms.max(end_ms);
                }
            } else {
                words.push(TranscriptWord {
                    text: cleaned.to_string(),
                    start_ms,
                    end_ms,
                });
            }
        }
    }

    words
}

/// 用真实 16kHz PCM 能量包络修正被 Whisper 吞进词内部的静音段（无 VAD 或长停顿后常见单字拉长到数秒）。
/// 仅收紧明显拉长（> 500ms）且包含大段低于静音门限区间的词，保证不误切正常发音且严格维持原语序单调递增。
pub fn tighten_words_with_pcm_energy(
    words: &mut [TranscriptWord],
    pcm: &[f32],
    sample_rate: u32,
) {
    if words.is_empty() || pcm.is_empty() || sample_rate == 0 {
        return;
    }
    const BIN_MS: u64 = 10;
    let bin_samples = ((sample_rate as u64 * BIN_MS) / 1000).max(1) as usize;
    let mut db: Vec<f32> = Vec::with_capacity(pcm.len() / bin_samples + 1);
    for chunk in pcm.chunks(bin_samples) {
        let mean_sq = chunk.iter().map(|&x| x * x).sum::<f32>() / chunk.len() as f32;
        let rms = mean_sq.sqrt();
        let val = if rms > 1e-6 { 20.0 * rms.log10() } else { -120.0 };
        db.push(val);
    }
    if db.len() < 10 {
        return;
    }

    let mut sorted: Vec<f32> = db.iter().copied().filter(|v| v.is_finite()).collect();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let floor_db = sorted[sorted.len() / 10];
    let speech_db = sorted[sorted.len() * 9 / 10];
    // 整轨几乎纯静音或动态范围过小时保守跳过
    if speech_db - floor_db < 12.0 {
        return;
    }
    // 带背景音乐或环境嘈杂时两者只差十几 dB，上限可能低于下限，不能用 clamp（会直接崩溃）
    let thr = (floor_db + 8.0).min(speech_db - 16.0).max(floor_db + 4.0);

    let mut prev_end: u64 = 0;
    for w in words.iter_mut() {
        let orig_s = w.start_ms.max(prev_end);
        let orig_e = w.end_ms.max(orig_s + 20);
        let dur = orig_e - orig_s;
        if dur <= 500 {
            w.start_ms = orig_s;
            w.end_ms = orig_e;
            prev_end = w.end_ms;
            continue;
        }

        let b_start = (orig_s / BIN_MS) as usize;
        let b_end = ((orig_e + BIN_MS - 1) / BIN_MS).min(db.len() as u64) as usize;
        if b_start >= b_end {
            w.start_ms = orig_s;
            w.end_ms = orig_e;
            prev_end = w.end_ms;
            continue;
        }

        // 找出词区间内的真实语音岛，合并间隔 < 240ms 的相邻岛（保留音节内部短暂爆破停顿）
        let mut islands: Vec<(usize, usize, f32)> = Vec::new();
        let mut i = b_start;
        while i < b_end {
            if db[i] >= thr {
                let is = i;
                let mut energy = 0.0_f32;
                while i < b_end && db[i] >= thr {
                    energy += (db[i] - floor_db).max(0.0);
                    i += 1;
                }
                let ie = i;
                if let Some(last) = islands.last_mut() {
                    if is.saturating_sub(last.1) * (BIN_MS as usize) < 240 {
                        last.1 = ie;
                        last.2 += energy;
                        continue;
                    }
                }
                islands.push((is, ie, energy));
            } else {
                i += 1;
            }
        }

        if let Some(&(best_s, best_e, _)) = islands
            .iter()
            .max_by(|a, b| a.2.total_cmp(&b.2))
        {
            // 若内部被 >= 400ms 的长静音隔开多个岛，只保留能量最强的那个语音岛；
            // 若只有一个岛但两端吞进了静音，也直接收紧到真实语音边界（两侧各留 30ms 护垫）。
            let has_long_internal_gap = islands.len() > 1
                && islands
                    .windows(2)
                    .any(|pair| (pair[1].0.saturating_sub(pair[0].1)) as u64 * BIN_MS >= 400);
            let (pick_s, pick_e) = if has_long_internal_gap {
                (best_s, best_e)
            } else {
                (islands.first().unwrap().0, islands.last().unwrap().1)
            };
            let ns = ((pick_s as u64) * BIN_MS).saturating_sub(30).max(orig_s);
            let ne = ((pick_e as u64) * BIN_MS + 30).min(orig_e).max(ns + 40);
            w.start_ms = ns;
            w.end_ms = ne;
        } else {
            // 整段词区间全在底噪以下（极可能是静音处幻觉或极轻气音），压回末尾短窗避免遮盖长静音
            let ns = orig_s;
            let ne = (orig_s + 240).min(orig_e);
            w.start_ms = ns;
            w.end_ms = ne;
        }
        prev_end = w.end_ms;
    }
}

/// 将词级列表按停顿、标点与最大视觉长度分段为字幕段与 CaptionCue
pub fn words_to_segments_and_cues(
    words: &[TranscriptWord],
    max_chars_per_cue: usize,
) -> (Vec<TranscriptSegment>, Vec<CaptionCue>) {
    let max_chars = max_chars_per_cue.max(8);
    let mut segments = Vec::new();
    let mut cues = Vec::new();

    let mut cur_words: Vec<TranscriptWord> = Vec::new();
    let mut cur_text = String::new();

    let flush = |cur_words: &mut Vec<TranscriptWord>,
                 cur_text: &mut String,
                 segments: &mut Vec<TranscriptSegment>,
                 cues: &mut Vec<CaptionCue>| {
        if cur_words.is_empty() {
            return;
        }
        let idx = segments.len() + 1;
        let start_ms = cur_words.first().map(|w| w.start_ms).unwrap_or(0);
        let end_ms = cur_words
            .last()
            .map(|w| w.end_ms)
            .unwrap_or(start_ms + 300)
            .max(start_ms + 200);
        let text = cur_text.trim().to_string();
        if !text.is_empty() {
            segments.push(TranscriptSegment {
                id: format!("seg_{idx}"),
                start_ms,
                end_ms,
                text: text.clone(),
                words: cur_words.clone(),
            });
            cues.push(CaptionCue {
                id: format!("cue_{idx}"),
                start_ms,
                end_ms,
                text,
            });
        }
        cur_words.clear();
        cur_text.clear();
    };

    for w in words {
        let gap_ms = cur_words
            .last()
            .map(|prev| w.start_ms.saturating_sub(prev.end_ms))
            .unwrap_or(0);

        let needs_space = !cur_text.is_empty()
            && !cur_text
                .chars()
                .last()
                .map(is_no_space_script_char)
                .unwrap_or(false)
            && !w
                .text
                .chars()
                .next()
                .map(is_no_space_script_char)
                .unwrap_or(false);

        let projected_chars =
            cur_text.chars().count() + (if needs_space { 1 } else { 0 }) + w.text.chars().count();

        if !cur_words.is_empty() && (gap_ms >= 700 || projected_chars > max_chars) {
            flush(&mut cur_words, &mut cur_text, &mut segments, &mut cues);
        }

        if needs_space && !cur_text.is_empty() {
            cur_text.push(' ');
        }
        cur_text.push_str(&w.text);
        cur_words.push(w.clone());

        if is_sentence_break(&w.text) {
            flush(&mut cur_words, &mut cur_text, &mut segments, &mut cues);
        }
    }
    flush(&mut cur_words, &mut cur_text, &mut segments, &mut cues);

    (segments, cues)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregates_bpe_english_and_splits_cjk_words_cleanly() {
        let raw = WhisperJsonOutput {
            transcription: vec![WhisperJsonSegment {
                offsets: WhisperOffsets { from: 0, to: 2200 },
                text: "Hello OpenCut 你好世界。".into(),
                tokens: vec![
                    WhisperJsonToken {
                        text: "[_BEG_]".into(),
                        offsets: WhisperOffsets { from: 0, to: 0 },
                    },
                    WhisperJsonToken {
                        text: " Hel".into(),
                        offsets: WhisperOffsets { from: 100, to: 250 },
                    },
                    WhisperJsonToken {
                        text: "lo".into(),
                        offsets: WhisperOffsets { from: 250, to: 420 },
                    },
                    WhisperJsonToken {
                        text: " Open".into(),
                        offsets: WhisperOffsets { from: 450, to: 700 },
                    },
                    WhisperJsonToken {
                        text: "Cut".into(),
                        offsets: WhisperOffsets { from: 700, to: 950 },
                    },
                    WhisperJsonToken {
                        text: "你好".into(),
                        offsets: WhisperOffsets { from: 1000, to: 1500 },
                    },
                    WhisperJsonToken {
                        text: "世界。".into(),
                        offsets: WhisperOffsets { from: 1500, to: 2100 },
                    },
                ],
            }],
        };

        let words = whisper_json_to_words(&raw);
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, vec!["Hello", "OpenCut", "你", "好", "世", "界", "。"]);

        let (segs, cues) = words_to_segments_and_cues(&words, 24);
        assert_eq!(segs.len(), 1);
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "Hello OpenCut你好世界。");
    }

    #[test]
    fn tightens_whisper_word_that_swallowed_long_silence() {
        // 16kHz 音频总长 10s：仅 0.5~1.0s 与 6.0~6.6s 有真实说话，中间 1.0~6.0s 是 5 秒死寂静音
        let sr = 16_000_usize;
        let mut pcm = vec![0.0_f32; sr * 10];
        for (i, sample) in pcm.iter_mut().enumerate() {
            let t_ms = (i * 1000) / sr;
            if (500..1000).contains(&t_ms) || (6000..6600).contains(&t_ms) {
                *sample = 0.25 * ((i as f32) * 0.12).sin();
            }
        }
        // Whisper 无 VAD 时把 5 秒死寂全吞进了「产」字（500 -> 5950ms）
        let mut words = vec![
            TranscriptWord { text: "产".into(), start_ms: 500, end_ms: 5950 },
            TranscriptWord { text: "品".into(), start_ms: 6000, end_ms: 6600 },
        ];
        tighten_words_with_pcm_energy(&mut words, &pcm, sr as u32);
        assert!(words[0].end_ms <= 1150, "「产」字应被收紧到真实收音处，实际 end_ms={}", words[0].end_ms);
        assert!(words[1].start_ms >= 5900, "「品」字应在真实起音处，实际 start_ms={}", words[1].start_ms);
        let gap = words[1].start_ms.saturating_sub(words[0].end_ms);
        assert!(gap >= 4500, "真实 5 秒静音应暴露为词间 gap，实际 gap={gap}ms");
        let (segs, cues) = words_to_segments_and_cues(&words, 24);
        assert_eq!(segs.len(), 2, "字幕应在真实长静音处自动分段");
        assert_eq!(cues.len(), 2);
    }

    #[test]
    fn remaps_compressed_whisper_vad_token_offsets_to_original_timeline() {
        // 复现 whisper.cpp 1.9.4 --vad -ojf 真实输出：segment.offsets 在原片 27.65~30.02s，
        // 但 tokens[].offsets 停留在 VAD 压缩坐标系 18.72~19.78s
        let stderr = r#"
whisper_vad: vad_segment_info: orig_start: 0.00, orig_end: 0.35, vad_start: 0.00, vad_end: 0.35
whisper_vad: vad_segment_info: orig_start: 24.67, orig_end: 27.84, vad_start: 15.72, vad_end: 18.89
whisper_vad: vad_segment_info: orig_start: 28.26, orig_end: 30.02, vad_start: 19.09, vad_end: 20.83
"#;
        let vad_map = parse_vad_time_map_from_stderr(stderr);
        assert_eq!(vad_map.len(), 3);

        let mut raw = WhisperJsonOutput {
            transcription: vec![WhisperJsonSegment {
                offsets: WhisperOffsets { from: 27_650, to: 30_020 },
                text: "跟你聊天".into(),
                tokens: vec![
                    WhisperJsonToken {
                        text: "跟你".into(),
                        offsets: WhisperOffsets { from: 18_720, to: 18_880 },
                    },
                    WhisperJsonToken {
                        text: "聊天".into(),
                        offsets: WhisperOffsets { from: 19_260, to: 19_780 },
                    },
                ],
            }],
        };

        remap_vad_token_offsets(&mut raw, &vad_map);
        let words = whisper_json_to_words(&raw);
        assert_eq!(words.len(), 4);
        // 18.72s -> 24.67 + (18.72 - 15.72) = 27.67s
        assert!((27_650..=27_700).contains(&words[0].start_ms), "实际: {:?}", words[0]);
        // 19.26s -> 28.26 + (19.26 - 19.09) = 28.43s
        assert!((28_400..=28_500).contains(&words[2].start_ms), "实际: {:?}", words[2]);
        assert!(words[3].end_ms <= 30_020);
    }

    #[test]
    fn small_dynamic_range_does_not_crash() {
        // 人声下面垫着背景音乐：最响与最轻只差 12~20 dB
        for quiet_db in [-13.0_f32, -15.0, -17.0, -19.0, -21.0] {
            let quiet = 0.5 * 10f32.powf(quiet_db / 20.0);
            let pcm: Vec<f32> = (0..32_000)
                .map(|i| (i as f32 * 0.3).sin() * if (i / 8_000) % 2 == 0 { 0.5 } else { quiet })
                .collect();
            let mut words = vec![TranscriptWord { text: "我".into(), start_ms: 0, end_ms: 1_900 }];
            tighten_words_with_pcm_energy(&mut words, &pcm, 16_000);
            assert!(words[0].start_ms < words[0].end_ms && words[0].end_ms <= 1_900);
        }
    }
}
