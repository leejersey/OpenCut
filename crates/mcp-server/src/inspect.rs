//! 改完自查：结构 / 画面规则检查（确定性，不需要模型判断），并入 `validate_timeline` 的 issues。
//!
//! 覆盖：主轨开头黑场、分离原声与画面错位（音画不同步）、关键帧落在片段外、画面看不见（透明 / 跑出画布 /
//! 缩得太小 / 裁得太多）、极短碎片、复合片段缺失或为空、视频结束后仍有声音或叠加画面、低帧率素材大幅慢放。

use crate::clip_ops::main_track_id;
use opencut_core::{ClipKind, ProjectDoc, SpeedMap, Timeline, TimelineItem, TrackKind};
use serde_json::{json, Value};

fn sec(frame: i64, fps: f64) -> f64 {
    (frame as f64 / fps * 100.0).round() / 100.0
}

fn issue(severity: &str, code: &str, item: Option<&TimelineItem>, frame: i64, fps: f64, finding: String) -> Value {
    let mut v = json!({
        "severity": severity,
        "code": code,
        "frame": frame,
        "sec": sec(frame, fps),
        "finding": finding,
    });
    if let Some(i) = item {
        v["itemId"] = json!(i.id);
        v["trackId"] = json!(i.track_id);
    }
    v
}

fn is_visual(item: &TimelineItem) -> bool {
    matches!(item.kind, ClipKind::Video | ClipKind::Image | ClipKind::Text | ClipKind::Sequence | ClipKind::Solid)
}

fn is_caption(item: &TimelineItem) -> bool {
    item.track_id == "C1" && item.kind == ClipKind::Text
}

/// 片段内均匀取 5 个采样点（含首尾）
fn sample_frames(item: &TimelineItem) -> [f32; 5] {
    let last = (item.duration_in_frames - 1).max(0) as f32;
    [0.0, last * 0.25, last * 0.5, last * 0.75, last]
}

fn label(item: &TimelineItem) -> String {
    item.label
        .clone()
        .filter(|l| !l.trim().is_empty())
        .or_else(|| item.text.clone().map(|t| t.chars().take(12).collect()))
        .unwrap_or_else(|| {
            match item.kind {
                ClipKind::Video => "视频片段",
                ClipKind::Audio => "音频片段",
                ClipKind::Image => "图片",
                ClipKind::Text => "文字",
                ClipKind::Sequence => "复合片段",
                _ => "片段",
            }
            .to_string()
        })
}

