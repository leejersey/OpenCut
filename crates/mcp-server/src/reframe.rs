//! 横屏转竖屏（或 1:1 / 4:5）的智能重构图：画面填满新画布，裁切窗口水平跟随主讲人脸。
//!
//! 坐标约定与合成器一致：源画面先按「等比完整放入」（contain）铺进画布，再按 `transform` 缩放 / 平移；
//! 画布坐标 x = 0.5 + (px − 0.5)·s + tx，其中 px 为源画面内的归一化横坐标、tx = transform.x / 100。

use opencut_core::TransformKeyframe;
use opencut_media_io::FaceSample;

/// 人脸中心偏离当前取景中心多少（源画面宽度比例）才开始跟随，避免细小晃动
const DEADZONE: f32 = 0.06;
/// 取景中心每秒最多移动的距离（源画面宽度比例），避免甩镜头
const MAX_PAN_PER_SEC: f32 = 0.15;
/// 采样点距离超过该秒数时视为该时刻无人脸信息
const MAX_SAMPLE_GAP_SEC: f64 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReframeMode {
    /// 填满画布，裁切窗口跟随人脸
    Follow,
    /// 完整保留原画面（等比放入，不裁切）
    Fit,
}

pub fn canvas_for(aspect: &str) -> Option<(u32, u32)> {
    match aspect {
        "9:16" => Some((1080, 1920)),
        "1:1" => Some((1080, 1080)),
        "4:5" => Some((1080, 1350)),
        "3:4" => Some((1080, 1440)),
        "16:9" => Some((1920, 1080)),
        _ => None,
    }
}

/// 填满画布所需的缩放倍数（源宽于画布时按高度填满）
pub fn cover_scale(source_aspect: f32, canvas_aspect: f32) -> f32 {
    if source_aspect > canvas_aspect {
        source_aspect / canvas_aspect
    } else {
        canvas_aspect / source_aspect
    }
}

/// 根据人脸轨迹决定模式：人脸足够大（中位宽度 ≥ 10%）且在 ≥ 40% 的采样中出现才跟随
pub fn decide_mode(track: &[FaceSample]) -> (ReframeMode, f32, f32) {
    if track.is_empty() {
        return (ReframeMode::Fit, 0.0, 0.0);
    }
    let mut widths: Vec<f32> = track
        .iter()
        .filter_map(|s| s.faces.iter().map(|f| f.w).fold(None, |m: Option<f32>, w| Some(m.map_or(w, |m| m.max(w)))))
        .collect();
    let coverage = widths.len() as f32 / track.len() as f32;
    if widths.is_empty() {
        return (ReframeMode::Fit, 0.0, 0.0);
    }
    widths.sort_by(|a, b| a.total_cmp(b));
    let median = widths[widths.len() / 2];
    let mode = if median >= 0.1 && coverage >= 0.4 { ReframeMode::Follow } else { ReframeMode::Fit };
    (mode, median, coverage)
}

/// 源时间点主讲人脸（最大的那张脸）的中心横坐标；附近没有有效采样时返回 None
pub fn face_x_at(track: &[FaceSample], src_sec: f64) -> Option<f32> {
    track
        .iter()
        .filter(|s| !s.faces.is_empty() && (s.time_sec - src_sec).abs() <= MAX_SAMPLE_GAP_SEC)
        .min_by(|a, b| (a.time_sec - src_sec).abs().total_cmp(&(b.time_sec - src_sec).abs()))
        .and_then(|s| s.faces.iter().max_by(|a, b| (a.w * a.h).total_cmp(&(b.w * b.h))))
        .map(|f| f.x + f.w / 2.0)
}

