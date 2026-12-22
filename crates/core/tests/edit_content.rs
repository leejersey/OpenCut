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
