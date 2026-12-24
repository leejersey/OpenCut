//! 说话人标签存取与高光候选挑选。
//!
//! 高光打分（可解释，返回理由供 Agent / 用户判断）：
//! - 强调 / 金句提示词（关键、一定要、记住、最重要、千万、秘诀…）
//! - 问句、感叹句（制造悬念与情绪）
//! - 数字与序数（具体信息密度）
//! - 说话能量高于整体中位数（语气更强）
//! - 语速适中（过慢拖沓、过快难听清）
//! - 从完整一句开始、在句末结束；内部长停顿扣分

use crate::cut_snap::EnergyEnvelope;
use opencut_inference::diarize::SpeakerSpan;
use opencut_storage::ProjectStore;
use serde::{Deserialize, Serialize};

pub fn speakers_key(asset_id: &str) -> String {
    format!("speakers:v1:{asset_id}")
}

pub fn load_speakers(store: &ProjectStore, asset_id: &str) -> Option<Vec<SpeakerSpan>> {
    if !crate::caption_sync::media_unchanged(store, asset_id) {
        return None;
    }
    store
        .get_kv(&speakers_key(asset_id))
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
}

pub fn save_speakers(store: &ProjectStore, asset_id: &str, spans: &[SpeakerSpan]) -> Result<(), String> {
    let raw = serde_json::to_string(spans).map_err(|e| e.to_string())?;
    store.set_kv(&speakers_key(asset_id), &raw).map_err(|e| e.to_string())
}

/// 某源时间点所属的说话人（取包含该点、或开始时间最接近的分段）
pub fn speaker_at(spans: &[SpeakerSpan], ms: u64) -> Option<&str> {
    spans
        .iter()
        .find(|s| ms >= s.start_ms && ms < s.end_ms)
        .or_else(|| spans.iter().min_by_key(|s| s.start_ms.abs_diff(ms)))
        .map(|s| s.speaker.as_str())
}

