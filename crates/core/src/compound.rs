//! 复合片段展开（与前端 `editor/compound.ts` 同一规则）。
//!
//! 复合片段：`kind = Sequence`，`source_asset_id` = 子时间轴 ID，`src_in_frame` = 从子时间轴第几帧开始。
//! 合成 / 混音 / 导出前展开成虚拟片段：按复合片段位置平移、裁到其时间范围，轨道插在复合片段所在轨道之上，
//! 外层的位置 / 缩放 / 旋转 / 透明度 / 音量与内层组合。

use crate::{ClipKind, ClipTransform, ProjectDoc, SpeedMap, Timeline, TimelineItem};

pub const MAX_COMPOUND_DEPTH: usize = 4;
pub const VIRTUAL_SEP: &str = "::";

pub fn is_compound(item: &TimelineItem) -> bool {
    item.kind == ClipKind::Sequence && item.source_asset_id.is_some()
}

/// 外层变换 ∘ 内层变换（画布百分比坐标，按画布宽高换算旋转）
pub fn compose_transform(outer: &ClipTransform, inner: &ClipTransform, canvas_w: f32, canvas_h: f32) -> ClipTransform {
    let rad = outer.rotation.to_radians();
    let px = inner.x / 100.0 * canvas_w * outer.scale_x;
    let py = inner.y / 100.0 * canvas_h * outer.scale_y;
    let rx = px * rad.cos() - py * rad.sin();
    let ry = px * rad.sin() + py * rad.cos();
    ClipTransform {
        x: outer.x + rx / canvas_w * 100.0,
        y: outer.y + ry / canvas_h * 100.0,
        scale_x: inner.scale_x * outer.scale_x,
        scale_y: inner.scale_y * outer.scale_y,
        rotation: inner.rotation + outer.rotation,
        opacity: inner.opacity * outer.opacity,
        ..inner.clone()
    }
}

/// 时间轴里是否有复合片段
pub fn has_compounds(tl: &Timeline) -> bool {
    tl.items.iter().any(is_compound)
}

/// 展开复合片段；没有复合片段时返回 None（调用方继续用原时间轴，避免拷贝）
pub fn flatten_timeline(doc: &ProjectDoc, tl: &Timeline) -> Option<Timeline> {
    if !has_compounds(tl) {
        return None;
    }
    Some(flatten_inner(doc, tl, 0))
}

/// 返回展开后的时间轴（借用或拷贝）
pub fn flattened<'a>(doc: &ProjectDoc, tl: &'a Timeline) -> std::borrow::Cow<'a, Timeline> {
    match flatten_timeline(doc, tl) {
        Some(t) => std::borrow::Cow::Owned(t),
        None => std::borrow::Cow::Borrowed(tl),
    }
}

/// 展开工程里的活跃时间轴：返回替换后的工程（没有复合片段时 None）
pub fn flatten_active(doc: &ProjectDoc) -> Option<ProjectDoc> {
    let tl = doc.timelines.iter().find(|t| t.id == doc.active_timeline_id)?;
    let flat = flatten_timeline(doc, tl)?;
    let mut out = doc.clone();
    if let Some(slot) = out.timelines.iter_mut().find(|t| t.id == flat.id) {
        *slot = flat;
    }
    Some(out)
}

