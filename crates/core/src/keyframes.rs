//! 变换关键帧与镜头缩放预设。
//!
//! 关键帧按属性独立记录，帧号相对片段开头；无关键帧的属性取 `ClipTransform` 的静态值。
//! 导出 / wgpu 精绘 / 前端 DOM 预览共用同一套求值规则（前端 `editor/keyframes.ts` 为镜像实现）。

use crate::ClipTransform;
use serde::{Deserialize, Serialize};

/// 可动画的属性
pub const KEYFRAME_PROPS: &[&str] = &["x", "y", "scale", "rotation", "opacity"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TransformKeyframe {
    /// 相对片段开头的帧号
    pub frame: i64,
    /// x | y | scale（等比，同时作用于 scaleX / scaleY）| rotation | opacity
    pub prop: String,
    pub value: f32,
    /// 从本关键帧到下一关键帧的缓动：linear | ease | ease-out | hold
    #[serde(default = "default_easing")]
    pub easing: String,
}

fn default_easing() -> String {
    "ease".into()
}

fn ease(kind: &str, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    match kind {
        "linear" => t,
        "hold" => 0.0,
        "ease-out" => 1.0 - (1.0 - t) * (1.0 - t),
        _ => t * t * (3.0 - 2.0 * t),
    }
}

/// 求某属性在 `local_frame` 的关键帧值；该属性没有关键帧时返回 None
pub fn eval_prop(keys: &[TransformKeyframe], prop: &str, local_frame: f32) -> Option<f32> {
    let mut ks: Vec<&TransformKeyframe> = keys.iter().filter(|k| k.prop == prop).collect();
    if ks.is_empty() {
        return None;
    }
    ks.sort_by_key(|k| k.frame);
    if local_frame <= ks[0].frame as f32 {
        return Some(ks[0].value);
    }
    for pair in ks.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if local_frame < b.frame as f32 {
            let span = (b.frame - a.frame).max(1) as f32;
            let t = ease(&a.easing, (local_frame - a.frame as f32) / span);
            return Some(a.value + (b.value - a.value) * t);
        }
    }
    Some(ks[ks.len() - 1].value)
}

impl ClipTransform {
    /// 片段内第 `local_frame` 帧的实际变换（关键帧已求值，返回值不含关键帧）
    pub fn at(&self, local_frame: f32) -> ClipTransform {
        let k = &self.keyframes;
        let mut out = ClipTransform {
            keyframes: Vec::new(),
            ..self.clone()
        };
        if k.is_empty() {
            return out;
        }
        if let Some(v) = eval_prop(k, "x", local_frame) {
            out.x = v;
        }
        if let Some(v) = eval_prop(k, "y", local_frame) {
            out.y = v;
        }
        if let Some(v) = eval_prop(k, "scale", local_frame) {
            out.scale_x = v;
            out.scale_y = v;
        }
        if let Some(v) = eval_prop(k, "rotation", local_frame) {
            out.rotation = v;
        }
        if let Some(v) = eval_prop(k, "opacity", local_frame) {
            out.opacity = v.clamp(0.0, 1.0);
        }
        out
    }

    /// 在片段内第 `at_local` 帧处拆分关键帧：左段保留之前的，右段平移到新的帧 0；
    /// 两侧在拆分点各补一个当前值关键帧，保证拆分后画面连续
    pub fn split_keyframes(&self, at_local: i64) -> (Vec<TransformKeyframe>, Vec<TransformKeyframe>) {
        if self.keyframes.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let mut left = Vec::new();
        let mut right = Vec::new();
        for prop in KEYFRAME_PROPS {
            let Some(v) = eval_prop(&self.keyframes, prop, at_local as f32) else {
                continue;
            };
            let easing = self
                .keyframes
                .iter()
                .filter(|k| k.prop == *prop && k.frame <= at_local)
                .max_by_key(|k| k.frame)
                .map(|k| k.easing.clone())
                .unwrap_or_else(default_easing);
            for k in self.keyframes.iter().filter(|k| k.prop == *prop) {
                if k.frame < at_local {
                    left.push(k.clone());
                } else if k.frame > at_local {
                    right.push(TransformKeyframe { frame: k.frame - at_local, ..k.clone() });
                }
            }
            left.push(TransformKeyframe { frame: at_local, prop: prop.to_string(), value: v, easing: easing.clone() });
            right.push(TransformKeyframe { frame: 0, prop: prop.to_string(), value: v, easing });
        }
        (left, right)
    }

    /// 片段开头被裁掉 `delta` 帧（delta>0）或向左延伸（delta<0）时，关键帧跟随内容平移
    pub fn shift_keyframes(&mut self, delta: i64) {
        for k in &mut self.keyframes {
            k.frame -= delta;
        }
    }
}

/// 镜头缩放预设
pub const ZOOM_PRESETS: &[&str] = &["punch-in", "slow-zoom-in", "slow-zoom-out", "push-in-fast", "reset"];

