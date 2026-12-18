//! 字幕样式（作用于 C1 字幕轨的全部字幕）与预设

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CaptionStyle {
    /// 预设名（仅用于界面回显）
    #[serde(default = "default_preset")]
    pub preset: String,
    /// 字号 = 画面高度 × font_scale
    #[serde(default = "default_font_scale")]
    pub font_scale: f32,
    /// 文字颜色 #RRGGBB / #RRGGBBAA
    #[serde(default = "default_color")]
    pub color: String,
    /// 外描边颜色
    #[serde(default = "default_stroke_color")]
    pub stroke_color: String,
    /// 外描边粗细 = 字号 × stroke_width（0 = 无描边）
    #[serde(default)]
    pub stroke_width: f32,
    /// 背景框颜色（含透明度），None = 无背景框
    #[serde(default)]
    pub background: Option<String>,
    #[serde(default = "default_true")]
    pub bold: bool,
    /// 轻微投影
    #[serde(default = "default_true")]
    pub shadow: bool,
    /// 字幕块垂直中心位置（0 = 顶，1 = 底）
    #[serde(default = "default_position_y")]
    pub position_y: f32,
    /// 字幕最大宽度（占画面宽度比例）
    #[serde(default = "default_max_width")]
    pub max_width: f32,
}

fn default_preset() -> String {
    "boxed".into()
}
fn default_font_scale() -> f32 {
    0.058
}
fn default_color() -> String {
    "#FFFFFF".into()
}
fn default_stroke_color() -> String {
    "#000000".into()
}
fn default_true() -> bool {
    true
}
fn default_position_y() -> f32 {
    0.86
}
fn default_max_width() -> f32 {
    0.84
}

impl Default for CaptionStyle {
    fn default() -> Self {
        caption_preset("boxed").expect("boxed preset")
    }
}

/// 字幕样式预设
pub const CAPTION_PRESETS: &[&str] = &["clean", "boxed", "bold-yellow", "minimal", "big-center"];

pub fn caption_preset(name: &str) -> Option<CaptionStyle> {
    let base = CaptionStyle {
        preset: name.to_string(),
        font_scale: default_font_scale(),
        color: default_color(),
        stroke_color: default_stroke_color(),
        stroke_width: 0.0,
        background: None,
        bold: true,
        shadow: true,
        position_y: default_position_y(),
        max_width: default_max_width(),
    };
    Some(match name {
        // 简洁描边：白字黑描边，无底框（最通用）
        "clean" => CaptionStyle { stroke_width: 0.12, ..base },
        // 底框：白字 + 半透明深色底框
        "boxed" => CaptionStyle { background: Some("#080A10B2".into()), ..base },
        // 醒目黄字：综艺 / 口播强调
        "bold-yellow" => CaptionStyle { color: "#FFD400".into(), stroke_width: 0.14, ..base },
        // 极简：细字、小号、仅投影
        "minimal" => CaptionStyle { font_scale: 0.046, bold: false, ..base },
        // 短视频大字：更大、位置偏上，避开平台底部按钮 / 文案区
        "big-center" => CaptionStyle { font_scale: 0.07, stroke_width: 0.14, position_y: 0.72, ..base },
        _ => return None,
    })
}

/// 解析 #RRGGBB / #RRGGBBAA，失败返回 None
pub fn parse_hex_color(s: &str) -> Option<[u8; 4]> {
    let h = s.trim().trim_start_matches('#');
    let byte = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    match h.len() {
        6 => Some([byte(0)?, byte(2)?, byte(4)?, 255]),
        8 => Some([byte(0)?, byte(2)?, byte(4)?, byte(6)?]),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_and_colors() {
        for p in CAPTION_PRESETS {
            assert!(caption_preset(p).is_some(), "{p}");
        }
        assert!(caption_preset("nope").is_none());
        assert_eq!(parse_hex_color("#FFD400"), Some([255, 212, 0, 255]));
        assert_eq!(parse_hex_color("080A10B2"), Some([8, 10, 16, 178]));
        assert_eq!(parse_hex_color("#12"), None);
        // 旧工程没有 captionStyle 字段时取默认（底框）样式，与原来的字幕外观一致
        let d = CaptionStyle::default();
        assert_eq!((d.preset.as_str(), d.background.as_deref()), ("boxed", Some("#080A10B2")));
    }
}