pub fn structural_checks(doc: &ProjectDoc, tl: &Timeline, issues: &mut Vec<Value>) {
    let fps = tl.fps.max(1) as f64;
    let main = main_track_id(tl);
    let live: Vec<&TimelineItem> = tl.items.iter().filter(|i| !i.disabled).collect();
    let main_items: Vec<&TimelineItem> = live.iter().copied().filter(|i| Some(&i.track_id) == main.as_ref()).collect();
    let main_end = main_items.iter().map(|i| i.start_frame + i.duration_in_frames).max().unwrap_or(0);

    // 1. 主轨开头黑场
    if let Some(first) = main_items.iter().map(|i| i.start_frame).min() {
        if first >= 2 {
            issues.push(issue("blocker", "BLACK_GAP", None, 0, fps, format!("成片开头有 {:.2}s 黑场（主轨第一个片段从 {:.2}s 开始）", first as f64 / fps, first as f64 / fps)));
        }
    }

    // 2. 分离原声与画面错位：同组同素材的视频 / 音频，源时间对齐关系应一致（J/L 剪辑只移切点，不影响对齐）
    for v in live.iter().filter(|i| i.kind == ClipKind::Video && i.audio_detached && i.link_group.is_some()) {
        for a in live.iter().filter(|i| i.kind == ClipKind::Audio && i.link_group == v.link_group && i.source_asset_id == v.source_asset_id) {
            let plain = |i: &TimelineItem| !SpeedMap::new(i).is_variable() && i.reversed_from.is_none();
            if !plain(v) || !plain(a) || (v.playback_rate - a.playback_rate).abs() > 1e-3 {
                continue;
            }
            let rate = v.playback_rate.max(0.05);
            let offset = (a.start_frame as f64 - a.src_in_frame as f64 / rate) - (v.start_frame as f64 - v.src_in_frame as f64 / rate);
            if offset.abs() >= 1.0 {
                issues.push(issue(
                    "blocker",
                    "AV_OUT_OF_SYNC",
                    Some(v),
                    v.start_frame,
                    fps,
                    format!("「{}」分离出的原声与画面错开 {:.2}s（声音{}），口型会对不上；把音频片段移回对齐位置或 reattach_audio 后重新分离", label(v), offset.abs() / fps, if offset > 0.0 { "晚了" } else { "早了" }),
                ));
            }
        }
    }

    for item in &live {
        let end = item.start_frame + item.duration_in_frames;

        // 3. 关键帧落在片段外：该属性动画实际不会出现
        let mut outside: Vec<&str> = Vec::new();
        for k in &item.transform.keyframes {
            if (k.frame < -1 || k.frame > item.duration_in_frames) && !outside.contains(&k.prop.as_str()) {
                outside.push(k.prop.as_str());
            }
        }
        if !outside.is_empty() {
            issues.push(issue(
                "warn",
                "KEYFRAME_OUT_OF_RANGE",
                Some(item),
                item.start_frame,
                fps,
                format!("「{}」的 {} 关键帧落在片段范围外，这部分动画不会出现（片段被修剪或变速后常见）；用 set_keyframes 重新设置", label(item), outside.join(" / ")),
            ));
        }

        if is_visual(item) && !is_caption(item) {
            let samples = sample_frames(item);
            let ts: Vec<_> = samples.iter().map(|f| item.transform.at(*f)).collect();
            // 4. 画面看不见
            if ts.iter().all(|t| t.opacity < 0.02) {
                issues.push(issue("warn", "INVISIBLE_CLIP", Some(item), item.start_frame, fps, format!("「{}」全程透明度接近 0，画面看不见", label(item))));
            } else if ts.iter().all(|t| t.x.abs() >= 50.0 + 50.0 * t.scale_x.abs() || t.y.abs() >= 50.0 + 50.0 * t.scale_y.abs()) {
                issues.push(issue("warn", "OFF_CANVAS", Some(item), item.start_frame, fps, format!("「{}」全程在画布之外，画面看不见（检查 x / y 位置）", label(item))));
            } else if ts.iter().all(|t| t.scale_x.abs() < 0.03 || t.scale_y.abs() < 0.03) {
                issues.push(issue("warn", "TOO_SMALL", Some(item), item.start_frame, fps, format!("「{}」缩放小于 3%，几乎看不见", label(item))));
            }
            let t = &item.transform;
            if t.crop_left + t.crop_right > 0.85 || t.crop_top + t.crop_bottom > 0.85 {
                issues.push(issue("warn", "CROP_TOO_MUCH", Some(item), item.start_frame, fps, format!("「{}」裁剪后只剩不到 15% 的画面", label(item))));
            }
        }

        // 5. 极短碎片（变速 / 分割后残留）
        if !is_caption(item) && item.kind != ClipKind::Text && item.duration_in_frames < 3 {
            issues.push(issue(
                "warn",
                "TINY_CLIP",
                Some(item),
                item.start_frame,
                fps,
                format!("{:.2}s 处有只有 {} 帧的「{}」碎片，播放时会一闪而过；删除或与相邻片段合并", sec(item.start_frame, fps), item.duration_in_frames, label(item)),
            ));
        }

        // 6. 复合片段
        if item.kind == ClipKind::Sequence {
            match doc.timelines.iter().find(|t| Some(&t.id) == item.source_asset_id.as_ref()) {
                None => issues.push(issue("blocker", "COMPOUND_MISSING", Some(item), item.start_frame, fps, format!("复合片段「{}」的内容丢失，会显示为空白", label(item)))),
                Some(sub) => {
                    // 复合片段的入点 / 时长以父时间轴的帧计，换算到子时间轴帧率再比较
                    let ratio = sub.fps.max(1) as f64 / tl.fps.max(1) as f64;
                    let from = item.src_in_frame as f64 * ratio;
                    let to = from + item.duration_in_frames as f64 * item.playback_rate.max(0.05) * ratio;
                    let has = sub.items.iter().any(|i| !i.disabled && (i.start_frame as f64) < to && ((i.start_frame + i.duration_in_frames) as f64) > from);
                    if !has {
                        issues.push(issue("warn", "COMPOUND_EMPTY", Some(item), item.start_frame, fps, format!("复合片段「{}」在当前范围内没有内容，会显示为空白", label(item))));
                    }
                }
            }
        }

        // 7. 低帧率素材大幅慢放会一卡一卡
        if item.kind == ClipKind::Video {
            let asset_fps = item
                .source_asset_id
                .as_ref()
                .and_then(|id| doc.assets.iter().find(|a| &a.id == id))
                .and_then(|a| a.fps)
                .unwrap_or(fps);
            let speed = SpeedMap::new(item);
            let min_rate = (0..=8).map(|k| speed.rate_at(item.duration_in_frames as f64 * k as f64 / 8.0)).fold(f64::MAX, f64::min);
            let effective_fps = asset_fps * min_rate;
            if min_rate < 0.99 && effective_fps < fps * 0.5 {
                issues.push(issue(
                    "info",
                    "SLOW_MOTION_STUTTER",
                    Some(item),
                    item.start_frame,
                    fps,
                    format!("「{}」最慢 {:.2}x，{:.0}fps 素材慢放后每秒只有约 {:.0} 张不同画面，会显得一卡一卡；可减小慢放幅度", label(item), min_rate, asset_fps, effective_fps),
                ));
            }
        }
        let _ = end;
    }

    // 8. 主视频结束后仍有声音 / 叠加画面（背景音乐、贴纸没跟着裁）
    if main_end > 0 {
        let tail = fps as i64 / 2;
        let mut audio_after = 0_i64;
        let mut overlay_after = 0_i64;
        for i in &live {
            let end = i.start_frame + i.duration_in_frames;
            if end <= main_end + tail || Some(&i.track_id) == main.as_ref() || is_caption(i) {
                continue;
            }
            let track_kind = tl.tracks.get(&i.track_id).map(|t| t.kind.clone());
            if i.kind == ClipKind::Audio || track_kind == Some(TrackKind::Audio) {
                audio_after = audio_after.max(end - main_end);
            } else if is_visual(i) {
                overlay_after = overlay_after.max(end - main_end);
            }
        }
        if audio_after > 0 {
            issues.push(issue("warn", "AUDIO_AFTER_VIDEO_END", None, main_end, fps, format!("主视频结束后还有 {:.2}s 声音（常见于背景音乐没跟着裁短），成片结尾会黑屏有声；裁到 {:.2}s 并加淡出", audio_after as f64 / fps, main_end as f64 / fps)));
        }
        if overlay_after > 0 {
            issues.push(issue("warn", "OVERLAY_AFTER_VIDEO_END", None, main_end, fps, format!("主视频结束后还有 {:.2}s 叠加画面（贴纸 / 文字 / 画中画），背景是黑屏", overlay_after as f64 / fps)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(id: &str, kind: &str, track: &str, start: i64, dur: i64, src: i64) -> TimelineItem {
        serde_json::from_value(json!({
            "id": id, "kind": kind, "trackId": track, "startFrame": start, "durationInFrames": dur,
            "srcInFrame": src, "playbackRate": 1.0, "sourceAssetId": "talk", "volume": 1.0,
            "fadeInFrames": 0, "fadeOutFrames": 0
        }))
        .unwrap()
    }

    fn codes(doc: &ProjectDoc) -> Vec<String> {
        let mut issues = Vec::new();
        structural_checks(doc, &doc.timelines[0], &mut issues);
        issues.iter().map(|i| i["code"].as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn clean_timeline_has_no_findings() {
        let mut doc = ProjectDoc::new("t");
        let main = main_track_id(&doc.timelines[0]).unwrap();
        doc.timelines[0].items = vec![clip("a", "video", &main, 0, 90, 0), clip("b", "video", &main, 90, 90, 300)];
        assert!(codes(&doc).is_empty(), "{:?}", codes(&doc));
    }

    #[test]
    fn detects_sync_visibility_and_tail_problems() {
        let mut doc = ProjectDoc::new("t");
        let main = main_track_id(&doc.timelines[0]).unwrap();
        let mut v = clip("v", "video", &main, 30, 90, 100);
        v.audio_detached = true;
        v.link_group = Some("g".into());
        let mut a = clip("a", "audio", "A1", 36, 90, 100); // 声音晚 6 帧
        a.link_group = Some("g".into());
        let mut ghost = clip("ghost", "image", "V2", 40, 30, 0);
        ghost.transform.opacity = 0.0;
        let mut off = clip("off", "image", "V2", 70, 20, 0);
        off.transform.x = 160.0;
        let mut kf = clip("kf", "video", &main, 120, 60, 0);
        kf.transform.keyframes = vec![opencut_core::TransformKeyframe { frame: 200, prop: "scale".into(), value: 2.0, easing: "ease".into() }];
        let tiny = clip("tiny", "video", &main, 180, 2, 0);
        let mut bgm = clip("bgm", "audio", "A2", 0, 400, 0);
        bgm.source_asset_id = Some("music".into());
        let mut c = clip("c", "video", &main, 182, 30, 0);
        c.kind = ClipKind::Sequence;
        c.source_asset_id = Some("nope".into());
        doc.timelines[0].items = vec![v, a, ghost, off, kf, tiny, bgm, c];
        let got = codes(&doc);
        for want in ["BLACK_GAP", "AV_OUT_OF_SYNC", "INVISIBLE_CLIP", "OFF_CANVAS", "KEYFRAME_OUT_OF_RANGE", "TINY_CLIP", "AUDIO_AFTER_VIDEO_END", "COMPOUND_MISSING"] {
            assert!(got.iter().any(|c| c == want), "缺少 {want}: {got:?}");
        }
    }

    #[test]
    fn jl_cut_offsets_are_not_reported_as_out_of_sync() {
        let mut doc = ProjectDoc::new("t");
        let main = main_track_id(&doc.timelines[0]).unwrap();
        // L 剪辑：画面切点前移 15 帧（视频起点、源入点同步后移），声音不动 → 源对齐关系不变
        let mut v = clip("v", "video", &main, 0, 75, 100);
        v.audio_detached = true;
        v.link_group = Some("g".into());
        let mut a = clip("a", "audio", "A1", 0, 90, 100);
        a.link_group = Some("g".into());
        let mut v2 = clip("v2", "video", &main, 75, 90, 515);
        v2.audio_detached = true;
        v2.link_group = Some("h".into());
        let mut a2 = clip("a2", "audio", "A1", 90, 75, 530);
        a2.link_group = Some("h".into());
        doc.timelines[0].items = vec![v, a, v2, a2];
        assert!(!codes(&doc).iter().any(|c| c == "AV_OUT_OF_SYNC"), "{:?}", codes(&doc));
    }
}

// ───────────────────────── 改动记录（供看图验收） ─────────────────────────

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 一次工具修改涉及的位置
#[derive(Debug, Clone, PartialEq)]
pub struct Touched {
    pub item_id: String,
    pub tool: String,
    /// 被删除的片段：删除时所在的时间轴区间（片段已不存在，抽检该处前后衔接）
    pub removed_span: Option<(i64, i64)>,
    pub reviewed: bool,
    at: Instant,
}

static CHANGES: Mutex<Option<HashMap<String, Vec<Touched>>>> = Mutex::new(None);
/// 只保留最近 30 分钟的改动
const CHANGE_TTL: Duration = Duration::from_secs(30 * 60);

/// 比较修改前后的同一时间轴：新增或内容变化的片段（只是整体平移不算）、被删除的片段；字幕条目不计
pub fn diff_touched(old: &Timeline, new: &Timeline, tool: &str) -> Vec<Touched> {
    let old_map: HashMap<&str, &TimelineItem> = old.items.iter().map(|i| (i.id.as_str(), i)).collect();
    let new_ids: std::collections::HashSet<&str> = new.items.iter().map(|i| i.id.as_str()).collect();
    let mut out = Vec::new();
    let mk = |id: &str, removed: Option<(i64, i64)>| Touched {
        item_id: id.to_string(),
        tool: tool.to_string(),
        removed_span: removed,
        reviewed: false,
        at: Instant::now(),
    };
    for i in new.items.iter().filter(|i| !is_caption(i)) {
        match old_map.get(i.id.as_str()) {
            None => out.push(mk(&i.id, None)),
            Some(o) => {
                let mut shifted = (*o).clone();
                shifted.start_frame = i.start_frame;
                if &shifted != i {
                    out.push(mk(&i.id, None));
                }
            }
        }
    }
    for o in old.items.iter().filter(|o| !is_caption(o) && !new_ids.contains(o.id.as_str())) {
        out.push(mk(&o.id, Some((o.start_frame, o.start_frame + o.duration_in_frames))));
    }
    out
}

pub fn record_changes(project_id: &str, touched: Vec<Touched>) {
    if touched.is_empty() {
        return;
    }
    let mut guard = CHANGES.lock().expect("changes lock");
    let map = guard.get_or_insert_with(HashMap::new);
    let list = map.entry(project_id.to_string()).or_default();
    list.retain(|t| t.at.elapsed() < CHANGE_TTL && !touched.iter().any(|n| n.item_id == t.item_id));
    list.extend(touched);
}

/// 新一轮 Agent 对话开始：清空上一轮的改动记录
pub fn clear_changes(project_id: &str) {
    if let Some(map) = CHANGES.lock().expect("changes lock").as_mut() {
        map.remove(project_id);
    }
}

/// 读取最多 `limit` 条改动（`include_reviewed` = false 时只取还没看过的）并标记为已看；返回 (本批, 剩余未看条数)
pub fn take_changes_page(project_id: &str, include_reviewed: bool, limit: usize) -> (Vec<Touched>, usize) {
    let mut guard = CHANGES.lock().expect("changes lock");
    let Some(list) = guard.as_mut().and_then(|m| m.get_mut(project_id)) else { return (Vec::new(), 0) };
    list.retain(|t| t.at.elapsed() < CHANGE_TTL);
    let mut out = Vec::new();
    for t in list.iter_mut().filter(|t| include_reviewed || !t.reviewed) {
        if out.len() >= limit {
            break;
        }
        t.reviewed = true;
        out.push(t.clone());
    }
    let remaining = list.iter().filter(|t| !t.reviewed).count();
    (out, remaining)
}

pub fn take_changes(project_id: &str, include_reviewed: bool) -> Vec<Touched> {
    take_changes_page(project_id, include_reviewed, usize::MAX).0
}

/// 某个改动要抽检的时间轴帧（片段：开头 / 中间 / 结尾；删除：删除点前后）与说明
pub fn review_frames(tl: &Timeline, t: &Touched) -> Option<(Vec<i64>, String)> {
    let fps = tl.fps.max(1) as f64;
    if let Some((s, _)) = t.removed_span {
        return Some((vec![(s - 3).max(0), s, s + 3], format!("删除处 {:.2}s 前后衔接（{}）", s as f64 / fps, t.tool)));
    }
    let i = tl.items.iter().find(|i| i.id == t.item_id)?;
    let last = i.start_frame + i.duration_in_frames - 1;
    let frames = if i.duration_in_frames <= 3 {
        vec![i.start_frame, last]
    } else {
        vec![i.start_frame + 1, i.start_frame + i.duration_in_frames / 2, last - 1]
    };
    Some((frames, format!("「{}」{:.2}s–{:.2}s 开头 / 中间 / 结尾（{}）", label(i), i.start_frame as f64 / fps, (last + 1) as f64 / fps, t.tool)))
}

#[cfg(test)]
mod change_tests {
    use super::*;

    #[test]
    fn diff_ignores_pure_shifts_and_captions() {
        let doc = ProjectDoc::new("t");
        let mut old = doc.timelines[0].clone();
        let item = |id: &str, track: &str, start: i64| -> TimelineItem {
            serde_json::from_value(json!({ "id": id, "kind": if track == "C1" { "text" } else { "video" }, "trackId": track, "startFrame": start, "durationInFrames": 30 })).unwrap()
        };
        old.items = vec![item("a", "V1", 0), item("b", "V1", 30), item("c", "V1", 60), item("cap", "C1", 0)];
        let mut new = old.clone();
        new.items[1].start_frame = 50; // 只是平移
        new.items[2].playback_rate = 2.0; // 内容变化
        new.items.remove(0); // 删除
        new.items.push(item("d", "V2", 10)); // 新增
        new.items[2].text = Some("改字".into()); // 字幕不计
        let got: Vec<(String, bool)> = diff_touched(&old, &new, "t").into_iter().map(|t| (t.item_id, t.removed_span.is_some())).collect();
        assert_eq!(got, vec![("c".to_string(), false), ("d".to_string(), false), ("a".to_string(), true)]);

        record_changes("p", diff_touched(&old, &new, "t"));
        assert_eq!(take_changes("p", false).len(), 3);
        assert!(take_changes("p", false).is_empty(), "看过的不再返回");
        assert_eq!(take_changes("p", true).len(), 3);
        clear_changes("p");
        assert!(take_changes("p", true).is_empty());
    }
}

// ───────────────────────── 机械问题自动修复 ─────────────────────────

/// `fix_timeline_issues` 能自动修复的问题码
pub const FIXABLE_CODES: &[&str] =
    &["BLACK_GAP", "TINY_CLIP", "AV_OUT_OF_SYNC", "KEYFRAME_OUT_OF_RANGE", "AUDIO_AFTER_VIDEO_END", "OVERLAY_AFTER_VIDEO_END"];

/// 按问题码修复时间轴上能确定修法的问题（不删除用户内容，极短碎片除外），返回修复说明
pub fn auto_fix(tl: &mut Timeline, codes: &[&str]) -> Vec<String> {
    use crate::clip_ops::ripple_after;
    use std::collections::HashSet;
    let fps = tl.fps.max(1) as f64;
    let want = |c: &str| codes.contains(&c);
    let locked = |tl: &Timeline, i: &TimelineItem| tl.tracks.get(&i.track_id).is_some_and(|t| t.locked);
    let mut fixes = Vec::new();
    let main = main_track_id(tl);

    // 极短碎片：删除；在主轨上则后面内容前移补位
    if want("TINY_CLIP") {
        let tiny: Vec<TimelineItem> = tl
            .items
            .iter()
            .filter(|i| !i.disabled && !is_caption(i) && i.kind != ClipKind::Text && i.duration_in_frames < 3 && !locked(tl, i))
            .cloned()
            .collect();
        for t in tiny {
            tl.items.retain(|i| i.id != t.id);
            tl.transitions.retain(|x| x.outgoing_item_id != t.id && x.incoming_item_id != t.id);
            if Some(&t.track_id) == main.as_ref() {
                ripple_after(tl, &t.track_id, t.start_frame + t.duration_in_frames, -t.duration_in_frames, &HashSet::new());
            }
            fixes.push(format!("删除 {:.2}s 处 {} 帧的碎片「{}」", t.start_frame as f64 / fps, t.duration_in_frames, label(&t)));
        }
    }

    // 主轨黑缝 / 开头黑场：后面的内容（所有轨道跟随）前移补齐
    if want("BLACK_GAP") {
        if let Some(m) = main.clone() {
            for _ in 0..500 {
                let mut clips: Vec<(i64, i64)> = tl
                    .items
                    .iter()
                    .filter(|i| i.track_id == m && !i.disabled)
                    .map(|i| (i.start_frame, i.start_frame + i.duration_in_frames))
                    .collect();
                clips.sort_unstable();
                let mut prev_end = 0;
                let mut gap = None;
                for (s, e) in clips {
                    if s - prev_end >= 2 {
                        gap = Some((prev_end, s));
                        break;
                    }
                    prev_end = prev_end.max(e);
                }
                let Some((from, to)) = gap else { break };
                ripple_after(tl, &m, to, from - to, &HashSet::new());
                fixes.push(format!("补齐 {:.2}s 处 {:.2}s 黑缝（后面内容前移）", from as f64 / fps, (to - from) as f64 / fps));
            }
        }
    }

    // 分离原声错位：按画面重新对齐音频的源入点（位置不动）
    if want("AV_OUT_OF_SYNC") {
        let videos: Vec<TimelineItem> =
            tl.items.iter().filter(|i| i.kind == ClipKind::Video && i.audio_detached && i.link_group.is_some()).cloned().collect();
        for v in videos {
            let rate = v.playback_rate.max(0.05);
            for a in tl.items.iter_mut().filter(|a| {
                a.kind == ClipKind::Audio
                    && a.link_group == v.link_group
                    && a.source_asset_id == v.source_asset_id
                    && (a.playback_rate - v.playback_rate).abs() < 1e-3
                    && a.reversed_from.is_none()
                    && !SpeedMap::new(a).is_variable()
            }) {
                let want_src = (v.src_in_frame as f64 + (a.start_frame - v.start_frame) as f64 * rate).round() as i64;
                if (want_src - a.src_in_frame).abs() >= 1 && want_src >= 0 {
                    a.src_in_frame = want_src;
                    fixes.push(format!("对齐「{}」的原声与画面", label(&v)));
                }
            }
        }
    }

    // 关键帧越界：去掉范围外的关键帧，在片段首尾补上原动画在该处的值
    if want("KEYFRAME_OUT_OF_RANGE") {
        for i in tl.items.iter_mut() {
            let dur = i.duration_in_frames;
            let keys = i.transform.keyframes.clone();
            let props: Vec<String> = {
                let mut p: Vec<String> = keys.iter().filter(|k| k.frame < -1 || k.frame > dur).map(|k| k.prop.clone()).collect();
                p.dedup();
                p
            };
            for prop in props {
                let start_v = opencut_core::keyframes::eval_prop(&keys, &prop, 0.0);
                let end_v = opencut_core::keyframes::eval_prop(&keys, &prop, (dur - 1).max(0) as f32);
                let easing = keys.iter().find(|k| k.prop == prop).map(|k| k.easing.clone()).unwrap_or_else(|| "ease".into());
                i.transform.keyframes.retain(|k| k.prop != prop || (k.frame >= 0 && k.frame < dur));
                for (frame, v) in [(0, start_v), ((dur - 1).max(0), end_v)] {
                    if let Some(v) = v {
                        if !i.transform.keyframes.iter().any(|k| k.prop == prop && k.frame == frame) {
                            i.transform.keyframes.push(opencut_core::TransformKeyframe { frame, prop: prop.clone(), value: v, easing: easing.clone() });
                        }
                    }
                }
                i.transform.keyframes.sort_by_key(|k| k.frame);
                fixes.push(format!("「{}」的 {prop} 动画收进片段范围内", label(i)));
            }
        }
    }

    // 视频结束后的声音 / 叠加画面：裁到主视频结尾（声音加 1 秒淡出）
    let audio = want("AUDIO_AFTER_VIDEO_END");
    let overlay = want("OVERLAY_AFTER_VIDEO_END");
    if audio || overlay {
        let main_end = tl
            .items
            .iter()
            .filter(|i| Some(&i.track_id) == main.as_ref() && !i.disabled)
            .map(|i| i.start_frame + i.duration_in_frames)
            .max()
            .unwrap_or(0);
        if main_end > 0 {
            let tail = fps as i64 / 2;
            let tracks = tl.tracks.clone();
            for i in tl.items.iter_mut() {
                let end = i.start_frame + i.duration_in_frames;
                if end <= main_end + tail || Some(&i.track_id) == main.as_ref() || is_caption(i) || tracks.get(&i.track_id).is_some_and(|t| t.locked) {
                    continue;
                }
                let is_audio = i.kind == ClipKind::Audio || tracks.get(&i.track_id).is_some_and(|t| t.kind == TrackKind::Audio);
                if !(is_audio && audio || !is_audio && is_visual(i) && overlay) {
                    continue;
                }
                // 完全在视频结束后才出现的内容不自动删（可能是片尾），留给 Agent / 用户决定
                if i.start_frame >= main_end {
                    continue;
                }
                i.duration_in_frames = main_end - i.start_frame;
                i.transform.keyframes.retain(|k| k.frame < i.duration_in_frames);
                if is_audio {
                    i.fade_out_frames = (fps as i64).min(i.duration_in_frames);
                } else {
                    i.fade_out_frames = i.fade_out_frames.min(i.duration_in_frames);
                }
                fixes.push(format!("「{}」裁到视频结尾 {:.2}s{}", label(i), main_end as f64 / fps, if is_audio { "并淡出" } else { "" }));
            }
        }
    }
    fixes
}

#[cfg(test)]
mod fix_tests {
    use super::*;

    fn clip(id: &str, kind: &str, track: &str, start: i64, dur: i64, src: i64) -> TimelineItem {
        serde_json::from_value(json!({
            "id": id, "kind": kind, "trackId": track, "startFrame": start, "durationInFrames": dur,
            "srcInFrame": src, "playbackRate": 1.0, "sourceAssetId": "talk", "volume": 1.0,
            "fadeInFrames": 0, "fadeOutFrames": 0
        }))
        .unwrap()
    }

    #[test]
    fn fixes_mechanical_issues_until_clean() {
        let mut doc = ProjectDoc::new("t");
        let main = main_track_id(&doc.timelines[0]).unwrap();
        let mut v = clip("v", "video", &main, 15, 90, 100); // 开头 15 帧黑场
        v.audio_detached = true;
        v.link_group = Some("g".into());
        let mut a = clip("a", "audio", "A1", 15, 90, 106); // 声音错位
        a.link_group = Some("g".into());
        let tiny = clip("tiny", "video", &main, 105, 2, 0);
        let mut kf = clip("kf", "video", &main, 130, 60, 0); // 与碎片之间 23 帧黑缝
        kf.transform.keyframes = vec![
            opencut_core::TransformKeyframe { frame: 0, prop: "scale".into(), value: 1.0, easing: "linear".into() },
            opencut_core::TransformKeyframe { frame: 120, prop: "scale".into(), value: 2.0, easing: "linear".into() },
        ];
        let mut bgm = clip("bgm", "audio", "A2", 0, 600, 0);
        bgm.source_asset_id = Some("music".into());
        doc.timelines[0].items = vec![v, a, tiny, kf, bgm];
        let tl = &mut doc.timelines[0];
        let fixes = auto_fix(tl, FIXABLE_CODES);
        assert!(fixes.len() >= 5, "{fixes:?}");
        let get = |tl: &Timeline, id: &str| tl.items.iter().find(|i| i.id == id).cloned();
        assert_eq!(get(tl, "v").unwrap().start_frame, 0);
        assert!(get(tl, "tiny").is_none());
        let kf = get(tl, "kf").unwrap();
        assert_eq!(kf.start_frame, 90, "黑缝补齐");
        assert!(kf.transform.keyframes.iter().all(|k| k.frame < 60));
        let end_scale = kf.transform.at(59.0).scale_x;
        assert!((end_scale - 1.49).abs() < 0.02, "保留原动画在片段结尾处的值: {end_scale}");
        let bgm = get(tl, "bgm").unwrap();
        assert_eq!(bgm.duration_in_frames, 150);
        assert_eq!(bgm.fade_out_frames, 30);
        let mut left = Vec::new();
        structural_checks(&doc, &doc.timelines[0], &mut left);
        assert!(left.is_empty(), "修完后没有问题: {left:?}");
    }
}
