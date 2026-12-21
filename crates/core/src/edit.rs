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

