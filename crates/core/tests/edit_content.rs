//! 剪辑内容正确性：不比较两套实现是否一致，而是展开时间轴后逐个时间点核对「实际播放的是哪个素材的第几秒」。

use opencut_core::{compound, edit, ProjectDoc, Timeline, TimelineItem};
use serde_json::json;

const FPS: u32 = 30;

fn clip(id: &str, asset: &str, start: i64, dur: i64, src: i64) -> TimelineItem {
    serde_json::from_value(json!({
        "id": id, "kind": "video", "trackId": "V1", "startFrame": start, "durationInFrames": dur,
        "srcInFrame": src, "playbackRate": 1.0, "sourceAssetId": asset, "volume": 1.0,
        "fadeInFrames": 0, "fadeOutFrames": 0
    }))
    .unwrap()
}

/// 主时间轴：复合片段 C = A(2 秒，源 10 秒起) + B(2 秒，源 100 秒起)
fn packed() -> ProjectDoc {
    let mut doc = ProjectDoc::new("内容");
    let id = doc.active_timeline_id.clone();
    let tl = &mut doc.timelines[0];
    tl.fps = FPS;
    tl.items = vec![clip("a", "A", 0, 60, 300), clip("b", "B", 60, 60, 3000)];
    compound::pack_compound(&mut doc, &id, &["a".into(), "b".into()], "C", "sub").unwrap();
    doc
}

fn main_tl(doc: &mut ProjectDoc) -> &mut Timeline {
    let id = doc.active_timeline_id.clone();
    doc.timelines.iter_mut().find(|t| t.id == id).unwrap()
}

