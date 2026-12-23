//! 自动字幕断句：把一串带时间的字分成一条条字幕。
//!
//! 按整段求总代价最小的断法，而不是凑够字数就断：优先断在句末、逗号、停顿、剪辑切点，其次是词与词之间；
//! 不拆词，标点跟着前面的字走，尽量不留一两个字或一闪而过的字幕。

use crate::script_editor::join_words;
use jieba_rs::Jieba;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::OnceLock;

/// 一条字幕的最大宽度（汉字 = 1，字母数字 = 0.5）
const MAX_WIDTH: f32 = 18.0;
/// 自动字幕至少显示多久（后面有空位时补足）
pub const MIN_SHOW_SEC: f64 = 0.6;

#[derive(Debug, Clone)]
pub struct CaptionToken {
    pub text: String,
    pub start_frame: i64,
    pub end_frame: i64,
    /// 与前一个字之间是剪辑切点
    pub cut_before: bool,
}

/// 汉字、全角标点等宽字符算 1，其余算 0.5
pub fn text_width(text: &str) -> f32 {
    text.chars().map(|c| if (c as u32) >= 0x2E80 { 1.0 } else { 0.5 }).sum()
}

fn is_strong(c: char) -> bool {
    matches!(c, '。' | '！' | '？' | '…' | '.' | '!' | '?')
}

/// 只能跟在前一个字后面、不能放在行首的标点
fn is_trailing_punct(c: char) -> bool {
    is_strong(c) || matches!(c, '，' | '、' | '；' | '：' | ',' | ';' | ':' | '”' | '’' | '》' | '）' | ')' | '】')
}

/// 拆出开头的标点：(标点, 剩下的文字)
pub fn split_leading_punct(text: &str) -> (&str, &str) {
    let t = text.trim();
    let at = t.find(|c: char| !is_trailing_punct(c) && !c.is_whitespace()).unwrap_or(t.len());
    (t[..at].trim(), &t[at..])
}

fn jieba() -> &'static Jieba {
    static J: OnceLock<Jieba> = OnceLock::new();
    J.get_or_init(Jieba::new)
}

/// 哪些字的前面正好是词的开头
fn word_starts(tokens: &[CaptionToken]) -> Vec<bool> {
    let full: String = tokens.iter().map(|t| t.text.trim()).collect();
    let mut starts = HashSet::new();
    let mut at = 0;
    for w in jieba().cut(&full, true) {
        starts.insert(at);
        at += w.word.len();
    }
    let mut at = 0;
    tokens
        .iter()
        .map(|t| {
            let ok = starts.contains(&at);
            at += t.text.trim().len();
            ok
        })
        .collect()
}

