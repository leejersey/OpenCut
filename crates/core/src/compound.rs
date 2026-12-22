//! 复合片段展开（与前端 `editor/compound.ts` 同一规则）。
//!
//! 复合片段：`kind = Sequence`，`source_asset_id` = 子时间轴 ID，`src_in_frame` = 从子时间轴第几帧开始。
//! 合成 / 混音 / 导出前展开成虚拟片段：按复合片段位置平移、裁到其时间范围，轨道插在复合片段所在轨道之上，
//! 外层的位置 / 缩放 / 旋转 / 透明度 / 调色 / 音量与内层组合，外层匀速倍速按比例压缩内层时间；
//! 外层或内层有动画时，组合结果按 `BAKE_STEP` 帧采样烘焙成关键帧。

use crate::keyframes::eval_prop;
use crate::{ClipFilters, ClipKind, ClipTransform, ProjectDoc, SpeedMap, Timeline, TimelineItem, TransformKeyframe};

pub const MAX_COMPOUND_DEPTH: usize = 4;
pub const VIRTUAL_SEP: &str = "::";
/// 组合动画烘焙的采样间隔（帧，线性插值）
pub const BAKE_STEP: i64 = 2;
/// 参与组合的可动画属性分组：只有某组在内层或外层有动画时才生成该组关键帧
const PROP_GROUPS: [&[&str]; 3] = [&["x", "y", "scale", "rotation", "opacity"], &["brightness", "contrast", "saturation"], &["volume"]];

/// 与 JS `Math.round` 一致（.5 向正无穷）
fn js_round(v: f64) -> i64 {
    (v + 0.5).floor() as i64
}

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

/// 外层调色 ∘ 内层调色：亮度 / 对比度 / 饱和度相乘，模糊相加；内层没有 LUT 时沿用外层 LUT
pub fn compose_filters(outer: &ClipFilters, inner: &ClipFilters) -> ClipFilters {
    let lut = if inner.lut_path.is_some() { inner } else { outer };
    ClipFilters {
        brightness: inner.brightness * outer.brightness,
        contrast: inner.contrast * outer.contrast,
        saturation: inner.saturation * outer.saturation,
        blur: inner.blur + outer.blur,
        lut_path: lut.lut_path.clone(),
        lut_strength: lut.lut_strength,
    }
}

fn volume_at(item: &TimelineItem, local: f32) -> f32 {
    eval_prop(&item.transform.keyframes, "volume", local).unwrap_or(item.volume)
}

fn animated(item: &TimelineItem, props: &[&str]) -> bool {
    item.transform.keyframes.iter().any(|k| props.contains(&k.prop.as_str()))
}

fn animated_any(item: &TimelineItem) -> bool {
    PROP_GROUPS.iter().any(|g| animated(item, g))
}

fn is_identity_outer(c: &TimelineItem) -> bool {
    let t = &c.transform;
    let f = &c.filters;
    !animated_any(c)
        && t.x == 0.0
        && t.y == 0.0
        && t.scale_x == 1.0
        && t.scale_y == 1.0
        && t.rotation == 0.0
        && t.opacity == 1.0
        && f.brightness == 1.0
        && f.contrast == 1.0
        && f.saturation == 1.0
        && f.blur == 0.0
        && f.lut_path.is_none()
        && c.volume == 1.0
}

