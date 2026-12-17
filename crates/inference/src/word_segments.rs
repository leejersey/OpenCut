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
}