/// 一段连续说话 → 每条字幕包含的字的范围
pub fn plan_lines(tokens: &[CaptionToken], fps: f64) -> Vec<Range<usize>> {
    let n = tokens.len();
    if n == 0 {
        return Vec::new();
    }
    let starts = word_starts(tokens);
    // 断在第 j 个字之前的代价
    let break_cost: Vec<f32> = (0..=n)
        .map(|j| {
            if j == 0 || j == n {
                return 0.0;
            }
            let (prev, next) = (&tokens[j - 1], &tokens[j]);
            let last = prev.text.trim().chars().last().unwrap_or(' ');
            if is_strong(last) || next.cut_before {
                return 0.0;
            }
            if is_trailing_punct(last) {
                return 1.0;
            }
            if !starts[j] {
                return 40.0;
            }
            let pause = (next.start_frame - prev.end_frame) as f64 / fps >= 0.2;
            // 「的 / 了 / 吗」这类字属于前面的话，不放在行首；「我 / 就 / 把」之后话还没说完，不放在行尾
            let clings = matches!(next.text.trim(), "的" | "了" | "吗" | "呢" | "吧" | "啊" | "呀" | "嘛" | "着" | "过" | "地" | "得" | "们");
            let dangling = matches!(prev.text.trim(), "我" | "你" | "他" | "她" | "就" | "把" | "被" | "是" | "在" | "和" | "跟" | "不" | "很" | "这" | "那" | "一");
            (if pause { 2.0 } else { 6.0 }) + if clings { 5.0 } else { 0.0 } + if dangling { 3.0 } else { 0.0 }
        })
        .collect();

    let mut best = vec![f32::INFINITY; n + 1];
    let mut from = vec![0usize; n + 1];
    best[0] = 0.0;
    for i in 0..n {
        let mut inner = 0.0;
        for j in i + 1..=n {
            if j - i > 1 {
                let k = j - 1;
                if tokens[k].cut_before {
                    inner += 7.0;
                }
                if tokens[k - 1].text.trim().chars().last().is_some_and(is_strong) {
                    inner += 6.0;
                }
            }
            let words: Vec<&str> = tokens[i..j].iter().map(|t| t.text.as_str()).collect();
            let width = text_width(&join_words(&words));
            if width > MAX_WIDTH && j - i > 1 {
                break;
            }
            let secs = (tokens[j - 1].end_frame - tokens[i].start_frame) as f64 / fps;
            let short = if width < 4.0 { (4.0 - width) * 4.0 } else if width < 6.0 { 1.0 } else { 0.0 };
            let flash = if secs < 0.5 { 5.0 } else { 0.0 };
            let cost = best[i] + 4.0 + short + flash + inner + (MAX_WIDTH - width).max(0.0) / 12.0 + break_cost[j];
            if cost < best[j] {
                best[j] = cost;
                from[j] = i;
            }
        }
    }
    let mut out = Vec::new();
    let mut j = n;
    while j > 0 {
        out.push(from[j]..j);
        j = from[j];
    }
    out.reverse();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars(text: &str) -> Vec<CaptionToken> {
        text.chars()
            .enumerate()
            .map(|(i, c)| CaptionToken { text: c.to_string(), start_frame: i as i64 * 6, end_frame: i as i64 * 6 + 6, cut_before: false })
            .collect()
    }
    fn lines(tokens: &[CaptionToken]) -> Vec<String> {
        plan_lines(tokens, 30.0).into_iter().map(|r| tokens[r].iter().map(|t| t.text.as_str()).collect()).collect()
    }

    #[test]
    fn does_not_split_words_or_start_with_particles() {
        for text in [
            "面就被我聊着聊着他就不了技术了这些就变成聊业务了然后他就让我去当产品经理",
            "我们今天主要来介绍一下人工智能在视频剪辑里面的实际应用以及常见的问题",
        ] {
            let got = lines(&chars(text));
            assert_eq!(got.concat(), text);
            let words: Vec<String> = jieba().cut(text, true).iter().map(|w| w.word.to_string()).collect();
            let mut ends = HashSet::from([0]);
            let mut at = 0;
            for w in &words {
                at += w.len();
                ends.insert(at);
            }
            let mut at = 0;
            for l in &got {
                assert!(ends.contains(&at), "拆开了词: {got:?}");
                assert!((4.0..=18.0).contains(&text_width(l)), "{got:?}");
                assert!(!l.starts_with(['的', '了', '吗']), "{got:?}");
                at += l.len();
            }
        }
    }

    #[test]
    fn prefers_sentence_ends_and_keeps_orphans_with_their_neighbours() {
        assert_eq!(lines(&chars("今天的天气真不错。我们一起出去走走吧。")), ["今天的天气真不错。", "我们一起出去走走吧。"]);
        // 切点前只剩两个字：并到下一条，不单独闪一下
        let mut t = chars("我们一起出去走走吧");
        t[1].cut_before = true;
        assert_eq!(lines(&t), ["我们一起出去走走吧"]);
        // 切点两侧都够长：仍在切点断开
        let mut t = chars("今天的天气真不错我们一起出去走走吧");
        t[8].cut_before = true;
        assert_eq!(lines(&t), ["今天的天气真不错", "我们一起出去走走吧"]);
    }

    #[test]
    fn long_english_counts_by_width() {
        let t: Vec<CaptionToken> = "this is a fairly long english sentence for checking"
            .split(' ')
            .enumerate()
            .map(|(i, w)| CaptionToken { text: w.into(), start_frame: i as i64 * 9, end_frame: i as i64 * 9 + 9, cut_before: false })
            .collect();
        let got = plan_lines(&t, 30.0);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(split_leading_punct("，然后"), ("，", "然后"));
        assert_eq!(split_leading_punct("。"), ("。", ""));
    }
}