/// 内层片段 i 在复合片段 c 里的组合变换 / 调色 / 音量（同前端 `composeItem`）
#[allow(clippy::too_many_arguments)]
pub fn compose_item(
    c: &TimelineItem,
    i: &TimelineItem,
    cl0: i64,
    head: i64,
    rate: f64,
    duration: i64,
    canvas_w: f32,
    canvas_h: f32,
) -> (ClipTransform, ClipFilters, f32) {
    let at = |f: i64| {
        let cl = (cl0 + f) as f32;
        let il = (head as f64 + f as f64 * rate) as f32;
        let t = compose_transform(&c.transform.at(cl), &i.transform.at(il), canvas_w, canvas_h);
        let fl = compose_filters(&c.filters.at(&c.transform.keyframes, cl), &i.filters.at(&i.transform.keyframes, il));
        (t, fl, volume_at(i, il) * volume_at(c, cl))
    };
    let own_keys: Vec<TransformKeyframe> = i
        .transform
        .keyframes
        .iter()
        .map(|k| TransformKeyframe { frame: js_round((k.frame - head) as f64 / rate), ..k.clone() })
        .collect();
    if is_identity_outer(c) {
        let mut t = i.transform.clone();
        t.keyframes = own_keys;
        return (t, i.filters.clone(), i.volume);
    }
    let (mut t0, f0, v0) = at(0);
    if !animated_any(c) && !animated_any(i) {
        t0.keyframes = own_keys;
        return (t0, f0, v0);
    }
    let composed: Vec<&str> = PROP_GROUPS.iter().flat_map(|g| g.iter().copied()).collect();
    let baked: Vec<&str> =
        PROP_GROUPS.iter().filter(|g| animated(c, g) || animated(i, g)).flat_map(|g| g.iter().copied()).collect();
    let mut keys: Vec<TransformKeyframe> = own_keys.into_iter().filter(|k| !composed.contains(&k.prop.as_str())).collect();
    let mut push = |frame: i64| {
        let (t, f, v) = at(frame);
        for prop in &baked {
            let value = match *prop {
                "x" => t.x,
                "y" => t.y,
                "scale" => t.scale_x,
                "rotation" => t.rotation,
                "opacity" => t.opacity,
                "brightness" => f.brightness,
                "contrast" => f.contrast,
                "saturation" => f.saturation,
                _ => v,
            };
            keys.push(TransformKeyframe { frame, prop: (*prop).to_string(), value, easing: "linear".into() });
        }
    };
    let last = (duration - 1).max(0);
    let mut f = 0;
    while f < last {
        push(f);
        f += BAKE_STEP;
    }
    push(last);
    t0.keyframes = keys;
    (t0, f0, v0)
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
            let mut inner = flatten_inner(doc, sub, depth + 1);
            // 复合片段的入点 / 时长以父时间轴的帧计：子时间轴帧率不同时先换算到父时间轴
            crate::edit::convert_fps(&mut inner, tl.fps);
            let rate = c.playback_rate.max(0.05);
            let from = c.src_in_frame;
            let to = c.src_in_frame as f64 + c.duration_in_frames as f64 * rate;
            // 子时间轴帧 → 复合片段内帧（外层匀速倍速）
            let to_outer = |f: f64| js_round((f - from as f64) / rate);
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
                    let end = ((i.start_frame + i.duration_in_frames) as f64).min(to);
                    if end <= start as f64 {
                        continue;
                    }
                    let cl0 = to_outer(start as f64);
                    let duration = c.duration_in_frames.min(to_outer(end)) - cl0;
                    if duration <= 0 {
                        continue;
                    }
                    let head = start - i.start_frame;
                    let tail_cut = ((i.start_frame + i.duration_in_frames) as f64) > end;
                    let media = i.kind.has_source_time();
                    let (transform, filters, volume) = compose_item(c, i, cl0, head, rate, duration, w, h);
                    let mut v = i.clone();
                    v.id = format!("{}{VIRTUAL_SEP}{}", c.id, i.id);
                    v.track_id = vt.clone();
                    v.start_frame = c.start_frame + cl0;
                    v.duration_in_frames = duration;
                    if media {
                        v.src_in_frame = js_round(i.src_in_frame as f64 + SpeedMap::new(i).src_offset(head as f64));
                    }
                    v.playback_rate = i.playback_rate * rate;
                    v.transform = transform;
                    v.filters = filters;
                    v.volume = volume;
                    v.fade_in_frames = if head > 0 { 0 } else { js_round(i.fade_in_frames as f64 / rate) };
                    v.fade_out_frames = if tail_cut { 0 } else { js_round(i.fade_out_frames as f64 / rate) };
                    v.disabled = i.disabled || c.disabled;
                    v.link_group = i.link_group.as_ref().map(|g| format!("{}{VIRTUAL_SEP}{g}", c.id));
                    out.items.push(v);
                }
                for t in inner.transitions.iter().filter(|t| &t.track_id == inner_track) {
                    let mut nt = t.clone();
                    nt.id = format!("{}{VIRTUAL_SEP}{}", c.id, t.id);
                    nt.track_id = vt.clone();
                    nt.duration_in_frames = js_round(t.duration_in_frames as f64 / rate).max(1);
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

/// 打包为复合片段（同前端 `packCompound`）：选中片段（连同关联片段）移进新的子时间轴，原位置换成一个复合片段。
/// 返回复合片段 ID；没有可打包的片段时返回 None。
pub fn pack_compound(doc: &mut ProjectDoc, timeline_id: &str, item_ids: &[String], compound_id: &str, sub_id: &str) -> Option<String> {
    let tl_idx = doc.timelines.iter().position(|t| t.id == timeline_id)?;
    let tl = doc.timelines[tl_idx].clone();
    let mut wanted: std::collections::HashSet<String> = item_ids.iter().cloned().collect();
    for i in &tl.items {
        if wanted.contains(&i.id) {
            if let Some(g) = &i.link_group {
                for p in tl.items.iter().filter(|p| p.link_group.as_ref() == Some(g)) {
                    wanted.insert(p.id.clone());
                }
            }
        }
    }
    let locked = |i: &TimelineItem| tl.tracks.get(&i.track_id).is_some_and(|t| t.locked);
    let sel: Vec<TimelineItem> = tl.items.iter().filter(|i| wanted.contains(&i.id) && !locked(i)).cloned().collect();
    if sel.is_empty() {
        return None;
    }
    let min_start = sel.iter().map(|i| i.start_frame).min().unwrap_or(0);
    let max_end = sel.iter().map(|i| i.start_frame + i.duration_in_frames).max().unwrap_or(0);
    let used: Vec<String> = tl.track_order.iter().filter(|t| sel.iter().any(|i| &&i.track_id == t)).cloned().collect();
    let host = used
        .iter()
        .rev()
        .find(|t| tl.tracks.get(*t).is_some_and(|f| f.kind == crate::TrackKind::Video))
        .cloned()
        .unwrap_or_else(|| sel[0].track_id.clone());
    let n = doc.timelines.iter().filter(|t| t.is_compound).count() + 1;
    let sel_ids: std::collections::HashSet<String> = sel.iter().map(|i| i.id.clone()).collect();
    let mut sub = tl.clone();
    sub.id = sub_id.to_string();
    sub.name = format!("复合片段 {n}");
    sub.order = doc.timelines.iter().map(|t| t.order).max().unwrap_or(0) + 1;
    sub.is_compound = true;
    sub.track_order = used.clone();
    sub.tracks = used
        .iter()
        .filter_map(|t| tl.tracks.get(t).map(|f| (t.clone(), crate::TrackFlags { locked: false, ..f.clone() })))
        .collect();
    sub.items = sel.iter().map(|i| TimelineItem { start_frame: i.start_frame - min_start, ..i.clone() }).collect();
    sub.transitions = tl
        .transitions
        .iter()
        .filter(|t| sel_ids.contains(&t.outgoing_item_id) && sel_ids.contains(&t.incoming_item_id))
        .cloned()
        .collect();
    sub.markers = Vec::new();
    let mut c = sel[0].clone();
    c.id = compound_id.to_string();
    c.kind = ClipKind::Sequence;
    c.track_id = host;
    c.start_frame = min_start;
    c.duration_in_frames = max_end - min_start;
    c.src_in_frame = 0;
    c.playback_rate = 1.0;
    c.source_asset_id = Some(sub.id.clone());
    c.text = None;
    c.transform = ClipTransform::default();
    c.filters = crate::ClipFilters::default();
    c.volume = 1.0;
    c.fade_in_frames = 0;
    c.fade_out_frames = 0;
    c.disabled = false;
    c.label = Some(sub.name.clone());
    c.link_group = None;
    c.audio_detached = false;
    c.reversed_from = None;
    let first_idx = tl.items.iter().position(|i| sel_ids.contains(&i.id)).unwrap_or(0);
    let main = &mut doc.timelines[tl_idx];
    main.items.retain(|i| !sel_ids.contains(&i.id));
    let at = first_idx.min(main.items.len());
    main.items.insert(at, c);
    main.transitions.retain(|t| !sel_ids.contains(&t.outgoing_item_id) && !sel_ids.contains(&t.incoming_item_id));
    doc.timelines.push(sub);
    Some(compound_id.to_string())
}

/// 解包（同前端 `unpackCompound`）：内层片段放回原轨道（外层效果已烘焙进内层），子时间轴没有其他引用时删除。
/// 返回放回的片段 ID。
pub fn unpack_compound(doc: &mut ProjectDoc, timeline_id: &str, compound_id: &str, suffix: &str) -> Result<Vec<String>, String> {
    let tl_idx = doc.timelines.iter().position(|t| t.id == timeline_id).ok_or("未找到时间轴")?;
    let tl = doc.timelines[tl_idx].clone();
    let c = tl.items.iter().find(|i| i.id == compound_id).cloned().ok_or_else(|| format!("未找到片段: {compound_id}"))?;
    if !is_compound(&c) {
        return Err("该片段不是复合片段".into());
    }
    if tl.tracks.get(&c.track_id).is_some_and(|t| t.locked) {
        return Err("片段所在轨道已锁定".into());
    }
    let mut solo = tl.clone();
    solo.items = vec![c.clone()];
    solo.track_order = vec![c.track_id.clone()];
    solo.tracks = tl.tracks.iter().filter(|(k, _)| **k == c.track_id).map(|(k, v)| (k.clone(), v.clone())).collect();
    solo.transitions = Vec::new();
    let flat = flatten_inner(doc, &solo, 0);
    let prefix = format!("{}{VIRTUAL_SEP}{}{VIRTUAL_SEP}", c.track_id, c.id);
    let mut tracks = tl.tracks.clone();
    let mut track_order = tl.track_order.clone();
    let mut real_track = |vt: &str| -> String {
        let inner = vt.strip_prefix(&prefix).unwrap_or(vt).to_string();
        if !tracks.contains_key(&inner) {
            if let Some(f) = flat.tracks.get(vt) {
                tracks.insert(inner.clone(), crate::TrackFlags { locked: false, ..f.clone() });
            }
            let at = track_order.iter().position(|t| *t == c.track_id).unwrap_or(0);
            track_order.insert(at, inner.clone());
        }
        inner
    };
    let strip = |id: &str| format!("{}_{suffix}", id.rsplit(VIRTUAL_SEP).next().unwrap_or(id));
    let mut unpacked = Vec::new();
    for i in &flat.items {
        let mut v = i.clone();
        v.id = strip(&i.id);
        v.track_id = real_track(&i.track_id);
        v.link_group = i.link_group.as_ref().map(|g| strip(g));
        unpacked.push(v);
    }
    let mut new_transitions = Vec::new();
    for t in &flat.transitions {
        let mut nt = t.clone();
        nt.id = strip(&t.id);
        nt.track_id = real_track(&t.track_id);
        nt.outgoing_item_id = strip(&t.outgoing_item_id);
        nt.incoming_item_id = strip(&t.incoming_item_id);
        new_transitions.push(nt);
    }
    let ids: Vec<String> = unpacked.iter().map(|i| i.id.clone()).collect();
    let main = &mut doc.timelines[tl_idx];
    let idx = main.items.iter().position(|i| i.id == c.id).unwrap_or(main.items.len());
    main.items.remove(idx);
    for (k, v) in unpacked.into_iter().enumerate() {
        main.items.insert(idx + k, v);
    }
    main.tracks = tracks;
    main.track_order = track_order;
    main.transitions.extend(new_transitions);
    let sub_id = c.source_asset_id.clone().unwrap_or_default();
    let still_used = doc.timelines.iter().any(|t| t.items.iter().any(|i| is_compound(i) && i.source_asset_id.as_deref() == Some(sub_id.as_str())));
    if !still_used {
        doc.timelines.retain(|t| t.id != sub_id);
    }
    Ok(ids)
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

    #[test]
    fn pack_then_unpack_round_trips() {
        let mut doc = ProjectDoc::new("复合");
        let tl_id = doc.timelines[0].id.clone();
        doc.timelines[0].items = vec![clip("a", "V1", 0, 90, 0), clip("b", "V1", 90, 60, 200), clip("c", "V1", 150, 30, 0)];
        let id = pack_compound(&mut doc, &tl_id, &["b".into(), "c".into()], "C", "sub").unwrap();
        let main = &doc.timelines[0];
        assert_eq!(main.items.len(), 2);
        let c = main.items.iter().find(|i| i.id == id).unwrap();
        assert_eq!((c.kind.clone(), c.start_frame, c.duration_in_frames), (ClipKind::Sequence, 90, 90));
        let sub = doc.timelines.iter().find(|t| t.id == "sub").unwrap();
        assert_eq!(sub.items.iter().map(|i| i.start_frame).collect::<Vec<_>>(), vec![0, 60]);
        let ids = unpack_compound(&mut doc, &tl_id, "C", "u").unwrap();
        assert_eq!(ids, vec!["b_u".to_string(), "c_u".to_string()]);
        let main = &doc.timelines[0];
        let b = main.items.iter().find(|i| i.id == "b_u").unwrap();
        assert_eq!((b.track_id.as_str(), b.start_frame, b.duration_in_frames, b.src_in_frame), ("V1", 90, 60, 200));
        assert!(!doc.timelines.iter().any(|t| t.id == "sub"), "没有其他引用时删除子时间轴");
    }

    #[test]
    fn outer_keyframes_filters_and_speed_compose_like_the_editor() {
        let mut doc = ProjectDoc::new("复合");
        let mut sub = Timeline::new_default("sub1", "复合片段 1");
        sub.is_compound = true;
        sub.items = vec![clip("x", "V1", 0, 100, 500), clip("y", "V2", 50, 100, 0)];
        sub.items[0].filters.brightness = 1.5;
        sub.items[1].transform.keyframes = vec![
            TransformKeyframe { frame: 0, prop: "x".into(), value: 0.0, easing: "linear".into() },
            TransformKeyframe { frame: 100, prop: "x".into(), value: 50.0, easing: "linear".into() },
        ];
        let mut c = clip("C", "V1", 90, 120, 30);
        c.kind = ClipKind::Sequence;
        c.source_asset_id = Some("sub1".into());
        c.transform.keyframes = vec![
            TransformKeyframe { frame: 0, prop: "opacity".into(), value: 0.0, easing: "linear".into() },
            TransformKeyframe { frame: 120, prop: "opacity".into(), value: 1.0, easing: "linear".into() },
        ];
        c.filters.brightness = 1.2;
        doc.timelines[0].items = vec![c.clone()];
        doc.timelines.push(sub);

        let flat = flatten_timeline(&doc, &doc.timelines[0]).unwrap();
        let y = flat.items.iter().find(|i| i.id == "C::y").unwrap();
        for f in [0.0_f32, 10.0, 41.0, 99.0] {
            let t = y.transform.at(f);
            assert!((t.opacity - (20.0 + f) / 120.0).abs() < 0.01, "外层透明度按帧变化 @{f}");
            assert!((t.x - f * 0.5).abs() < 0.01, "内层动画保留 @{f}");
        }
        let x = flat.items.iter().find(|i| i.id == "C::x").unwrap();
        assert!((x.filters.brightness - 1.8).abs() < 1e-5);

        // 2 倍速：60 帧覆盖子时间轴 [30,150)
        doc.timelines[0].items[0].playback_rate = 2.0;
        doc.timelines[0].items[0].duration_in_frames = 60;
        let flat = flatten_timeline(&doc, &doc.timelines[0]).unwrap();
        let get = |id: &str| flat.items.iter().find(|i| i.id == id).unwrap().clone();
        let x = get("C::x");
        assert_eq!((x.start_frame, x.duration_in_frames, x.src_in_frame), (90, 35, 530));
        assert_eq!(x.playback_rate, 2.0);
        let y = get("C::y");
        assert_eq!((y.start_frame, y.duration_in_frames), (100, 50));
    }
}
