//! Agent 用的片段级剪辑操作（与前端 reducer 同一规则）：变速 / 曲线变速、关键帧、定格、倒放，
//! 以及改变片段时长后的后续内容顺延（主轨：全部轨道跟随；其他轨道：同轨 + 关联片段）。

use opencut_core::keyframes::eval_prop;
use opencut_core::{ClipKind, ReversedFrom, SpeedMap, Timeline, TimelineItem, TrackKind, TransformKeyframe};
use std::collections::HashSet;

/// 变速曲线预设（与前端 `SPEED_CURVES` 一致）：归一化时间 u（0~1）上的相对速度
pub const SPEED_CURVES: &[(&str, &str, &[(f64, f64)])] = &[
    ("montage", "蒙太奇", &[(0.0, 1.8), (0.3, 0.6), (0.7, 0.6), (1.0, 1.8)]),
    ("hero", "英雄时刻", &[(0.0, 1.6), (0.4, 0.25), (0.6, 0.25), (1.0, 1.6)]),
    ("bullet", "子弹时间", &[(0.0, 1.2), (0.35, 0.15), (0.65, 0.15), (1.0, 1.2)]),
    ("jump", "跳接", &[(0.0, 1.0), (0.45, 4.0), (0.55, 4.0), (1.0, 1.0)]),
    ("flash-in", "闪进", &[(0.0, 3.0), (0.4, 1.0), (1.0, 1.0)]),
    ("flash-out", "闪出", &[(0.0, 1.0), (0.6, 1.0), (1.0, 3.0)]),
    ("ease-in", "先缓后急", &[(0.0, 0.5), (1.0, 2.5)]),
    ("ease-out", "先急后缓", &[(0.0, 2.5), (1.0, 0.5)]),
];

/// 可由 set_keyframes 设置的属性（速度用 set_speed 的曲线，避免时长与源内容不一致）
pub const ANIMATABLE_PROPS: &[&str] =
    &["x", "y", "scale", "rotation", "opacity", "brightness", "contrast", "saturation", "volume"];

pub const SPEED_MIN: f64 = 0.1;
pub const SPEED_MAX: f64 = 10.0;

fn js_round(v: f64) -> i64 {
    (v + 0.5).floor() as i64
}

/// 主轨：轨道顺序中最底层的视频轨
pub fn main_track_id(tl: &Timeline) -> Option<String> {
    tl.track_order
        .iter()
        .rev()
        .find(|id| tl.tracks.get(*id).is_some_and(|t| t.kind == TrackKind::Video))
        .cloned()
}

fn is_locked(tl: &Timeline, item: &TimelineItem) -> bool {
    tl.tracks.get(&item.track_id).is_some_and(|t| t.locked)
}

/// 同关联组的其他片段 ID
pub fn partner_ids(tl: &Timeline, item: &TimelineItem) -> Vec<String> {
    match &item.link_group {
        Some(g) => tl.items.iter().filter(|i| i.id != item.id && i.link_group.as_ref() == Some(g)).map(|i| i.id.clone()).collect(),
        None => Vec::new(),
    }
}

/// `track_id` 上 `at` 帧之后的内容整体平移 `delta` 帧：主轨上的变化让所有轨道（含标记）跟随；
/// 其他轨道只移动同轨片段及其关联片段。`skip` 里的片段不动（刚被修改的片段本身）。
pub fn ripple_after(tl: &mut Timeline, track_id: &str, at: i64, delta: i64, skip: &HashSet<String>) {
    if delta == 0 {
        return;
    }
    let main = main_track_id(tl).as_deref() == Some(track_id);
    let mut ids: HashSet<String> = HashSet::new();
    for i in &tl.items {
        if skip.contains(&i.id) || is_locked(tl, i) || i.start_frame < at {
            continue;
        }
        if main || i.track_id == track_id {
            ids.insert(i.id.clone());
            if !main {
                ids.extend(partner_ids(tl, i).into_iter().filter(|p| !skip.contains(p)));
            }
        }
    }
    for i in tl.items.iter_mut().filter(|i| ids.contains(&i.id)) {
        i.start_frame = (i.start_frame + delta).max(0);
    }
    if main {
        for m in tl.markers.iter_mut().filter(|m| m.from_frame >= at) {
            m.from_frame = (m.from_frame + delta).max(0);
        }
    }
}

