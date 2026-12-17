//! 标准 SRT 字幕解析、格式化与时间轴帧转换

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CaptionCue {
    pub id: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

impl CaptionCue {
    pub fn start_frame(&self, fps: u32) -> i64 {
        ((self.start_ms as f64) * (fps.max(1) as f64) / 1000.0).round() as i64
    }

    pub fn duration_frames(&self, fps: u32) -> i64 {
        let s = self.start_frame(fps);
        let e = ((self.end_ms as f64) * (fps.max(1) as f64) / 1000.0).round() as i64;
        (e - s).max(1)
    }
}

fn parse_srt_timestamp_ms(raw: &str) -> Option<u64> {
    let trimmed = raw.trim().replace('.', ",");
    let (hms, ms_str) = trimmed.split_once(',')?;
    let mut parts = hms.split(':');
    let h: u64 = parts.next()?.trim().parse().ok()?;
    let m: u64 = parts.next()?.trim().parse().ok()?;
    let s: u64 = parts.next()?.trim().parse().ok()?;
    let ms_norm = format!("{:0<3}", ms_str.trim());
    let ms: u64 = ms_norm.get(0..3)?.parse().ok()?;
    Some(((h * 3600 + m * 60 + s) * 1000) + ms)
}

fn format_srt_timestamp(ms: u64) -> String {
    let milli = ms % 1000;
    let total_sec = ms / 1000;
    let sec = total_sec % 60;
    let min = (total_sec / 60) % 60;
    let hour = total_sec / 3600;
    format!("{hour:02}:{min:02}:{sec:02},{milli:03}")
}

/// 解析标准 SRT 文本为 CaptionCue 列表（兼容 UTF-8 BOM、CRLF 与多行字幕）
pub fn parse_srt(input: &str) -> Vec<CaptionCue> {
    let cleaned = input
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut cues = Vec::new();
    let mut idx = 1_usize;

    for block in cleaned.split("\n\n") {
        let lines: Vec<&str> = block
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if lines.is_empty() {
            continue;
        }
        let Some(time_line_idx) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let Some((start_raw, end_raw)) = lines[time_line_idx].split_once("-->") else {
            continue;
        };
        let Some(start_ms) = parse_srt_timestamp_ms(start_raw) else {
            continue;
        };
        let Some(end_ms) = parse_srt_timestamp_ms(end_raw.split_whitespace().next().unwrap_or(end_raw)) else {
            continue;
        };
        if end_ms <= start_ms {
            continue;
        }
        let text = lines[time_line_idx + 1..].join("\n").trim().to_string();
        if text.is_empty() {
            continue;
        }
        cues.push(CaptionCue {
            id: format!("cue_{idx}"),
            start_ms,
            end_ms,
            text,
        });
        idx += 1;
    }

    cues
}

/// 将 CaptionCue 列表序列化为标准 SRT 文本
pub fn format_srt(cues: &[CaptionCue]) -> String {
    let mut sorted = cues.to_vec();
    sorted.sort_by_key(|c| (c.start_ms, c.end_ms));

    let mut out = String::new();
    for (i, cue) in sorted.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n",
            i + 1,
            format_srt_timestamp(cue.start_ms),
            format_srt_timestamp(cue.end_ms),
            cue.text.trim()
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srt_parse_and_format_roundtrip() {
        let raw = "\u{feff}1\r\n00:00:01,250 --> 00:00:03,800\r\n你好 OpenCut\r\n第二行字幕\r\n\r\n2\r\n00:00:04.000 --> 00:00:06.500\r\nRust GPU 渲染\r\n";
        let cues = parse_srt(raw);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].start_ms, 1250);
        assert_eq!(cues[0].end_ms, 3800);
        assert_eq!(cues[0].text, "你好 OpenCut\n第二行字幕");
        assert_eq!(cues[1].start_frame(30), 120);

        let serialized = format_srt(&cues);
        let reparsed = parse_srt(&serialized);
        assert_eq!(reparsed.len(), 2);
        assert_eq!(reparsed[0].text, cues[0].text);
        assert_eq!(reparsed[1].end_ms, 6500);
    }
}