fn flatten_inner(doc: &ProjectDoc, tl: &Timeline, depth: usize) -> Timeline {
    if depth >= MAX_COMPOUND_DEPTH || !has_compounds(tl) {
        return tl.clone();
    }
    let mut out = tl.clone();
    out.items = Vec::new();
    out.track_order = Vec::new();
    let (w, h) = (tl.width.max(1) as f32, tl.height.max(1) as f32);
    for track_id in &tl.track_order {
        let parent = tl.tracks.get(track_id).cloned();
        for c in tl.items.iter().filter(|i| &i.track_id == track_id && is_compound(i)) {
            let Some(sub) = doc.timelines.iter().find(|t| Some(&t.id) == c.source_asset_id.as_ref()) else { continue };
            if sub.id == tl.id {
                continue;
            }
            let inner = flatten_inner(doc, sub, depth + 1);
            let from = c.src_in_frame;
            let to = c.src_in_frame + c.duration_in_frames;
            // 外层动画取复合片段中点的值（外层关键帧完整支持待做）
            let outer_t = c.transform.at((c.duration_in_frames / 2) as f32);
            for inner_track in &inner.track_order {
                let Some(flags) = inner.tracks.get(inner_track) else { continue };
                let vt = format!("{track_id}{VIRTUAL_SEP}{}{VIRTUAL_SEP}{inner_track}", c.id);
                let mut f = flags.clone();
                f.hidden = f.hidden || parent.as_ref().is_some_and(|p| p.hidden);
                f.muted = f.muted || parent.as_ref().is_some_and(|p| p.muted);
                f.locked = true;
                out.tracks.insert(vt.clone(), f);
                out.track_order.push(vt.clone());
                for i in inner.items.iter().filter(|x| &x.track_id == inner_track) {
                    let start = i.start_frame.max(from);
                    let end = (i.start_frame + i.duration_in_frames).min(to);
                    if end <= start {
                        continue;
                    }
                    let head = start - i.start_frame;
                    let tail_cut = i.start_frame + i.duration_in_frames > end;
                    let media = matches!(i.kind, ClipKind::Video | ClipKind::Audio);
                    let mut shifted = i.transform.clone();
                    for k in shifted.keyframes.iter_mut() {
                        k.frame -= head;
                    }
                    let mut v = i.clone();
                    v.id = format!("{}{VIRTUAL_SEP}{}", c.id, i.id);
                    v.track_id = vt.clone();
                    v.start_frame = c.start_frame + (start - from);
                    v.duration_in_frames = end - start;
                    if media {
                        v.src_in_frame = (i.src_in_frame as f64 + SpeedMap::new(i).src_offset(head as f64)).round() as i64;
                    }
                    v.transform = compose_transform(&outer_t, &shifted, w, h);
                    v.volume = i.volume * c.volume;
                    v.fade_in_frames = if head > 0 { 0 } else { i.fade_in_frames };
                    v.fade_out_frames = if tail_cut { 0 } else { i.fade_out_frames };
                    v.disabled = i.disabled || c.disabled;
                    v.link_group = i.link_group.as_ref().map(|g| format!("{}{VIRTUAL_SEP}{g}", c.id));
                    out.items.push(v);
                }
                for t in inner.transitions.iter().filter(|t| &t.track_id == inner_track) {
                    let mut nt = t.clone();
                    nt.id = format!("{}{VIRTUAL_SEP}{}", c.id, t.id);
                    nt.track_id = vt.clone();
                    nt.outgoing_item_id = format!("{}{VIRTUAL_SEP}{}", c.id, t.outgoing_item_id);
                    nt.incoming_item_id = format!("{}{VIRTUAL_SEP}{}", c.id, t.incoming_item_id);
                    out.transitions.push(nt);
                }
            }
        }
        out.track_order.push(track_id.clone());
        out.items.extend(tl.items.iter().filter(|i| &i.track_id == track_id && !is_compound(i)).cloned());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(id: &str, track: &str, start: i64, dur: i64, src: i64) -> TimelineItem {
        serde_json::from_value(serde_json::json!({
            "id": id, "kind": "video", "trackId": track, "startFrame": start, "durationInFrames": dur,
            "srcInFrame": src, "playbackRate": 1.0, "sourceAssetId": "talk", "volume": 1.0,
            "fadeInFrames": 0, "fadeOutFrames": 0
        }))
        .unwrap()
    }

    #[test]
    fn flattens_nested_compounds_like_the_editor() {
        let mut doc = ProjectDoc::new("复合");
        let mut sub = Timeline::new_default("sub1", "复合片段 1");
        sub.is_compound = true;
        sub.items = vec![clip("x", "V1", 0, 100, 500), clip("y", "V2", 50, 100, 0)];
        let mut sub2 = Timeline::new_default("sub2", "复合片段 2");
        sub2.is_compound = true;
        sub2.items = vec![clip("z", "V1", 0, 40, 900)];
        let mut c2 = clip("C2", "V1", 100, 40, 0);
        c2.kind = ClipKind::Sequence;
        c2.source_asset_id = Some("sub2".into());
        sub.items.push(c2);
        let mut c = clip("C", "V1", 90, 120, 30);
        c.kind = ClipKind::Sequence;
        c.source_asset_id = Some("sub1".into());
        c.transform.x = 10.0;
        c.transform.scale_x = 0.5;
        c.transform.scale_y = 0.5;
        c.volume = 0.5;
        sub.items[0].transform.x = 20.0;
        let main = &mut doc.timelines[0];
        main.items = vec![clip("a", "V1", 0, 90, 0), c];
        doc.timelines.push(sub);
        doc.timelines.push(sub2);

        let flat = flatten_timeline(&doc, &doc.timelines[0]).expect("有复合片段");
        let get = |id: &str| flat.items.iter().find(|i| i.id == id).unwrap().clone();
        assert!(!flat.items.iter().any(|i| i.kind == ClipKind::Sequence));
        let x = get("C::x");
        assert_eq!((x.start_frame, x.duration_in_frames, x.src_in_frame), (90, 70, 530));
        assert!((x.transform.x - 20.0).abs() < 1e-4, "10 + 20 × 0.5");
        assert_eq!(x.volume, 0.5);
        let y = get("C::y");
        assert_eq!((y.start_frame, y.duration_in_frames), (110, 100));
        let z = get("C::C2::z");
        assert_eq!((z.start_frame, z.duration_in_frames, z.src_in_frame), (160, 40, 900));
        let pos = |t: &str| flat.track_order.iter().position(|x| x == t).unwrap();
        assert!(pos(&y.track_id) < pos(&x.track_id) && pos(&x.track_id) < pos("V1"));
        assert!(flatten_timeline(&doc, &doc.timelines[2]).is_none());
    }
}