/// 片段覆盖的源长度（源帧，计入变速曲线）
pub fn src_length(item: &TimelineItem) -> f64 {
    SpeedMap::new(item).src_offset(item.duration_in_frames as f64)
}

/// 换成新时长：速度关键帧替换为 `speed`，其余关键帧按新旧时长等比例伸缩
fn retime(item: &TimelineItem, duration: i64, speed: Vec<TransformKeyframe>) -> TimelineItem {
    let ratio = duration as f64 / item.duration_in_frames.max(1) as f64;
    let mut out = item.clone();
    out.duration_in_frames = duration;
    out.fade_in_frames = item.fade_in_frames.min(duration);
    out.fade_out_frames = item.fade_out_frames.min(duration);
    out.transform.keyframes = item
        .transform
        .keyframes
        .iter()
        .filter(|k| k.prop != "speed")
        .map(|k| TransformKeyframe { frame: js_round(k.frame as f64 * ratio), ..k.clone() })
        .chain(speed)
        .collect();
    out
}

/// 匀速：源内容不变，按新倍速重算时长（清除变速曲线）
pub fn set_constant_speed(item: &TimelineItem, rate: f64) -> TimelineItem {
    let rate = rate.clamp(SPEED_MIN, SPEED_MAX);
    let source = src_length(item);
    let duration = js_round(source / rate).max(1);
    let mut out = retime(item, duration, Vec::new());
    out.playback_rate = rate;
    out
}

/// 套用曲线（同前端 `applySpeedCurve`）：源内容不变，按曲线平均速度重算时长，速度关键帧按新时长铺开
pub fn apply_speed_curve(item: &TimelineItem, points: &[(f64, f64)]) -> TimelineItem {
    let source = src_length(item);
    let base = item.playback_rate.max(0.05);
    let probe: Vec<TransformKeyframe> = points
        .iter()
        .map(|(u, v)| TransformKeyframe { frame: js_round(u * 1000.0), prop: "speed".into(), value: *v as f32, easing: "ease".into() })
        .collect();
    let avg = (0..1000).map(|i| eval_prop(&probe, "speed", i as f32 + 0.5).unwrap_or(1.0) as f64).sum::<f64>() / 1000.0;
    let duration = js_round(source / (base * avg.max(0.01))).max(1);
    let speed = points
        .iter()
        .map(|(u, v)| TransformKeyframe {
            frame: js_round(u * (duration - 1) as f64),
            prop: "speed".into(),
            value: v.clamp(SPEED_MIN, SPEED_MAX) as f32,
            easing: "ease".into(),
        })
        .collect();
    retime(item, duration, speed)
}

pub enum SpeedChange {
    Constant(f64),
    Curve(Vec<(f64, f64)>),
}