/// 生成缩放预设后的变换。`amount` 为放大比例（0.12 = 放大 12%），`anchor` 为画面上保持不动的点（0~1）。
/// 预设相对片段原有的静态变换叠加；会替换已有的 x / y / scale 关键帧。
pub fn apply_zoom_preset(
    base: &ClipTransform,
    preset: &str,
    duration_frames: i64,
    amount: f32,
    anchor: (f32, f32),
) -> Result<ClipTransform, String> {
    let mut out = base.clone();
    out.keyframes.retain(|k| !matches!(k.prop.as_str(), "x" | "y" | "scale"));
    let base_scale = (base.scale_x + base.scale_y) / 2.0;
    // 以 anchor 为中心缩放 k 倍时所需的平移（百分比）：t = (a - 0.5)(1 - k)
    let at_zoom = |k: f32| -> (f32, f32, f32) {
        (
            base.x + 100.0 * (anchor.0 - 0.5) * (1.0 - k),
            base.y + 100.0 * (anchor.1 - 0.5) * (1.0 - k),
            base_scale * k,
        )
    };
    let key = |frame: i64, prop: &str, value: f32, easing: &str| TransformKeyframe {
        frame,
        prop: prop.into(),
        value,
        easing: easing.into(),
    };
    let last = (duration_frames - 1).max(1);
    let push_anim = |out: &mut ClipTransform, f0: i64, k0: f32, f1: i64, k1: f32, easing: &str| {
        let (x0, y0, s0) = at_zoom(k0);
        let (x1, y1, s1) = at_zoom(k1);
        for (prop, v0, v1) in [("x", x0, x1), ("y", y0, y1), ("scale", s0, s1)] {
            out.keyframes.push(key(f0, prop, v0, easing));
            out.keyframes.push(key(f1, prop, v1, easing));
        }
    };
    let k = 1.0 + amount.clamp(0.0, 1.0);
    match preset {
        "punch-in" => {
            let (x, y, s) = at_zoom(k);
            out.x = x;
            out.y = y;
            out.scale_x = s;
            out.scale_y = s;
        }
        "slow-zoom-in" => push_anim(&mut out, 0, 1.0, last, k, "ease"),
        "slow-zoom-out" => push_anim(&mut out, 0, k, last, 1.0, "ease"),
        "push-in-fast" => push_anim(&mut out, 0, 1.0, 8.min(last), k, "ease-out"),
        "reset" => {
            out.x = 0.0;
            out.y = 0.0;
            out.scale_x = 1.0;
            out.scale_y = 1.0;
        }
        other => {
            return Err(format!("不支持的缩放预设 {other}，可选: {}", ZOOM_PRESETS.join(" / ")));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyframes_interpolate_with_easing_and_hold_ends() {
        let mut t = ClipTransform::default();
        t.keyframes = vec![
            TransformKeyframe { frame: 10, prop: "scale".into(), value: 1.0, easing: "linear".into() },
            TransformKeyframe { frame: 20, prop: "scale".into(), value: 2.0, easing: "linear".into() },
        ];
        assert_eq!(t.at(0.0).scale_x, 1.0);
        assert!((t.at(15.0).scale_y - 1.5).abs() < 1e-6);
        assert_eq!(t.at(30.0).scale_x, 2.0);
        assert!(t.at(15.0).keyframes.is_empty());
        t.keyframes[0].easing = "ease".into();
        assert!((t.at(15.0).scale_x - 1.5).abs() < 1e-6, "smoothstep 中点也是 0.5");
        assert!(t.at(12.0).scale_x < 1.2, "ease 起步更慢");
    }

    #[test]
    fn split_keeps_animation_continuous() {
        let base = ClipTransform::default();
        let t = apply_zoom_preset(&base, "slow-zoom-in", 101, 0.1, (0.5, 0.4)).unwrap();
        let before = t.at(40.0);
        let (left, right) = t.split_keyframes(40);
        let l = ClipTransform { keyframes: left, ..t.clone() };
        let r = ClipTransform { keyframes: right, ..t.clone() };
        assert!((l.at(40.0).scale_x - before.scale_x).abs() < 1e-5);
        assert!((r.at(0.0).scale_x - before.scale_x).abs() < 1e-5);
        assert!((r.at(60.0).scale_x - t.at(100.0).scale_x).abs() < 1e-5);
    }

    #[test]
    fn zoom_keeps_anchor_fixed() {
        // 锚点 (0.5, 0.4)：放大后该点在画面上的位置不变。画面坐标 uv = (p - 0.5)·s + 0.5 + t
        let t = apply_zoom_preset(&ClipTransform::default(), "punch-in", 60, 0.15, (0.5, 0.4)).unwrap();
        let uv_y = (0.4 - 0.5) * t.scale_y + 0.5 + t.y / 100.0;
        assert!((uv_y - 0.4).abs() < 1e-5, "锚点应保持不动: {uv_y}");
        assert!((t.scale_x - 1.15).abs() < 1e-6);
        assert!(apply_zoom_preset(&t, "spin", 60, 0.1, (0.5, 0.5)).is_err());
        let reset = apply_zoom_preset(&t, "reset", 60, 0.0, (0.5, 0.5)).unwrap();
        assert_eq!((reset.x, reset.y, reset.scale_x), (0.0, 0.0, 1.0));
    }
}
