//! 变换关键帧与镜头缩放预设。
//!
//! 关键帧按属性独立记录，帧号相对片段开头；无关键帧的属性取 `ClipTransform` 的静态值。
//! 导出 / wgpu 精绘 / 前端 DOM 预览共用同一套求值规则（前端 `editor/keyframes.ts` 为镜像实现）。

use crate::{ClipFilters, ClipTransform, TimelineItem};
use serde::{Deserialize, Serialize};

/// 可动画的属性（画面变换 + 调色 + 音量；关键帧统一存放在 `ClipTransform.keyframes`）
pub const KEYFRAME_PROPS: &[&str] = &["x", "y", "scale", "rotation", "opacity", "brightness", "contrast", "saturation", "volume", "speed"];

/// 变速曲线的速度范围（相对片段基础倍速）
pub const SPEED_MIN: f32 = 0.1;
pub const SPEED_MAX: f32 = 10.0;

/// 片段源时间映射：片段内第 t 帧（时间轴帧）对应源上偏离入点多少源帧。
/// 无速度曲线时为 t × 基础倍速；有曲线时对 基础倍速 × 速度(t) 积分（按帧梯形累加，帧内线性插值）。
#[derive(Debug, Clone)]
pub struct SpeedMap {
    base: f64,
    /// cumulative[i] = 片段第 i 帧开头对应的源帧偏移；None 表示匀速
    cumulative: Option<Vec<f64>>,
}

impl SpeedMap {
    pub fn new(item: &TimelineItem) -> Self {
        let base = item.playback_rate.max(0.05);
        let mut keys: Vec<TransformKeyframe> =
            item.transform.keyframes.iter().filter(|k| k.prop == "speed").cloned().collect();
        if keys.is_empty() {
            return Self { base, cumulative: None };
        }
        keys.sort_by_key(|k| k.frame);
        let n = item.duration_in_frames.max(1) as usize;
        let speed = |f: f64| eval_prop(&keys, "speed", f as f32).unwrap_or(1.0).clamp(SPEED_MIN, SPEED_MAX) as f64;
        let mut cumulative = Vec::with_capacity(n + 2);
        let mut acc = 0.0;
        cumulative.push(0.0);
        for i in 0..=n {
            acc += (speed(i as f64) + speed(i as f64 + 1.0)) * 0.5 * base;
            cumulative.push(acc);
        }
        Self { base, cumulative: Some(cumulative) }
    }

    pub fn is_variable(&self) -> bool {
        self.cumulative.is_some()
    }

    /// 片段内第 `local`（可为小数 / 负数 / 超出时长）帧对应的源帧偏移
    pub fn src_offset(&self, local: f64) -> f64 {
        let Some(c) = &self.cumulative else {
            return local * self.base;
        };
        if local <= 0.0 {
            // 片段开头之前（交叉淡化余量）：按开头的速度外推
            return local * (c[1] - c[0]);
        }
        let last = c.len() - 1;
        if local >= last as f64 {
            return c[last] + (local - last as f64) * (c[last] - c[last - 1]);
        }
        let i = local.floor() as usize;
        c[i] + (local - i as f64) * (c[i + 1] - c[i])
    }

    /// `src_offset` 的反函数：源帧偏移（可为负 / 超出片段）→ 片段内帧位置
    pub fn local_at(&self, src_offset: f64) -> f64 {
        let Some(c) = &self.cumulative else {
            return src_offset / self.base;
        };
        let last = c.len() - 1;
        if src_offset <= 0.0 {
            return src_offset / (c[1] - c[0]);
        }
        if src_offset >= c[last] {
            return last as f64 + (src_offset - c[last]) / (c[last] - c[last - 1]);
        }
        let i = c.partition_point(|v| *v <= src_offset) - 1;
        i as f64 + (src_offset - c[i]) / (c[i + 1] - c[i])
    }