/// 变速并顺延后续内容。时间完全对齐的关联片段（分离出的原声）一起变速。返回新时长。
pub fn change_speed(tl: &mut Timeline, item_id: &str, change: &SpeedChange) -> Result<i64, String> {
    let item = tl.items.iter().find(|i| i.id == item_id).cloned().ok_or_else(|| format!("未找到片段: {item_id}"))?;
    if !matches!(item.kind, ClipKind::Video | ClipKind::Audio | ClipKind::Sequence) {
        return Err("只有视频 / 音频 / 复合片段可以变速".into());
    }
    if is_locked(tl, &item) {
        return Err("片段所在轨道已锁定".into());
    }
    if item.kind == ClipKind::Sequence && matches!(change, SpeedChange::Curve(_)) {
        return Err("复合片段暂不支持曲线变速，请用匀速 rate".into());
    }
    let mut targets: HashSet<String> = HashSet::from([item.id.clone()]);
    for p in partner_ids(tl, &item) {
        if let Some(pi) = tl.items.iter().find(|i| i.id == p) {
            if pi.start_frame == item.start_frame && pi.duration_in_frames == item.duration_in_frames && !is_locked(tl, pi) {
                targets.insert(p);
            }
        }
    }
    let old_end = item.start_frame + item.duration_in_frames;
    let mut new_dur = item.duration_in_frames;
    let mut tracks: Vec<String> = Vec::new();
    for i in tl.items.iter_mut().filter(|i| targets.contains(&i.id)) {
        *i = match change {
            SpeedChange::Constant(r) => set_constant_speed(i, *r),
            SpeedChange::Curve(points) => apply_speed_curve(i, points),
        };
        new_dur = i.duration_in_frames;
        if !tracks.contains(&i.track_id) {
            tracks.push(i.track_id.clone());
        }
    }
    let delta = new_dur - item.duration_in_frames;
    let main = main_track_id(tl);
    match tracks.iter().find(|t| Some(*t) == main.as_ref()) {
        Some(m) => ripple_after(tl, &m.clone(), old_end, delta, &targets),
        None => {
            for t in tracks {
                ripple_after(tl, &t, old_end, delta, &targets);
            }
        }
    }
    Ok(new_dur)
}

/// 设置某属性的关键帧（片段内帧号）；`keys` 为空表示清除该属性动画（保留当前静态值）
pub fn set_prop_keyframes(item: &mut TimelineItem, prop: &str, keys: &[(i64, f32, String)]) -> Result<(), String> {
    if !ANIMATABLE_PROPS.contains(&prop) {
        return Err(format!("不支持的关键帧属性 {prop}，可用：{}", ANIMATABLE_PROPS.join(" / ")));
    }
    let max = item.duration_in_frames - 1;
    item.transform.keyframes.retain(|k| k.prop != prop);
    for (frame, value, easing) in keys {
        let value = match prop {
            "opacity" => value.clamp(0.0, 1.0),
            "scale" => value.clamp(0.05, 20.0),
            "brightness" | "contrast" | "saturation" | "volume" => value.max(0.0),
            _ => *value,
        };
        let frame = (*frame).clamp(0, max.max(0));
        item.transform.keyframes.retain(|k| !(k.prop == prop && k.frame == frame));
        item.transform.keyframes.push(TransformKeyframe { frame, prop: prop.into(), value, easing: easing.clone() });
    }
    item.transform.keyframes.sort_by_key(|k| k.frame);
    Ok(())
}

/// 在片段内 `offset` 帧处切开（同 split_clip），返回右半段
fn split_off(item: &mut TimelineItem, offset: i64, right_id: String) -> TimelineItem {
    let right_src_in = if matches!(item.kind, ClipKind::Video | ClipKind::Audio) {
        item.src_in_frame + js_round(SpeedMap::new(item).src_offset(offset as f64))
    } else {
        item.src_in_frame
    };
    let (left_keys, right_keys) = item.transform.split_keyframes(offset);
    let mut right = item.clone();
    right.id = right_id;
    right.start_frame = item.start_frame + offset;
    right.duration_in_frames = item.duration_in_frames - offset;
    right.src_in_frame = right_src_in;
    right.fade_in_frames = 0;
    right.fade_out_frames = item.fade_out_frames.min(right.duration_in_frames);
    right.transform.keyframes = right_keys;
    item.duration_in_frames = offset;
    item.fade_in_frames = item.fade_in_frames.min(offset);
    item.fade_out_frames = 0;
    item.transform.keyframes = left_keys;
    right
}

