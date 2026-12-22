//! 剪辑操作的唯一实现（手动剪辑经 WebAssembly 调用、AI / MCP 工具直接调用）：
//! 分割、删除、波纹删除与关联片段规则。主轨磁吸见 `magnetic`。

use crate::{ClipKind, SpeedMap, Timeline, TimelineItem};
use std::collections::HashSet;

/// 与 JS `Math.round` 一致（.5 向正无穷）
fn js_round(v: f64) -> i64 {
    (v + 0.5).floor() as i64
}

/// 同关联组的其他片段 ID
pub fn partner_ids(tl: &Timeline, item: &TimelineItem) -> Vec<String> {
    match &item.link_group {
        Some(g) => tl.items.iter().filter(|i| i.id != item.id && i.link_group.as_ref() == Some(g)).map(|i| i.id.clone()).collect(),
        None => Vec::new(),
    }
}


/// 在片段内 `offset` 帧处切开（同 split_clip），返回右半段
pub fn split_off(item: &mut TimelineItem, offset: i64, right_id: String) -> TimelineItem {
    let right_src_in = if item.kind.has_source_time() {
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
    if locked.contains(&item.track_id) {
        return Err("片段所在轨道已锁定".into());
    }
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


// ───────────────────────── 移动与修剪（与前端 reducer 一致） ─────────────────────────

/// 片段能否放在该类型的轨道上
pub fn clip_fits_track(kind: &ClipKind, track: &crate::TrackKind) -> bool {
    use crate::TrackKind as T;
    match kind {
        ClipKind::Audio => *track == T::Audio,
        ClipKind::Text => matches!(track, T::Caption | T::Video),
        _ => *track == T::Video,
    }
}

fn locked_tracks(tl: &Timeline) -> HashSet<String> {
    tl.tracks.iter().filter(|(_, f)| f.locked).map(|(k, _)| k.clone()).collect()
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveSpec {
    pub item_id: String,
    pub start_frame: f64,
    #[serde(default)]
    pub track_id: Option<String>,
}

/// 关联片段跟随移动：同组片段按相同位移跟随（各自留在原轨道），整体位移受最左片段不能小于 0 的限制
pub fn expand_linked_moves(tl: &Timeline, moves: &[MoveSpec]) -> Vec<MoveSpec> {
    let locked = locked_tracks(tl);
    let mut out = moves.to_vec();
    let mut included: HashSet<String> = moves.iter().map(|m| m.item_id.clone()).collect();
    for mv in moves {
        let Some(item) = tl.items.iter().find(|i| i.id == mv.item_id) else { continue };
        let partners: Vec<&TimelineItem> = partner_ids(tl, item)
            .iter()
            .filter_map(|id| tl.items.iter().find(|i| &i.id == id))
            .filter(|p| !included.contains(&p.id) && !locked.contains(&p.track_id))
            .collect();
        if partners.is_empty() {
            continue;
        }
        let want = js_round(mv.start_frame) - item.start_frame;
        let min_start = partners.iter().map(|p| p.start_frame).min().unwrap_or(0);
        let delta = want.max(-min_start);
        if delta != want {
            if let Some(m) = out.iter_mut().find(|m| m.item_id == mv.item_id) {
                m.start_frame = (item.start_frame + delta) as f64;
            }
        }
        for p in partners {
            out.push(MoveSpec { item_id: p.id.clone(), start_frame: (p.start_frame + delta) as f64, track_id: None });
            included.insert(p.id.clone());
        }
    }
    out
}

/// 移动片段（`solo` = 只移动指定片段，不带关联片段）。目标轨道锁定 / 类型不符的移动被忽略。返回是否有改动
pub fn move_items(tl: &mut Timeline, moves: &[MoveSpec], solo: bool) -> bool {
    let moves = if solo { moves.to_vec() } else { expand_linked_moves(tl, moves) };
    let tracks = tl.tracks.clone();
    let mut changed = false;
    for item in tl.items.iter_mut() {
        let Some(mv) = moves.iter().find(|m| m.item_id == item.id) else { continue };
        let target_id = mv.track_id.clone().unwrap_or_else(|| item.track_id.clone());
        let (Some(src), Some(dst)) = (tracks.get(&item.track_id), tracks.get(&target_id)) else { continue };
        if src.locked || dst.locked || !clip_fits_track(&item.kind, &dst.kind) {
            continue;
        }
        let start = js_round(mv.start_frame).max(0);
        if start == item.start_frame && target_id == item.track_id {
            continue;
        }
        item.start_frame = start;
        item.track_id = target_id;
        changed = true;
    }
    changed
}

/// 左边缘修剪（入点）：边缘对齐的关联片段一起修剪（`solo` 时只修剪当前片段）；不能越过素材开头，至少留 1 帧
pub fn trim_left(tl: &mut Timeline, item_id: &str, new_start: f64, solo: bool) -> bool {
    let locked = locked_tracks(tl);
    let Some(item) = tl.items.iter().find(|i| i.id == item_id).cloned() else { return false };
    if locked.contains(&item.track_id) {
        return false;
    }
    let mut group = vec![item.clone()];
    if !solo {
        for pid in partner_ids(tl, &item) {
            if let Some(p) = tl.items.iter().find(|i| i.id == pid) {
                if p.start_frame == item.start_frame && !locked.contains(&p.track_id) {
                    group.push(p.clone());
                }
            }
        }
    }
    let want = js_round(new_start);
    // 取各片段可达位置中最保守的一个，保证同组片段修剪后仍然对齐
    let mut clamped = want;
    for g in &group {
        let end = g.start_frame + g.duration_in_frames;
        let min_by_src = if g.kind.has_source_time() {
            g.start_frame - (g.src_in_frame as f64 / SpeedMap::new(g).rate_at(0.0).max(0.05)).floor() as i64
        } else {
            0
        };
        let c = 0.max(min_by_src).max((end - 1).min(want));
        clamped = if want < item.start_frame { clamped.max(c) } else { clamped.min(c) };
    }
    let delta = clamped - item.start_frame;
    if delta == 0 {
        return false;
    }
    let ids: HashSet<String> = group.iter().map(|g| g.id.clone()).collect();
    for g in tl.items.iter_mut().filter(|g| ids.contains(&g.id)) {
        let dur = g.duration_in_frames - delta;
        if g.kind.has_source_time() {
            g.src_in_frame = js_round(g.src_in_frame as f64 + SpeedMap::new(g).src_offset(delta as f64)).max(0);
        }
        g.transform.shift_keyframes(delta);
        g.start_frame = clamped;
        g.duration_in_frames = dur;
        g.fade_in_frames = g.fade_in_frames.min(dur);
        g.fade_out_frames = g.fade_out_frames.min(dur);
    }
    true
}

/// 右边缘修剪（出点）：边缘对齐的关联片段一起修剪（`solo` 时只修剪当前片段），至少留 1 帧
pub fn trim_right(tl: &mut Timeline, item_id: &str, new_end: f64, solo: bool) -> bool {
    let locked = locked_tracks(tl);
    let Some(item) = tl.items.iter().find(|i| i.id == item_id).cloned() else { return false };
    if locked.contains(&item.track_id) {
        return false;
    }
    let old_end = item.start_frame + item.duration_in_frames;
    let next_end = (item.start_frame + 1).max(js_round(new_end));
    if next_end == old_end {
        return false;
    }
    let mut ids: HashSet<String> = HashSet::from([item.id.clone()]);
    if !solo {
        for pid in partner_ids(tl, &item) {
            if let Some(p) = tl.items.iter().find(|i| i.id == pid) {
                if p.start_frame + p.duration_in_frames == old_end && next_end > p.start_frame && !locked.contains(&p.track_id) {
                    ids.insert(p.id.clone());
                }
            }
        }
    }
    for g in tl.items.iter_mut().filter(|g| ids.contains(&g.id)) {
        let dur = next_end - g.start_frame;
        g.duration_in_frames = dur;
        g.fade_in_frames = g.fade_in_frames.min(dur);
        g.fade_out_frames = g.fade_out_frames.min(dur);
    }
    true
}

/// 修剪到播放头（Q / W）：在播放头所在、最上层（或选中）的片段上修掉左侧 / 右侧；`ripple` 时同轨后面内容前移。
/// 返回被修剪的片段 ID
pub fn trim_to_playhead(tl: &mut Timeline, frame: f64, left_side: bool, ripple: bool, selected: &[String]) -> Option<String> {
    let cut = js_round(frame);
    let locked = locked_tracks(tl);
    let order: std::collections::HashMap<&str, usize> = tl.track_order.iter().enumerate().map(|(k, id)| (id.as_str(), k)).collect();
    let mut candidates: Vec<&TimelineItem> = tl
        .items
        .iter()
        .filter(|i| {
            !locked.contains(&i.track_id)
                && cut > i.start_frame
                && cut < i.start_frame + i.duration_in_frames
                && (selected.is_empty() || selected.contains(&i.id))
        })
        .collect();
    candidates.sort_by_key(|i| order.get(i.track_id.as_str()).copied().unwrap_or(999));
    let target = (*candidates.first()?).clone();
    if left_side {
        let delta = cut - target.start_frame;
        let dur = target.duration_in_frames - delta;
        let src_in = if target.kind.has_source_time() {
            target.src_in_frame + js_round(SpeedMap::new(&target).src_offset(delta as f64))
        } else {
            target.src_in_frame
        };
        let old_end = target.start_frame + target.duration_in_frames;
        for i in tl.items.iter_mut() {
            if i.id == target.id {
                i.transform.shift_keyframes(delta);
                i.start_frame = if ripple { target.start_frame } else { cut };
                i.duration_in_frames = dur;
                i.src_in_frame = src_in;
                i.fade_in_frames = i.fade_in_frames.min(dur);
                i.fade_out_frames = i.fade_out_frames.min(dur);
            } else if ripple && i.track_id == target.track_id && i.start_frame >= old_end {
                i.start_frame = (i.start_frame - delta).max(0);
            }
        }
    } else {
        let dur = cut - target.start_frame;
        let cut_delta = target.duration_in_frames - dur;
        let old_end = target.start_frame + target.duration_in_frames;
        for i in tl.items.iter_mut() {
            if i.id == target.id {
                i.duration_in_frames = dur;
                i.fade_in_frames = i.fade_in_frames.min(dur);
                i.fade_out_frames = i.fade_out_frames.min(dur);
            } else if ripple && i.track_id == target.track_id && i.start_frame >= old_end {
                i.start_frame = (i.start_frame - cut_delta).max(0);
            }
        }
    }
    Some(target.id)
}

// ───────────────────────── 帧率换算 ─────────────────────────

/// 切换时间轴帧率：物理时间不变，所有以帧计的量（片段、入点、关键帧、淡入淡出、转场、标记、倒放来源）按比例换算。
/// 片段按「起点 / 终点」分别取整，首尾相接的片段换算后仍然相接。复合片段的子时间轴保持自己的帧率，展开时再换算
pub fn convert_fps(tl: &mut Timeline, fps: u32) {
    let fps = fps.max(1);
    if tl.fps == fps {
        return;
    }
    let ratio = fps as f64 / tl.fps.max(1) as f64;
    let scale = |f: i64| js_round(f as f64 * ratio);
    tl.fps = fps;
    for i in tl.items.iter_mut() {
        let end = scale(i.start_frame + i.duration_in_frames);
        i.start_frame = scale(i.start_frame);
        i.duration_in_frames = (end - i.start_frame).max(1);
        i.src_in_frame = scale(i.src_in_frame);
        i.fade_in_frames = scale(i.fade_in_frames).min(i.duration_in_frames);
        i.fade_out_frames = scale(i.fade_out_frames).min(i.duration_in_frames);
        for k in i.transform.keyframes.iter_mut() {
            k.frame = scale(k.frame);
        }
        if let Some(r) = i.reversed_from.as_mut() {
            r.src_in_frame = scale(r.src_in_frame);
            r.src_length_frames *= ratio;
        }
    }
    for t in tl.transitions.iter_mut() {
        t.duration_in_frames = scale(t.duration_in_frames).max(1);
    }
    for m in tl.markers.iter_mut() {
        m.from_frame = scale(m.from_frame);
    }
}
