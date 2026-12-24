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

/// 竖屏画布更窄：同样按画面高度取字号会把一句话折成三行，字号按比例收小
const PORTRAIT_FONT_RATIO: f32 = 0.7;
/// 竖屏默认位置上移：抖音等平台的账号、文案会盖住画面最下面约五分之一
const PORTRAIT_POSITION_Y: f32 = 0.74;

/// 按画布横竖取预设
pub fn caption_preset_for(name: &str, portrait: bool) -> Option<CaptionStyle> {
    let mut style = caption_preset(name)?;
    if portrait {
        style.font_scale *= PORTRAIT_FONT_RATIO;
        style.position_y = style.position_y.min(PORTRAIT_POSITION_Y);
    }
    Some(style)
}

impl CaptionStyle {
    /// 画布横竖变化时换成对应的默认字号与位置；手动改过的不动
    pub fn follow_orientation(&mut self, was_portrait: bool, portrait: bool) {
        let preset = |p: bool| caption_preset_for(&self.preset, p);
        if let (Some(old), Some(new)) = (preset(was_portrait), preset(portrait)) {
            if (self.font_scale - old.font_scale).abs() < 0.0005 {
                self.font_scale = new.font_scale;
            }
            if (self.position_y - old.position_y).abs() < 0.0005 {
                self.position_y = new.position_y;
            }
        }
    }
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
    fn default_font_size_follows_the_canvas_orientation() {
        let mut style = CaptionStyle::default();
        style.follow_orientation(false, true);
        assert_eq!(style, caption_preset_for("boxed", true).unwrap());
        style.follow_orientation(true, false);
        assert!((style.font_scale - 0.058).abs() < 1e-6);
        assert!((style.position_y - 0.86).abs() < 1e-6);
        (style.font_scale, style.position_y) = (0.05, 0.5);
        style.follow_orientation(false, true);
        assert_eq!((style.font_scale, style.position_y), (0.05, 0.5), "手动改过的字号与位置不动");
    }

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
