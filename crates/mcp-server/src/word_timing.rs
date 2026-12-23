//! 逐字稿入库前的字时间校准：把每个字收紧到真正发声的部分。
//!
//! 识别结果里相邻的字首尾相接，句间停顿会整段算进某个字（苹果识别器固定算进停顿后第一个字的开头，
//! 「Java 的｜前端」的「前」可以标成近两秒，真正的字音只在最后零点几秒）。不校准的话，压缩停顿时这个字会被
//! 切成两截：文稿和字幕里要么丢字、要么重字，切点也会落在话音里。

use crate::caption_break::split_leading_punct;
use crate::cut_snap::EnergyEnvelope;
use opencut_inference::{LocalTranscribeResponse, TranscriptWord};

/// 短于它的字不可能藏着停顿
const MIN_SUSPECT_MS: u64 = 300;
/// 字内静音超过它才算停顿（塞音、连读里的短暂闭合更短）
const PAUSE_MS: u64 = 120;
/// 发声起点前留一点起音
const ONSET_PAD_MS: u64 = 20;
/// 标点不占时间，只留一个极短的位置
const PUNCT_MS: u64 = 30;

/// 一个音节至少要有这么长的发声，才可能是整个字
const SYLLABLE_MS: u64 = 80;

fn syllables(text: &str) -> u64 {
    let cjk = text.chars().filter(|c| !c.is_ascii() && c.is_alphanumeric()).count() as u64;
    let ascii = text.chars().filter(|c| c.is_ascii_alphabetic()).count() as u64;
    let digits = text.chars().filter(|c| c.is_ascii_digit()).count() as u64;
    (cjk + ascii.div_ceil(3) + digits).max(1)
}

/// `voice_last`：停顿算在字的开头（苹果识别器），字内有停顿时取末尾那段发声；否则只去掉首尾的静音
fn tighten(w: &mut TranscriptWord, env: &EnergyEnvelope, voice_last: bool) {
    if split_leading_punct(&w.text).1.trim().is_empty() {
        w.end_ms = w.end_ms.min(w.start_ms + PUNCT_MS);
        return;
    }
    if w.end_ms.saturating_sub(w.start_ms) < MIN_SUSPECT_MS {
        return;
    }
    let runs = env.voiced_runs(w.start_ms, w.end_ms, PAUSE_MS);
    let (Some(first), Some(last)) = (runs.first(), runs.last()) else {
        return;
    };
    let mut from = first.0;
    if voice_last {
        let need = SYLLABLE_MS * syllables(&w.text);
        let mut voiced = 0;
        for (s, e) in runs.iter().rev() {
            from = *s;
            voiced += e - s;
            if voiced >= need {
                break;
            }
        }
    }
    if from >= w.start_ms + PAUSE_MS {
        w.start_ms = from - ONSET_PAD_MS;
    }
    if last.1 + PAUSE_MS <= w.end_ms {
        w.end_ms = last.1 + ONSET_PAD_MS;
    }
}

pub fn tighten_word_times(resp: &mut LocalTranscribeResponse, env: &EnergyEnvelope) {
    let voice_last = resp.used_backend.contains("apple");
    for seg in &mut resp.segments {
        for w in &mut seg.words {
            tighten(w, env, voice_last);
        }
        if let (Some(first), Some(last)) = (seg.words.first(), seg.words.last()) {
            seg.start_ms = first.start_ms;
            seg.end_ms = last.end_ms.max(first.start_ms + 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencut_inference::TranscriptSegment;

    fn env(voiced: &[(u64, u64)]) -> EnergyEnvelope {
        EnergyEnvelope::from_db(
            (0..1000).map(|b| if voiced.iter().any(|&(s, e)| (s..e).contains(&(b * 10))) { -15.0 } else { -60.0 }).collect(),
        )
    }

    fn run(backend: &str, voiced: &[(u64, u64)], words: &[(&str, u64, u64)]) -> Vec<(u64, u64)> {
        let mut resp = LocalTranscribeResponse {
            used_backend: backend.into(),
            model_path: String::new(),
            cues: vec![],
            segments: vec![TranscriptSegment {
                id: "s".into(),
                start_ms: words[0].1,
                end_ms: words[words.len() - 1].2,
                text: String::new(),
                words: words.iter().map(|w| TranscriptWord { text: w.0.into(), start_ms: w.1, end_ms: w.2 }).collect(),
            }],
        };
        tighten_word_times(&mut resp, &env(voiced));
        resp.segments[0].words.iter().map(|w| (w.start_ms, w.end_ms)).collect()
    }

    #[test]
    fn pause_absorbed_by_the_next_character_is_given_back() {
        // 「的」说完停 1.2 秒，中间对方嗯了一声，再说「前端」
        let out = run(
            "apple-neural-engine",
            &[(1000, 1200), (1700, 1900), (2400, 2800)],
            &[("的", 1000, 1200), ("前", 1200, 2600), ("端", 2600, 2800), ("。", 2800, 3700)],
        );
        assert_eq!(out, [(1000, 1200), (2380, 2600), (2600, 2800), (2800, 2830)]);
    }

    #[test]
    fn slow_or_multi_syllable_words_stay_whole() {
        // 拖长音没有停顿；英文单词内部有短暂间隙；末尾只剩一点声音时不会当成整个词
        let out = run(
            "apple-neural-engine",
            &[(1000, 1900), (2000, 2150), (2300, 2360), (3000, 3250), (3320, 3500)],
            &[("啊", 1000, 1900), ("offer", 1950, 2360), ("Java", 3000, 3500)],
        );
        assert_eq!(out, [(1000, 1900), (1950, 2360), (3000, 3500)]);
        // 其他识别器：停顿可能在字的后面，只去掉首尾静音，不丢中间
        let out = run("whisper", &[(1100, 1300), (2000, 2200)], &[("好", 1000, 2200), ("吗", 2200, 3400)]);
        assert_eq!(out[0], (1000, 2200));
    }
}