/// 定格：在 `frame` 处切开片段（关联片段一起切），插入 `duration` 帧静帧（图片素材 `still_asset_id`），后续内容顺延。
/// `frame` 等于片段结尾时不切分，静帧（最后一帧画面）直接接在片段后面。返回静帧片段 ID。
pub fn freeze_frame(tl: &mut Timeline, item_id: &str, frame: i64, duration: i64, still_asset_id: &str) -> Result<String, String> {
    let item = tl.items.iter().find(|i| i.id == item_id).cloned().ok_or_else(|| format!("未找到片段: {item_id}"))?;
    if item.kind != ClipKind::Video {
        return Err("只有视频片段可以定格".into());
    }
    if is_locked(tl, &item) {
        return Err("片段所在轨道已锁定".into());
    }
    if frame < item.start_frame || frame > item.start_frame + item.duration_in_frames {
        return Err(format!("定格帧 {frame} 不在片段区间 [{}, {}] 内", item.start_frame, item.start_frame + item.duration_in_frames));
    }
    let duration = duration.max(1);
    let local = frame - item.start_frame;
    let mut skip: HashSet<String> = HashSet::new();
    if local > 0 {
        let mut halves: Vec<(usize, TimelineItem)> = Vec::new();
        let partners: HashSet<String> = partner_ids(tl, &item).into_iter().collect();
        let right_group = item.link_group.as_ref().map(|g| format!("{g}_fr{frame}"));
        for (idx, i) in tl.items.iter_mut().enumerate() {
            let is_self = i.id == item.id;
            if !is_self && !partners.contains(&i.id) {
                continue;
            }
            let off = frame - i.start_frame;
            if off <= 0 || off >= i.duration_in_frames {
                continue;
            }
            let rid = if is_self { format!("{}_fr{frame}", i.id) } else { format!("{}_fr{frame}_{}", item.id, halves.len()) };
            let mut right = split_off(i, off, rid);
            if right_group.is_some() {
                right.link_group = right_group.clone();
            }
            halves.push((idx, right));
        }
        for (idx, right) in halves.into_iter().rev() {
            tl.items.insert(idx + 1, right);
        }
        for t in tl.transitions.iter_mut().filter(|t| t.outgoing_item_id == item.id) {
            t.outgoing_item_id = format!("{}_fr{frame}", item.id);
        }
    }
    let mut still = item.clone();
    still.id = format!("clip_{}", uuid::Uuid::new_v4().simple());
    still.kind = ClipKind::Image;
    still.source_asset_id = Some(still_asset_id.to_string());
    still.start_frame = frame;
    still.duration_in_frames = duration;
    still.src_in_frame = 0;
    still.playback_rate = 1.0;
    still.transform = item.transform.at(local.min(item.duration_in_frames - 1) as f32);
    still.fade_in_frames = 0;
    still.fade_out_frames = 0;
    still.link_group = None;
    still.audio_detached = false;
    still.reversed_from = None;
    still.label = Some(format!("定格 · {}", item.label.clone().unwrap_or_default()).trim().to_string());
    skip.insert(still.id.clone());
    ripple_after(tl, &item.track_id, frame, duration, &skip);
    let at = tl.items.iter().position(|i| i.track_id == item.track_id && i.start_frame > frame).unwrap_or(tl.items.len());
    let id = still.id.clone();
    tl.items.insert(at, still);
    Ok(id)
}

/// 倒放：片段（及时间对齐的关联片段）改指向倒序文件 `reversed_asset_id`
pub fn reverse_item(tl: &mut Timeline, item_id: &str, reversed_asset_id: &str) -> Result<(), String> {
    let item = tl.items.iter().find(|i| i.id == item_id).cloned().ok_or_else(|| format!("未找到片段: {item_id}"))?;
    let Some(asset_id) = item.source_asset_id.clone() else { return Err("片段没有素材".into()) };
    if item.reversed_from.is_some() {
        return Err("片段已经是倒放".into());
    }
    let src_len = src_length(&item);
    let partners: HashSet<String> = partner_ids(tl, &item).into_iter().collect();
    for i in tl.items.iter_mut() {
        let same = i.source_asset_id == item.source_asset_id
            && i.src_in_frame == item.src_in_frame
            && i.start_frame == item.start_frame
            && i.duration_in_frames == item.duration_in_frames;
        if i.id == item.id || (partners.contains(&i.id) && same) {
            i.source_asset_id = Some(reversed_asset_id.to_string());
            i.src_in_frame = 0;
            i.reversed_from = Some(ReversedFrom { asset_id: asset_id.clone(), src_in_frame: item.src_in_frame, src_length_frames: src_len });
            i.label = Some(format!("倒放 · {}", i.label.clone().unwrap_or_default()).trim().to_string());
        }
    }
    Ok(())
}