#[derive(Debug, Clone)]
pub struct Sentence {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HighlightCandidate {
    pub rank: usize,
    pub start_sec: f64,
    pub end_sec: f64,
    pub duration_sec: f64,
    pub score: f64,
    pub reasons: Vec<String>,
    pub text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub speakers: Vec<String>,
}

const HOOK_WORDS: &[&str] = &[
    "关键", "重点", "核心", "一定要", "千万", "记住", "最重要", "秘诀", "真相", "其实", "没想到", "竟然", "为什么",
    "到底", "本质", "总结", "干货", "建议", "坑", "误区", "方法", "技巧", "说实话", "我发现", "第一次",
];

fn ends_sentence(text: &str) -> bool {
    matches!(text.trim_end().chars().last(), Some('。' | '！' | '？' | '!' | '?' | '.' | '…'))
}

/// 在源素材的句子序列中挑选高光候选：时长落在 [min_sec, max_sec]，互不重叠，按得分排序
pub fn find_highlights(
    sentences: &[Sentence],
    envelope: Option<&EnergyEnvelope>,
    speakers: Option<&[SpeakerSpan]>,
    min_sec: f64,
    max_sec: f64,
    count: usize,
) -> Vec<HighlightCandidate> {
    let median_db = envelope.map(|e| e.median_db()).unwrap_or(-30.0);
    let mut scored: Vec<(f64, usize, usize, Vec<String>)> = Vec::new();
    for i in 0..sentences.len() {
        // 起点要像一句话的开头：首句，或前一句已结束 / 有明显停顿
        let clean_start = i == 0
            || ends_sentence(&sentences[i - 1].text)
            || sentences[i].start_ms.saturating_sub(sentences[i - 1].end_ms) >= 600;
        let mut text = String::new();
        let mut long_pause_ms = 0u64;
        for j in i..sentences.len() {
            if j > i {
                let gap = sentences[j].start_ms.saturating_sub(sentences[j - 1].end_ms);
                if gap > 2500 {
                    break; // 中间有很长的空白，不再延伸
                }
                if gap > 1200 {
                    long_pause_ms += gap;
                }
            }
            text.push_str(&sentences[j].text);
            let dur = (sentences[j].end_ms.saturating_sub(sentences[i].start_ms)) as f64 / 1000.0;
            if dur > max_sec {
                break;
            }
            if dur < min_sec {
                continue;
            }
            let mut score = 0.0;
            let mut reasons = Vec::new();
            let hooks: Vec<&str> = HOOK_WORDS.iter().copied().filter(|w| text.contains(w)).collect();
            if !hooks.is_empty() {
                score += 1.2 * hooks.len().min(4) as f64;
                reasons.push(format!("强调词：{}", hooks.iter().take(4).copied().collect::<Vec<_>>().join("、")));
            }
            let qe = text.chars().filter(|c| matches!(c, '？' | '?' | '！' | '!')).count();
            if qe > 0 {
                score += 0.8 * qe.min(4) as f64;
                reasons.push(format!("{qe} 处问句 / 感叹"));
            }
            let digits = text.chars().filter(|c| c.is_ascii_digit()).count()
                + ["第一", "第二", "第三", "首先", "其次", "最后"].iter().filter(|w| text.contains(*w)).count();
            if digits > 0 {
                score += (digits as f64 / dur * 30.0).min(2.0);
                reasons.push("含具体数字 / 条理".into());
            }
            if let Some(env) = envelope {
                let lift = env.mean_db(sentences[i].start_ms, sentences[j].end_ms) - median_db;
                if lift > 1.5 {
                    score += (lift / 3.0).min(1.5) as f64;
                    reasons.push(format!("语气更强（高于整体 {lift:.1} dB）"));
                }
            }
            let rate = text.chars().filter(|c| !c.is_whitespace() && !c.is_ascii_punctuation()).count() as f64 / dur;
            if (3.5..=6.5).contains(&rate) {
                score += 0.5;
            } else if rate < 2.5 {
                score -= 0.8;
                reasons.push("语速偏慢".into());
            }
            if clean_start && ends_sentence(&sentences[j].text) {
                score += 1.0;
                reasons.push("完整的一段话".into());
            } else if !clean_start {
                score -= 1.0;
            }
            if long_pause_ms > 0 {
                score -= long_pause_ms as f64 / 1000.0 * 0.5;
                reasons.push(format!("内部有 {:.1}s 长停顿", long_pause_ms as f64 / 1000.0));
            }
            scored.push((score, i, j, reasons));
        }
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut picked: Vec<HighlightCandidate> = Vec::new();
    let mut used: Vec<(u64, u64)> = Vec::new();
    for (score, i, j, reasons) in scored {
        if picked.len() >= count {
            break;
        }
        let (s, e) = (sentences[i].start_ms, sentences[j].end_ms);
        if used.iter().any(|&(us, ue)| s < ue && e > us) {
            continue;
        }
        used.push((s, e));
        let text: String = sentences[i..=j].iter().map(|x| x.text.as_str()).collect();
        let mut sp: Vec<String> = Vec::new();
        if let Some(spans) = speakers {
            for x in &sentences[i..=j] {
                if let Some(who) = speaker_at(spans, (x.start_ms + x.end_ms) / 2) {
                    if !sp.iter().any(|v| v == who) {
                        sp.push(who.to_string());
                    }
                }
            }
        }
        picked.push(HighlightCandidate {
            rank: picked.len() + 1,
            start_sec: s as f64 / 1000.0,
            end_sec: e as f64 / 1000.0,
            duration_sec: ((e - s) as f64 / 1000.0 * 10.0).round() / 10.0,
            score: (score * 100.0).round() / 100.0,
            reasons,
            text: text.chars().take(160).collect(),
            speakers: sp,
        });
    }
    picked
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(start: u64, end: u64, text: &str) -> Sentence {
        Sentence { start_ms: start, end_ms: end, text: text.into() }
    }

    #[test]
    fn ranks_hooky_complete_passages_first_without_overlap() {
        let sentences = vec![
            s(0, 4000, "今天天气还可以。"),
            s(4200, 8000, "我们随便聊聊。"),
            s(8300, 12000, "嗯然后就是那个。"),
            s(12500, 17000, "很多人问我为什么剪辑这么快？"),
            s(17200, 22000, "其实最重要的秘诀只有三个。"),
            s(22200, 27000, "第一，一定要先删口误。"),
            s(27200, 31000, "第二，记住保留换气！"),
            s(31500, 36000, "好吧就先这样。"),
            s(36200, 40000, "下次再说。"),
        ];
        let hs = find_highlights(&sentences, None, None, 10.0, 25.0, 2);
        assert!(!hs.is_empty());
        let top = &hs[0];
        assert!(top.start_sec >= 12.0 && top.end_sec <= 31.5, "应选中「为什么…秘诀…第一第二」这段: {top:?}");
        assert!(top.reasons.iter().any(|r| r.contains("强调词")));
        assert!(top.reasons.iter().any(|r| r.contains("完整")));
        if hs.len() > 1 {
            assert!(hs[1].end_sec <= top.start_sec || hs[1].start_sec >= top.end_sec, "候选不重叠");
        }
        // 时长约束
        assert!(hs.iter().all(|h| h.duration_sec >= 10.0 && h.duration_sec <= 25.0));
    }

    #[test]
    fn speaker_lookup() {
        let spans = vec![
            SpeakerSpan { start_ms: 0, end_ms: 1000, speaker: "S1".into() },
            SpeakerSpan { start_ms: 1200, end_ms: 3000, speaker: "S2".into() },
        ];
        assert_eq!(speaker_at(&spans, 500), Some("S1"));
        assert_eq!(speaker_at(&spans, 2000), Some("S2"));
        assert_eq!(speaker_at(&spans, 1100), Some("S2"), "落在空隙取最近的分段");
    }
}