    /// 片段内第 `local` 帧的瞬时倍速（源帧 / 时间轴帧）
    pub fn rate_at(&self, local: f64) -> f64 {
        match &self.cumulative {
            None => self.base,
            Some(c) => {
                let i = (local.max(0.0).floor() as usize).min(c.len() - 2);
                c[i + 1] - c[i]
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TransformKeyframe {
    /// 相对片段开头的帧号
    pub frame: i64,
    /// x | y | scale（等比，同时作用于 scaleX / scaleY）| rotation | opacity
    pub prop: String,
    pub value: f32,
    /// 从本关键帧到下一关键帧的缓动：linear | ease | ease-out | hold | cubic-bezier(x1,y1,x2,y2)
    #[serde(default = "default_easing")]
    pub easing: String,
}

fn default_easing() -> String {
    "ease".into()
}

/// 解析 `cubic-bezier(x1,y1,x2,y2)`（x 限制在 0~1）
pub fn parse_cubic_bezier(kind: &str) -> Option<[f32; 4]> {
    let inner = kind.trim().strip_prefix("cubic-bezier(")?.strip_suffix(')')?;
    let v: Vec<f32> = inner.split(',').filter_map(|x| x.trim().parse().ok()).collect();
    (v.len() == 4).then(|| [v[0].clamp(0.0, 1.0), v[1], v[2].clamp(0.0, 1.0), v[3]])
}

/// 三次贝塞尔缓动（与 CSS 一致）：先按 x 二分求参数，再取 y
fn cubic_bezier(p: [f32; 4], x: f32) -> f32 {
    let bez = |a: f32, b: f32, t: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    for _ in 0..30 {
        let mid = (lo + hi) / 2.0;
        if bez(p[0], p[2], mid) < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    bez(p[1], p[3], (lo + hi) / 2.0)
}

fn ease(kind: &str, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    match kind {
        "linear" => t,
        "hold" => 0.0,
        "ease-out" => 1.0 - (1.0 - t) * (1.0 - t),
        k if k.starts_with("cubic-bezier(") => parse_cubic_bezier(k).map_or(t, |p| cubic_bezier(p, t)),
        _ => t * t * (3.0 - 2.0 * t),
    }
}

/// 缓动曲线只取进度 [t0, t1] 这一段时的等效缓动（曲线都是三次贝塞尔，子段仍是三次贝塞尔）。
/// 子段首尾值几乎相同（如回弹的顶点两侧）无法归一化时返回 None，由调用方采样
fn sub_easing(kind: &str, t0: f64, t1: f64) -> Option<String> {
    if (t0 <= 0.0 && t1 >= 1.0) || kind == "linear" || kind == "hold" {
        return Some(kind.into());
    }
    let c: [f64; 4] = match kind {
        "ease-out" => [1.0 / 3.0, 2.0 / 3.0, 2.0 / 3.0, 1.0],
        k if k.starts_with("cubic-bezier(") => match parse_cubic_bezier(k) {
            Some(p) => p.map(f64::from),
            None => return Some("linear".into()),
        },
        _ => [1.0 / 3.0, 0.0, 2.0 / 3.0, 1.0],
    };
    // 三次贝塞尔的极形式：f(s,s,s) 是曲线上的点，f(s0,s0,s1) / f(s0,s1,s1) 是子段的两个控制点
    let polar = |a: f64, b: f64, u: f64, v: f64, w: f64| {
        a * (u * (1.0 - v) * (1.0 - w) + (1.0 - u) * v * (1.0 - w) + (1.0 - u) * (1.0 - v) * w)
            + b * (u * v * (1.0 - w) + u * (1.0 - v) * w + (1.0 - u) * v * w)
            + u * v * w
    };
    let solve = |x: f64| {
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..50 {
            let mid = (lo + hi) / 2.0;
            if polar(c[0], c[2], mid, mid, mid) < x {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        (lo + hi) / 2.0
    };
    let (s0, s1) = (solve(t0.clamp(0.0, 1.0)), solve(t1.clamp(0.0, 1.0)));
    let point = |u: f64, v: f64, w: f64| (polar(c[0], c[2], u, v, w), polar(c[1], c[3], u, v, w));
    let (a, p1, p2, b) = (point(s0, s0, s0), point(s0, s0, s1), point(s0, s1, s1), point(s1, s1, s1));
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    if dx < 1e-6 || dy.abs() < 1e-2 {
        return None;
    }
    let x = |p: (f64, f64)| ((p.0 - a.0) / dx).clamp(0.0, 1.0);
    let y = |p: (f64, f64)| (p.1 - a.1) / dy;
    Some(format!("cubic-bezier({:.4},{:.4},{:.4},{:.4})", x(p1), y(p1), x(p2), y(p2)))
}

/// 截取片段内 [start, end) 帧对应的关键帧，帧号改为相对 `start`。画面上的值与缓动形状都不变，
/// 超出原片段的部分（start < 0 等）保持首尾值。
pub fn window_keyframes(keys: &[TransformKeyframe], start: i64, end: i64) -> Vec<TransformKeyframe> {
    let mut out = Vec::new();
    for prop in KEYFRAME_PROPS {
        let mut ks: Vec<&TransformKeyframe> = keys.iter().filter(|k| k.prop == *prop).collect();
        if ks.is_empty() {
            continue;
        }
        ks.sort_by_key(|k| k.frame);
        let mut push = |frame: i64, value: f32, easing: String| {
            out.push(TransformKeyframe { frame: frame - start, prop: prop.to_string(), value, easing });
        };
        let value = |f: i64| eval_prop(keys, prop, f as f32).unwrap_or(0.0);
        if ks[0].frame > end {
            push(start, ks[0].value, ks[0].easing.clone());
            continue;
        }
        for (i, a) in ks.iter().enumerate() {
            let Some(b) = ks.get(i + 1) else {
                // 最后一个关键帧之后保持不变
                push(a.frame.max(start), a.value, a.easing.clone());
                break;
            };
            if b.frame <= start && b.frame > a.frame || b.frame < start {
                continue;
            }
            if a.frame > end {
                break;
            }
            let (from, to) = (a.frame.max(start), b.frame.min(end));
            let from_value = if from == a.frame { a.value } else { value(from) };
            if to <= from {
                push(from, from_value, a.easing.clone());
                if to < b.frame {
                    break;
                }
                continue;
            }
            let span = (b.frame - a.frame) as f64;
            let easing = if a.value == b.value {
                Some(a.easing.clone())
            } else {
                sub_easing(&a.easing, (from - a.frame) as f64 / span, (to - a.frame) as f64 / span)
            };
            match easing {
                Some(e) => push(from, from_value, e),
                None => {
                    push(from, from_value, "linear".into());
                    for f in (from + 2..to).step_by(2) {
                        push(f, value(f), "linear".into());
                    }
                }
            }
            if to < b.frame {
                push(to, value(to), "linear".into());
                break;
            }
        }
    }
    out
}

impl ClipFilters {
    /// 片段内第 `local_frame` 帧的调色（亮度 / 对比度 / 饱和度可打关键帧）
    pub fn at(&self, keys: &[TransformKeyframe], local_frame: f32) -> ClipFilters {
        let mut out = self.clone();
        if keys.is_empty() {
            return out;
        }
        if let Some(v) = eval_prop(keys, "brightness", local_frame) {
            out.brightness = v.max(0.0);
        }
        if let Some(v) = eval_prop(keys, "contrast", local_frame) {
            out.contrast = v.max(0.0);
        }
        if let Some(v) = eval_prop(keys, "saturation", local_frame) {
            out.saturation = v.max(0.0);
        }
        out
    }
}

/// 预先排好序的音量关键帧：混音时逐采样求值，避免每个采样都重新筛选排序
pub struct VolumeEnvelope {
    keys: Vec<TransformKeyframe>,
    base: f32,
}

impl VolumeEnvelope {
    pub fn new(item: &TimelineItem) -> Self {
        let mut keys: Vec<TransformKeyframe> =
            item.transform.keyframes.iter().filter(|k| k.prop == "volume").cloned().collect();
        keys.sort_by_key(|k| k.frame);
        Self { keys, base: item.volume }
    }

    pub fn is_animated(&self) -> bool {
        !self.keys.is_empty()
    }

    /// 片段内第 `local_frame`（可为小数）帧的音量
    pub fn at(&self, local_frame: f32) -> f32 {
        if self.keys.is_empty() {
            return self.base;
        }
        // 已按帧排序且全是音量关键帧：二分查找所在区间（复合片段烘焙的关键帧很密）
        let ks = &self.keys;
        if local_frame <= ks[0].frame as f32 {
            return ks[0].value.max(0.0);
        }
        let idx = ks.partition_point(|k| (k.frame as f32) <= local_frame);
        if idx >= ks.len() {
            return ks[ks.len() - 1].value.max(0.0);
        }
        let (a, b) = (&ks[idx - 1], &ks[idx]);
        let span = (b.frame - a.frame).max(1) as f32;
        let t = ease(&a.easing, (local_frame - a.frame as f32) / span);
        (a.value + (b.value - a.value) * t).max(0.0)
    }

    /// 整个片段可能出现的最大音量（判断是否完全静音）
    pub fn max(&self) -> f32 {
        self.keys.iter().map(|k| k.value).fold(self.base, f32::max)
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
            if *prop == "speed" {
                // 速度曲线：切点所在段按原曲线每 4 帧采样成线性关键帧，保持形状与积分（与前端一致）
                let own: Vec<&TransformKeyframe> = self.keyframes.iter().filter(|k| k.prop == "speed").collect();
                let prev = own.iter().filter(|k| k.frame < at_local).map(|k| k.frame).max();
                let next = own.iter().filter(|k| k.frame > at_local).map(|k| k.frame).min();
                if let Some(last) = left.iter_mut().filter(|k| k.prop == "speed").max_by_key(|k| k.frame) {
                    if last.easing != "hold" {
                        last.easing = "linear".into();
                    }
                }
                let sample = |f: i64| eval_prop(&self.keyframes, "speed", f as f32).unwrap_or(v);
                if let Some(p) = prev {
                    let mut f = p + 4;
                    while f < at_local {
                        left.push(TransformKeyframe { frame: f, prop: "speed".into(), value: sample(f), easing: "linear".into() });
                        f += 4;
                    }
                }
                if let Some(n) = next {
                    let mut f = at_local + 4;
                    while f < n {
                        right.push(TransformKeyframe { frame: f - at_local, prop: "speed".into(), value: sample(f), easing: "linear".into() });
                        f += 4;
                    }
                }
                left.push(TransformKeyframe { frame: at_local, prop: "speed".into(), value: v, easing: "linear".into() });
                right.push(TransformKeyframe {
                    frame: 0,
                    prop: "speed".into(),
                    value: v,
                    easing: if next.is_some() { "linear".into() } else { easing },
                });
                continue;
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
    fn speed_map_integrates_the_speed_curve() {
        let mut item: TimelineItem = serde_json::from_value(serde_json::json!({
            "id": "c", "kind": "video", "trackId": "V1", "startFrame": 0, "durationInFrames": 60,
            "srcInFrame": 0, "playbackRate": 1.0, "volume": 1.0, "fadeInFrames": 0, "fadeOutFrames": 0
        }))
        .unwrap();
        // 匀速：基础倍速 1.5
        item.playback_rate = 1.5;
        let m = SpeedMap::new(&item);
        assert!(!m.is_variable());
        assert!((m.src_offset(10.0) - 15.0).abs() < 1e-9);
        // 速度 1 → 3 线性渐变（30 帧内），之后保持 3：前 30 帧平均 2 倍
        item.playback_rate = 1.0;
        item.transform.keyframes = vec![
            TransformKeyframe { frame: 0, prop: "speed".into(), value: 1.0, easing: "linear".into() },
            TransformKeyframe { frame: 30, prop: "speed".into(), value: 3.0, easing: "linear".into() },
        ];
        let m = SpeedMap::new(&item);
        assert!(m.is_variable());
        assert!((m.src_offset(30.0) - 60.0).abs() < 0.2, "{}", m.src_offset(30.0));
        assert!((m.src_offset(60.0) - 150.0).abs() < 0.2, "{}", m.src_offset(60.0));
        assert!((m.rate_at(45.0) - 3.0).abs() < 1e-6);
        assert!(m.src_offset(12.0) < m.src_offset(12.5), "单调递增");
        // 速度被限制在 0.1~10
        item.transform.keyframes[1].value = 100.0;
        assert!(SpeedMap::new(&item).rate_at(50.0) <= SPEED_MAX as f64 + 1e-9);
    }

    #[test]
    fn cubic_bezier_easing_and_filter_keyframes() {
        assert_eq!(parse_cubic_bezier("cubic-bezier(0.42, 0, 0.58, 1)"), Some([0.42, 0.0, 0.58, 1.0]));
        assert!(parse_cubic_bezier("cubic-bezier(1,2)").is_none());
        // 线性贝塞尔 = 线性
        assert!((ease("cubic-bezier(0,0,1,1)", 0.3) - 0.3).abs() < 1e-3);
        // ease-in（0.42,0,1,1）前段慢
        assert!(ease("cubic-bezier(0.42,0,1,1)", 0.25) < 0.1);
        let keys = vec![
            TransformKeyframe { frame: 0, prop: "brightness".into(), value: 1.0, easing: "linear".into() },
            TransformKeyframe { frame: 10, prop: "brightness".into(), value: 2.0, easing: "linear".into() },
        ];
        let f = ClipFilters { brightness: 1.0, contrast: 1.0, saturation: 1.0, blur: 0.0, lut_path: None, lut_strength: 1.0 };
        assert!((f.at(&keys, 5.0).brightness - 1.5).abs() < 1e-4);
        assert_eq!(f.at(&keys, 5.0).contrast, 1.0, "没有关键帧的属性保持静态值");
    }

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
    fn window_reproduces_the_original_animation() {
        let k = |frame: i64, prop: &str, value: f32, easing: &str| TransformKeyframe { frame, prop: prop.into(), value, easing: easing.into() };
        for easing in ["linear", "ease", "ease-out", "hold", "cubic-bezier(0.42,0,1,1)", "cubic-bezier(0.34,1.56,0.64,1)"] {
            let keys = vec![
                k(10, "scale", 1.0, easing),
                k(110, "scale", 2.0, easing),
                k(160, "scale", 1.5, easing),
                k(160, "opacity", 0.2, easing),
                k(200, "opacity", 1.0, easing),
            ];
            for (s, e) in [(0, 220), (-8, 30), (0, 5), (30, 60), (60, 140), (10, 110), (110, 111), (111, 160), (160, 200), (195, 230), (210, 240)] {
                let w = window_keyframes(&keys, s, e);
                for prop in ["scale", "opacity"] {
                    for f in s..e {
                        let want = eval_prop(&keys, prop, f as f32).unwrap();
                        let got = eval_prop(&w, prop, (f - s) as f32).unwrap();
                        assert!((want - got).abs() < 0.004, "{easing} {prop} [{s},{e}) 第 {f} 帧: {want} vs {got}");
                    }
                }
            }
            assert_eq!(window_keyframes(&keys, 0, 220).len(), keys.len(), "完整保留时不增加关键帧");
        }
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