/// 取消倒放：恢复原素材与对应源区间
pub fn unreverse_item(tl: &mut Timeline, item_id: &str) -> Result<(), String> {
    let item = tl.items.iter().find(|i| i.id == item_id).cloned().ok_or_else(|| format!("未找到片段: {item_id}"))?;
    if item.reversed_from.is_none() {
        return Err("片段不是倒放片段".into());
    }
    let partners: HashSet<String> = partner_ids(tl, &item).into_iter().collect();
    for i in tl.items.iter_mut() {
        if !(i.id == item.id || (partners.contains(&i.id) && i.source_asset_id == item.source_asset_id)) {
            continue;
        }
        let Some(f) = i.reversed_from.take() else { continue };
        let len = src_length(i);
        i.source_asset_id = Some(f.asset_id);
        i.src_in_frame = js_round(f.src_in_frame as f64 + f.src_length_frames - i.src_in_frame as f64 - len).max(0);
        i.label = i.label.as_ref().map(|l| l.trim_start_matches("倒放 · ").to_string());
    }
    Ok(())
}

// ───────────────────────── 关联片段规则（与前端 linked.ts / reducer 一致） ─────────────────────────

/// 删除视频片段时连同其关联片段（分离出的原声）一起删除
pub fn expand_linked_removal(tl: &Timeline, ids: &[String]) -> Vec<String> {
    let mut out: Vec<String> = ids.to_vec();
    for i in tl.items.iter().filter(|i| ids.contains(&i.id) && i.kind == ClipKind::Video) {
        for p in partner_ids(tl, i) {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// 转场两侧片段都还在才保留
fn prune_transitions(tl: &mut Timeline) {
    let ids: HashSet<String> = tl.items.iter().map(|i| i.id.clone()).collect();
    tl.transitions.retain(|t| ids.contains(&t.outgoing_item_id) && ids.contains(&t.incoming_item_id));
}

/// 删除片段（含关联片段；锁定轨道上的跳过），返回删除数量
pub fn remove_items(tl: &mut Timeline, ids: &[String]) -> usize {
    let ids = expand_linked_removal(tl, ids);
    let locked: HashSet<String> = tl.tracks.iter().filter(|(_, f)| f.locked).map(|(k, _)| k.clone()).collect();
    let before = tl.items.len();
    tl.items.retain(|i| !ids.contains(&i.id) || locked.contains(&i.track_id));
    prune_transitions(tl);
    before - tl.items.len()
}

/// 波纹删除（含关联片段）：每条轨道上被删片段之后的内容前移被删的总时长
pub fn ripple_delete_items(tl: &mut Timeline, ids: &[String]) -> usize {
    let ids = expand_linked_removal(tl, ids);
    let locked: HashSet<String> = tl.tracks.iter().filter(|(_, f)| f.locked).map(|(k, _)| k.clone()).collect();
    let removed: Vec<TimelineItem> =
        tl.items.iter().filter(|i| ids.contains(&i.id) && !locked.contains(&i.track_id)).cloned().collect();
    if removed.is_empty() {
        return 0;
    }
    tl.items.retain(|i| !removed.iter().any(|r| r.id == i.id));
    for i in tl.items.iter_mut() {
        let shift: i64 = removed
            .iter()
            .filter(|r| r.track_id == i.track_id && r.start_frame + r.duration_in_frames <= i.start_frame)
            .map(|r| r.duration_in_frames)
            .sum();
        if shift > 0 {
            i.start_frame = (i.start_frame - shift).max(0);
        }
    }
    prune_transitions(tl);
    removed.len()
}

/// 在 `frame` 处分割片段，关联片段在同一帧一起分割；右半段组成新的关联组。返回右半段 ID
pub fn split_linked(tl: &mut Timeline, item_id: &str, frame: i64, right_id: &str) -> Result<String, String> {
    let item = tl.items.iter().find(|i| i.id == item_id).cloned().ok_or_else(|| format!("未找到片段: {item_id}"))?;
    let offset = frame - item.start_frame;
    if offset <= 0 || offset >= item.duration_in_frames {
        return Err(format!("切分帧 {frame} 不在片段区间 ({}, {}) 内", item.start_frame, item.start_frame + item.duration_in_frames));
    }
    let locked: HashSet<String> = tl.tracks.iter().filter(|(_, f)| f.locked).map(|(k, _)| k.clone()).collect();
    let partners: HashSet<String> = partner_ids(tl, &item).into_iter().collect();
    let new_group = item.link_group.as_ref().map(|_| format!("lnk_{right_id}"));
    let mut halves: Vec<(usize, TimelineItem)> = Vec::new();
    for (idx, i) in tl.items.iter_mut().enumerate() {
        let is_self = i.id == item.id;
        if !is_self && (!partners.contains(&i.id) || locked.contains(&i.track_id)) {
            continue;
        }
        let off = frame - i.start_frame;
        if off <= 0 || off >= i.duration_in_frames {
            continue;
        }
        let rid = if is_self { right_id.to_string() } else { format!("{right_id}_{}{}", if i.kind == ClipKind::Audio { "a" } else { "l" }, halves.len()) };
        let mut right = split_off(i, off, rid);
        if is_self || new_group.is_some() {
            right.link_group = new_group.clone().or(right.link_group);
        }
        halves.push((idx, right));
    }
    for (idx, right) in halves.into_iter().rev() {
        tl.items.insert(idx + 1, right);
    }
    // 原片段作为前一段的转场，现在由右半段与下一片段相接
    for t in tl.transitions.iter_mut().filter(|t| t.outgoing_item_id == item.id) {
        t.outgoing_item_id = right_id.to_string();
    }
    Ok(right_id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencut_core::ProjectDoc;

    fn clip(id: &str, track: &str, start: i64, dur: i64) -> TimelineItem {
        serde_json::from_value(serde_json::json!({
            "id": id, "kind": "video", "trackId": track, "startFrame": start, "durationInFrames": dur,
            "srcInFrame": 100, "playbackRate": 1.0, "sourceAssetId": "talk", "volume": 1.0,
            "fadeInFrames": 0, "fadeOutFrames": 0
        }))
        .unwrap()
    }

    fn timeline() -> Timeline {
        let doc = ProjectDoc::new("t");
        let mut tl = doc.timelines[0].clone();
        let main = main_track_id(&tl).unwrap();
        let mut music = clip("m", "A1", 0, 400);
        music.kind = ClipKind::Audio;
        let mut broll = clip("b", "V2", 130, 30);
        broll.source_asset_id = Some("broll".into());
        tl.items = vec![clip("a", &main, 0, 60), clip("c", &main, 60, 60), clip("d", &main, 120, 60), broll, music];
        if !tl.tracks.contains_key("V2") {
            let mut f = tl.tracks[&main].clone();
            f.locked = false;
            tl.tracks.insert("V2".into(), f);
            tl.track_order.insert(0, "V2".into());
        }
        tl
    }

    #[test]
    fn constant_speed_keeps_source_and_ripples_following_content() {
        let mut tl = timeline();
        let main = main_track_id(&tl).unwrap();
        assert_eq!(change_speed(&mut tl, "c", &SpeedChange::Constant(2.0)).unwrap(), 30);
        let get = |tl: &Timeline, id: &str| tl.items.iter().find(|i| i.id == id).unwrap().clone();
        let c = get(&tl, "c");
        assert_eq!((c.duration_in_frames, c.playback_rate), (30, 2.0));
        assert!((src_length(&c) - 60.0).abs() < 1e-6, "源内容不变");
        assert_eq!(get(&tl, "d").start_frame, 90, "主轨后续片段前移");
        assert_eq!(get(&tl, "b").start_frame, 100, "压在后面片段上的 B-Roll 跟随");
        assert_eq!(get(&tl, "m").start_frame, 0, "从头开始的背景音乐不动");
        assert_eq!(get(&tl, "a").start_frame, 0);
        assert_eq!(get(&tl, "a").track_id, main);
    }

    #[test]
    fn speed_curve_matches_editor_rule() {
        let mut tl = timeline();
        let bullet = SPEED_CURVES.iter().find(|c| c.0 == "bullet").unwrap().2.to_vec();
        let dur = change_speed(&mut tl, "c", &SpeedChange::Curve(bullet)).unwrap();
        let c = tl.items.iter().find(|i| i.id == "c").unwrap();
        assert!(dur > 60, "子弹时间整体变慢、片段变长: {dur}");
        assert!((src_length(c) - 60.0).abs() < 1.0, "源内容基本不变: {}", src_length(c));
        assert_eq!(c.transform.keyframes.iter().filter(|k| k.prop == "speed").count(), 4);
        assert_eq!(tl.items.iter().find(|i| i.id == "d").unwrap().start_frame, 60 + dur);
    }

    #[test]
    fn freeze_splits_inserts_still_and_shifts() {
        let mut tl = timeline();
        // 结尾定格：不切分，直接接在后面
        let mut end = timeline();
        let sid = freeze_frame(&mut end, "c", 120, 30, "still").unwrap();
        assert!(!end.items.iter().any(|i| i.id.starts_with("c_fr")), "不切分");
        let s = end.items.iter().find(|i| i.id == sid).unwrap();
        assert_eq!((s.start_frame, s.duration_in_frames), (120, 30));
        assert_eq!(end.items.iter().find(|i| i.id == "d").unwrap().start_frame, 150);

        let id = freeze_frame(&mut tl, "c", 80, 90, "still").unwrap();
        let get = |id: &str| tl.items.iter().find(|i| i.id == id).unwrap().clone();
        let still = get(&id);
        assert_eq!((still.kind, still.start_frame, still.duration_in_frames), (ClipKind::Image, 80, 90));
        assert_eq!(get("c").duration_in_frames, 20);
        let right = get("c_fr80");
        assert_eq!((right.start_frame, right.duration_in_frames, right.src_in_frame), (170, 40, 120));
        assert_eq!(get("d").start_frame, 210);
        assert_eq!(get("b").start_frame, 220);
    }

    #[test]
    fn reverse_round_trip_restores_source() {
        let mut tl = timeline();
        reverse_item(&mut tl, "c", "rev").unwrap();
        let c = tl.items.iter().find(|i| i.id == "c").unwrap().clone();
        assert_eq!((c.source_asset_id.as_deref(), c.src_in_frame), (Some("rev"), 0));
        unreverse_item(&mut tl, "c").unwrap();
        let c = tl.items.iter().find(|i| i.id == "c").unwrap();
        assert_eq!((c.source_asset_id.as_deref(), c.src_in_frame), (Some("talk"), 100));
    }

    #[test]
    fn keyframes_replace_prop_and_clamp() {
        let mut tl = timeline();
        let c = tl.items.iter_mut().find(|i| i.id == "c").unwrap();
        set_prop_keyframes(c, "opacity", &[(0, 0.0, "linear".into()), (999, 2.0, "ease".into())]).unwrap();
        assert_eq!(c.transform.keyframes.len(), 2);
        assert_eq!(c.transform.keyframes[1].frame, 59);
        assert_eq!(c.transform.keyframes[1].value, 1.0);
        set_prop_keyframes(c, "opacity", &[]).unwrap();
        assert!(c.transform.keyframes.is_empty());
        assert!(set_prop_keyframes(c, "speed", &[]).is_err());
    }
}