/// 第 `sec` 秒播放的内容：(素材, 源秒)
fn playing(doc: &ProjectDoc, sec: f64) -> Vec<(String, f64)> {
    let tl = doc.timelines.iter().find(|t| t.id == doc.active_timeline_id).unwrap();
    let flat = compound::flattened(doc, tl);
    let fps = flat.fps as f64;
    let f = sec * fps;
    let mut out: Vec<(String, f64)> = flat
        .items
        .iter()
        .filter(|i| f >= i.start_frame as f64 && f < (i.start_frame + i.duration_in_frames) as f64)
        .map(|i| {
            let local = f - i.start_frame as f64;
            let src = i.src_in_frame as f64 + opencut_core::SpeedMap::new(i).src_offset(local);
            (i.source_asset_id.clone().unwrap(), src / fps)
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// `after` 在 [0, len) 秒播放的内容与 `before` 从 `shift` 秒开始的内容相同（允许 1.5 帧取整误差）
fn assert_same_content(before: &ProjectDoc, after: &ProjectDoc, shift: f64, len: f64, what: &str) {
    let mut t = 0.05;
    while t < len {
        let (a, b) = (playing(before, t + shift), playing(after, t));
        assert!(!b.is_empty(), "{what}：{t:.2}s 处没有画面");
        assert_eq!(a.len(), b.len(), "{what}：{t:.2}s 处片段数不同 {a:?} / {b:?}");
        for (x, y) in a.iter().zip(&b) {
            assert_eq!(x.0, y.0, "{what}：{t:.2}s 处素材不对");
            assert!((x.1 - y.1).abs() < 1.5 / 24.0, "{what}：{t:.2}s 处源时间 {:.3} ≠ {:.3}", y.1, x.1);
        }
        t += 0.1;
    }
}

#[test]
fn splitting_a_compound_does_not_change_what_plays() {
    for (rate, dur, cut) in [(1.0, 120, 60), (1.0, 120, 37), (2.0, 60, 30), (0.5, 240, 100)] {
        let mut before = packed();
        let c = &mut main_tl(&mut before).items[0];
        c.playback_rate = rate;
        c.duration_in_frames = dur;
        let mut after = before.clone();
        edit::split_linked(main_tl(&mut after), "C", cut, "C2").unwrap();
        assert_same_content(&before, &after, 0.0, dur as f64 / FPS as f64, &format!("分割 {rate}x @{cut}"));
    }
}

#[test]
fn trimming_a_compound_keeps_the_remaining_content() {
    let before = packed();
    let mut q = before.clone();
    edit::trim_to_playhead(main_tl(&mut q), 60.0, true, true, &[]).unwrap();
    assert_same_content(&before, &q, 2.0, 2.0, "修剪到播放头（左）");

    let mut t = before.clone();
    assert!(edit::trim_left(main_tl(&mut t), "C", 45.0, false));
    main_tl(&mut t).items[0].start_frame = 0;
    assert_same_content(&before, &t, 1.5, 2.5, "左边缘修剪");
    // 往回拉不能越过复合片段内容的开头
    edit::trim_left(main_tl(&mut t), "C", -500.0, false);
    assert!(main_tl(&mut t).items[0].src_in_frame >= 0);
}

#[test]
fn rolling_between_compound_halves_does_not_change_what_plays() {
    let before = packed();
    let mut after = before.clone();
    edit::split_linked(main_tl(&mut after), "C", 60, "C2").unwrap();
    assert_eq!(main_tl(&mut after).roll_cut("C", "C2", -20, None), -20);
    assert_same_content(&before, &after, 0.0, 4.0, "滚动编辑");
}

#[test]
fn changing_fps_keeps_physical_time_and_content() {
    for fps in [60, 24, 25, 50] {
        let before = packed();
        let mut after = before.clone();
        edit::convert_fps(main_tl(&mut after), fps);
        assert_eq!(main_tl(&mut after).fps, fps);
        assert_same_content(&before, &after, 0.0, 4.0, &format!("30 → {fps}fps"));
        assert!(playing(&after, 4.1).is_empty());
        // 切换帧率后再分割、解包，内容仍然不变
        let mut split = after.clone();
        edit::split_linked(main_tl(&mut split), "C", 2 * fps as i64, "C2").unwrap();
        assert_same_content(&before, &split, 0.0, 4.0, &format!("{fps}fps 后分割"));
        let id = after.active_timeline_id.clone();
        compound::unpack_compound(&mut after, &id, "C", "u").unwrap();
        assert_same_content(&before, &after, 0.0, 4.0, &format!("{fps}fps 后解包"));
    }
}

#[test]
fn changing_fps_converts_everything_measured_in_frames() {
    let mut tl = Timeline::new_default("t", "t");
    tl.fps = 30;
    // 7 段 5 帧的碎片：起点与时长分开取整会产生缝隙 / 重叠
    tl.items = (0..7).map(|k| clip(&format!("c{k}"), "A", k * 5, 5, k * 50)).collect();
    tl.items[0].transform.keyframes = serde_json::from_value(json!([
        { "frame": 0, "prop": "x", "value": 0.0 }, { "frame": 4, "prop": "x", "value": 9.0 }
    ]))
    .unwrap();
    tl.items[1].reversed_from = serde_json::from_value(json!({ "assetId": "S", "srcInFrame": 90, "srcLengthFrames": 30.0 })).unwrap();
    tl.transitions = serde_json::from_value(json!([
        { "id": "t", "type": "crossfade", "durationInFrames": 4, "outgoingItemId": "c0", "incomingItemId": "c1", "trackId": "V1", "enabled": true }
    ]))
    .unwrap();
    tl.markers = serde_json::from_value(json!([{ "id": "m", "fromFrame": 15, "label": "m" }])).unwrap();
    edit::convert_fps(&mut tl, 50);
    for w in tl.items.windows(2) {
        assert_eq!(w[0].start_frame + w[0].duration_in_frames, w[1].start_frame, "首尾相接的片段保持相接");
    }
    assert_eq!(tl.items[0].transform.keyframes[1].frame, 7, "关键帧");
    assert_eq!(tl.transitions[0].duration_in_frames, 7, "转场时长");
    assert_eq!(tl.markers[0].from_frame, 25, "标记");
    let r = tl.items[1].reversed_from.as_ref().unwrap();
    assert_eq!((r.src_in_frame, r.src_length_frames), (150, 50.0), "倒放来源区间");
}

fn on(track: &str, mut i: TimelineItem) -> TimelineItem {
    i.track_id = track.into();
    i
}
fn pack(doc: &mut ProjectDoc, ids: &[&str], c: &str, sub: &str) -> Result<String, String> {
    let id = doc.active_timeline_id.clone();
    compound::pack_compound(doc, &id, &ids.iter().map(|s| s.to_string()).collect::<Vec<_>>(), c, sub)
}
fn unpack(doc: &mut ProjectDoc, c: &str) -> Vec<String> {
    let id = doc.active_timeline_id.clone();
    compound::unpack_compound(doc, &id, c, "u").unwrap()
}
/// 片段编号不重复、都在存在的轨道上、同一条轨道上不重叠
fn assert_sound(doc: &ProjectDoc) {
    for tl in &doc.timelines {
        let ids: std::collections::HashSet<_> = tl.items.iter().map(|i| &i.id).collect();
        assert_eq!(ids.len(), tl.items.len(), "片段编号重复");
        for a in &tl.items {
            assert!(tl.tracks.contains_key(&a.track_id) && tl.track_order.contains(&a.track_id), "轨道不存在: {}", a.track_id);
            assert!(!a.track_id.contains("::"), "不应留下虚拟轨道 {}", a.track_id);
            for b in tl.items.iter().filter(|b| b.id != a.id && b.track_id == a.track_id) {
                let apart = a.start_frame + a.duration_in_frames <= b.start_frame || b.start_frame + b.duration_in_frames <= a.start_frame;
                assert!(apart, "{} 与 {} 在 {} 上重叠", a.id, b.id, a.track_id);
            }
        }
    }
}

#[test]
fn unpacking_nested_copies_peels_one_layer_and_keeps_every_clip() {
    let mut doc = packed();
    let mut copy = main_tl(&mut doc).items[0].clone();
    copy.id = "C2".into();
    copy.start_frame = 120;
    main_tl(&mut doc).items.push(copy);
    pack(&mut doc, &["C", "C2"], "Both", "sub2").unwrap();
    let before = doc.clone();
    assert_eq!(unpack(&mut doc, "Both"), ["C_u", "C2_u"], "拆出来的是原来的两个复合片段");
    assert_sound(&doc);
    assert_same_content(&before, &doc, 0.0, 8.0, "拆外层");
    // 再各拆一次：两份内容互不干扰，得到 4 个独立片段
    unpack(&mut doc, "C_u");
    assert_same_content(&before, &doc, 0.0, 8.0, "拆第一份");
    let id = doc.active_timeline_id.clone();
    compound::unpack_compound(&mut doc, &id, "C2_u", "w").unwrap();
    assert_sound(&doc);
    assert_eq!(main_tl(&mut doc).items.len(), 4);
    assert_same_content(&before, &doc, 0.0, 8.0, "全部拆开");
    assert_eq!(doc.timelines.len(), 1, "没有引用的子时间轴都已删除");
}

#[test]
fn unpacking_a_nested_compound_keeps_outer_speed_trim_and_animation() {
    let mut doc = packed();
    main_tl(&mut doc).items.push(clip("d", "D", 120, 60, 900));
    pack(&mut doc, &["C", "d"], "O", "sub2").unwrap();
    {
        // 外层：裁掉前 1 秒、2 倍速、半透明并带位移动画
        let o = &mut main_tl(&mut doc).items[0];
        o.src_in_frame = 30;
        o.playback_rate = 2.0;
        o.duration_in_frames = 75;
        o.transform.opacity = 0.5;
        o.transform.keyframes = serde_json::from_value(json!([
            { "frame": 0, "prop": "x", "value": 0.0, "easing": "linear" }, { "frame": 70, "prop": "x", "value": 70.0, "easing": "linear" }
        ]))
        .unwrap();
    }
    let before = doc.clone();
    unpack(&mut doc, "O");
    assert_sound(&doc);
    assert_same_content(&before, &doc, 0.0, 2.5, "外层裁剪 + 倍速");
    let look = |doc: &ProjectDoc, f: i64| {
        let tl = doc.timelines.iter().find(|t| t.id == doc.active_timeline_id).unwrap();
        let flat = compound::flattened(doc, tl);
        let i = flat.items.iter().find(|i| f >= i.start_frame && f < i.start_frame + i.duration_in_frames).unwrap();
        let t = i.transform.at((f - i.start_frame) as f32);
        (t.x, t.opacity)
    };
    for f in [0, 10, 33, 50, 70] {
        let (a, b) = (look(&before, f), look(&doc, f));
        assert!((a.0 - b.0).abs() < 0.6 && (a.1 - b.1).abs() < 0.01, "第 {f} 帧画面位置 {a:?} ≠ {b:?}");
    }
}

#[test]
fn unpacking_after_a_move_never_lands_on_other_clips() {
    // 打包主轨 + 上层轨，把复合片段挪到 V2、压在主轨别的内容上方，再解包
    let mut doc = ProjectDoc::new("挪动");
    main_tl(&mut doc).fps = FPS;
    main_tl(&mut doc).items =
        vec![clip("m", "M", 0, 120, 0), clip("a", "A", 120, 60, 300), on("V2", clip("b", "B", 130, 30, 600)), on("A1", clip("s", "S", 120, 60, 90))];
    pack(&mut doc, &["a", "b", "s"], "C", "sub").unwrap();
    let c = main_tl(&mut doc).items.iter_mut().find(|i| i.id == "C").unwrap();
    (c.track_id, c.start_frame) = ("V2".into(), 20);
    // 原来的音频轨上后来放了别的声音
    main_tl(&mut doc).items.push(on("A1", clip("new", "N", 0, 60, 0)));
    let before = doc.clone();
    unpack(&mut doc, "C");
    assert_sound(&doc);
    assert_same_content(&before, &doc, 0.0, 4.0, "挪动后解包");
    let tl = main_tl(&mut doc);
    let track = |id: &str| tl.items.iter().find(|i| i.id == id).unwrap().track_id.clone();
    let pos = |t: &str| tl.track_order.iter().position(|x| x == t).unwrap();
    assert_eq!((track("a_u").as_str(), track("m").as_str()), ("V2", "V1"), "主轨内容不受影响");
    assert!(pos(&track("b_u")) < pos("V2"), "上下层次不变");
    assert!(track("s_u") != "A1" && tl.tracks[&track("s_u")].kind == opencut_core::TrackKind::Audio);

    // 原轨道锁定时也不往里放
    let mut doc = before.clone();
    main_tl(&mut doc).tracks.get_mut("A1").unwrap().locked = true;
    let a1 = |d: &mut ProjectDoc| main_tl(d).items.iter().filter(|i| i.track_id == "A1").count();
    let n = a1(&mut doc);
    unpack(&mut doc, "C");
    assert_eq!(a1(&mut doc), n);
}

#[test]
fn packing_deeper_than_can_be_played_is_refused() {
    let mut doc = packed();
    let mut top = "C".to_string();
    for k in 2..=compound::MAX_COMPOUND_DEPTH {
        top = pack(&mut doc, &[&top], &format!("C{k}"), &format!("s{k}")).unwrap();
        assert!(!playing(&doc, 1.0).is_empty(), "{k} 层仍能播放");
    }
    let before = doc.clone();
    assert!(pack(&mut doc, &[&top], "X", "sx").unwrap_err().contains("层"));
    assert_eq!(doc, before, "拒绝时工程不变");
}