/// 为一个片段生成跟随人脸的水平平移关键帧（每秒一个），返回 (静态 x 百分比, 关键帧)。
/// 关键帧全部相同时只返回静态值、不生成关键帧。
pub fn follow_keyframes(
    track: &[FaceSample],
    src_in_frame: i64,
    duration_frames: i64,
    playback_rate: f64,
    fps: f64,
    scale: f32,
) -> (f32, Vec<TransformKeyframe>) {
    let max_tx = ((scale - 1.0) / 2.0).max(0.0);
    let to_tx = |px: f32| (-(px - 0.5) * scale).clamp(-max_tx, max_tx) * 100.0;
    let step = (fps.round() as i64).max(1);
    let mut center: Option<f32> = None;
    let mut points: Vec<(i64, f32)> = Vec::new();
    let mut f = 0;
    while f < duration_frames {
        let src_sec = (src_in_frame as f64 + f as f64 * playback_rate) / fps;
        if let Some(px) = face_x_at(track, src_sec) {
            center = Some(match center {
                None => px,
                Some(c) if (px - c).abs() <= DEADZONE => c,
                Some(c) => {
                    let max_move = MAX_PAN_PER_SEC * (step as f32 / fps as f32);
                    c + (px - c).clamp(-max_move, max_move)
                }
            });
        }
        // 没有人脸时保持上一个取景中心；片段开头就没有人脸时先居中
        points.push((f, to_tx(center.unwrap_or(0.5))));
        f += step;
    }
    if points.is_empty() {
        return (0.0, Vec::new());
    }
    // 片段开头没有人脸、后来才出现：开头用第一次出现的取景，避免从中间平移过去
    if let Some(first_face) = (0..points.len()).find(|&i| {
        let src_sec = (src_in_frame as f64 + points[i].0 as f64 * playback_rate) / fps;
        face_x_at(track, src_sec).is_some()
    }) {
        let v = points[first_face].1;
        for p in points.iter_mut().take(first_face) {
            p.1 = v;
        }
    }
    let first = points[0].1;
    if points.iter().all(|p| (p.1 - first).abs() < 0.05) {
        return (first, Vec::new());
    }
    let keys = points
        .into_iter()
        .map(|(frame, value)| TransformKeyframe { frame, prop: "x".into(), value, easing: "ease".into() })
        .collect();
    (first, keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencut_media_io::FaceBox;

    fn sample(t: f64, x_center: Option<f32>) -> FaceSample {
        FaceSample {
            time_sec: t,
            faces: x_center.map(|c| vec![FaceBox { x: c - 0.1, y: 0.2, w: 0.2, h: 0.3 }]).unwrap_or_default(),
        }
    }

    #[test]
    fn cover_scale_and_canvas() {
        let s = cover_scale(16.0 / 9.0, 9.0 / 16.0);
        assert!((s - 3.1605).abs() < 1e-3);
        assert_eq!(canvas_for("9:16"), Some((1080, 1920)));
        assert!(canvas_for("2:1").is_none());
    }

    #[test]
    fn decides_follow_for_talking_head_and_fit_for_small_facecam() {
        let talking: Vec<FaceSample> = (0..10).map(|i| sample(i as f64 * 2.0, Some(0.5))).collect();
        assert_eq!(decide_mode(&talking).0, ReframeMode::Follow);
        let facecam: Vec<FaceSample> = (0..10)
            .map(|i| FaceSample { time_sec: i as f64 * 2.0, faces: vec![FaceBox { x: 0.82, y: 0.86, w: 0.07, h: 0.12 }] })
            .collect();
        let (mode, w, _) = decide_mode(&facecam);
        assert_eq!(mode, ReframeMode::Fit, "录屏角落的小摄像头窗不应跟随裁切（中位宽度 {w}）");
    }

    #[test]
    fn follow_keeps_face_centered_stays_inside_and_ignores_jitter() {
        let s = cover_scale(16.0 / 9.0, 9.0 / 16.0);
        let max_tx = (s - 1.0) / 2.0 * 100.0;
        // 人脸静止在右侧 0.7 → 静态平移，不生成关键帧；人脸应落在画布中心
        let still: Vec<FaceSample> = (0..10).map(|i| sample(i as f64 * 2.0, Some(0.7))).collect();
        let (x, keys) = follow_keyframes(&still, 0, 300, 1.0, 30.0, s);
        assert!(keys.is_empty());
        assert!((0.5 + (0.7 - 0.5) * s + x / 100.0 - 0.5).abs() < 1e-3, "人脸应居中");
        // 微小抖动（±0.03）在死区内：不动
        let jitter: Vec<FaceSample> = (0..10).map(|i| sample(i as f64 * 2.0, Some(if i % 2 == 0 { 0.52 } else { 0.48 }))).collect();
        assert!(follow_keyframes(&jitter, 0, 300, 1.0, 30.0, s).1.is_empty());
        // 人脸从左侧走到右侧：生成平移关键帧，且平移不超出画面边缘、每秒移动受限
        let moving: Vec<FaceSample> = (0..10).map(|i| sample(i as f64 * 2.0, Some(0.2 + 0.07 * i as f32))).collect();
        let (_, keys) = follow_keyframes(&moving, 0, 600, 1.0, 30.0, s);
        assert!(keys.len() > 5);
        assert!(keys.iter().all(|k| k.value.abs() <= max_tx + 1e-3));
        for w in keys.windows(2) {
            assert!((w[1].value - w[0].value).abs() <= MAX_PAN_PER_SEC * s * 100.0 + 1e-3, "每秒平移受限");
        }
        // 极端靠边的人脸：被限制在画面边缘内（不露黑边）
        let edge: Vec<FaceSample> = (0..10).map(|i| sample(i as f64 * 2.0, Some(0.98))).collect();
        assert!((follow_keyframes(&edge, 0, 300, 1.0, 30.0, s).0.abs() - max_tx).abs() < 1e-3);
    }
}
