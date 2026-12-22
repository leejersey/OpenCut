//! 口播粗剪后的跨轨联动：把主口播轨「旧时间轴帧 → 新时间轴帧」的映射套用到其他轨道。
//!
//! B-Roll、贴纸、音效、标记等挂在某句口播上的内容，剪完后跟随那句口播的新位置；
//! 落在被删区间里的内容吸附到切点；口播区间之后的内容整体前移。

use opencut_core::{ClipKind, Timeline, TimelineItem, TransitionItem};
use std::collections::{HashMap, HashSet};

/// 一段保留内容：旧时间轴 `[old_start, old_end)` 平移到 `new_start`（时长不变，允许乱序以支持调换语序）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RippleSeg {
    pub old_start: i64,
    pub old_end: i64,
    pub new_start: i64,
}

impl RippleSeg {
    /// 新片段 `piece` 取自旧片段 `old` 的第 `local_start` 帧起（切口余量可能略早于旧片段开头，不占用前面的内容）
    pub fn for_piece(old: &TimelineItem, local_start: i64, piece: &TimelineItem) -> Self {
        let lead = (-local_start).clamp(0, piece.duration_in_frames - 1);
        let old_start = old.start_frame + local_start + lead;
        Self {
            old_start,
            old_end: old_start + piece.duration_in_frames - lead,
            new_start: piece.start_frame + lead,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RippleMap {
    segs: Vec<RippleSeg>,
    old_span: (i64, i64),
    new_span_end: i64,
}

impl RippleMap {
    /// `old_span` 为被重剪的口播内容在旧时间轴上的范围；`new_span_end` 为重剪后内容的结束帧
    pub fn new(mut segs: Vec<RippleSeg>, old_span: (i64, i64), new_span_end: i64) -> Self {
        segs.retain(|s| s.old_end > s.old_start);
        segs.sort_by_key(|s| s.old_start);
        Self {
            segs,
            old_span,
            new_span_end,
        }
    }

    pub fn old_span(&self) -> (i64, i64) {
        self.old_span
    }

    /// 口播区间之后的内容需要平移的帧数（负数为前移）
    pub fn tail_delta(&self) -> i64 {
        self.new_span_end - self.old_span.1
    }

    pub fn map_frame(&self, f: i64) -> i64 {
        let (span_start, span_end) = self.old_span;
        if f < span_start {
            return f;
        }
        if f >= span_end {
            return f + self.tail_delta();
        }
        if let Some(seg) = self.segs.iter().find(|s| f >= s.old_start && f < s.old_end) {
            return seg.new_start + (f - seg.old_start);
        }
        // 落在被删区间：吸附到其后第一段保留内容的新起点；若其后再无保留内容，则吸附到前一段的新结尾
        if let Some(next) = self.segs.iter().find(|s| s.old_start > f) {
            return next.new_start;
        }
        if let Some(prev) = self.segs.iter().rev().find(|s| s.old_end <= f) {
            return prev.new_start + (prev.old_end - prev.old_start);
        }
        span_start
    }

    /// 片段在旧区间内被完全删掉（其起止都在同一删除空洞里）
    fn fully_removed(&self, start: i64, end: i64) -> bool {
        let (span_start, span_end) = self.old_span;
        if start < span_start || end > span_end || end <= start {
            return false;
        }
        !self
            .segs
            .iter()
            .any(|s| s.old_start < end && s.old_end > start)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RippleReport {
    pub moved_items: usize,
    pub moved_markers: usize,
}

/// 把映射套用到时间轴上 `should_move` 返回 true 的片段（锁定轨道除外）与全部标记。
///
/// - 起点按映射移动，时长保持（B-Roll / 贴纸作为覆盖层不被压缩）；
/// - 原本与口播内容同时结束的片段（如铺满全片的背景音乐），结尾跟随新的口播结尾；
/// - 完全落在被删区间内的片段保留并吸附到切点（不静默删除用户素材）。
pub fn ripple_linked_items<F>(tl: &mut Timeline, map: &RippleMap, should_move: F) -> RippleReport
where
    F: Fn(&TimelineItem) -> bool,
{
    let (_, span_end) = map.old_span();
    let mut report = RippleReport::default();
    // 锁定轨道不跟随（与前端主轨磁吸规则一致）
    let locked: std::collections::HashSet<String> =
        tl.tracks.iter().filter(|(_, f)| f.locked).map(|(id, _)| id.clone()).collect();
    for item in tl.items.iter_mut() {
        if locked.contains(&item.track_id) || !should_move(item) {
            continue;
        }
        let old_start = item.start_frame;
        let old_end = item.start_frame + item.duration_in_frames;
        let new_start = map.map_frame(old_start).max(0);
        let new_end = if old_end == span_end && old_start < span_end {
            map.new_span_end
        } else {
            new_start + item.duration_in_frames
        };
        let new_dur = if map.fully_removed(old_start, old_end) {
            item.duration_in_frames
        } else {
            (new_end - new_start).max(1)
        };
        if new_start != old_start || new_dur != item.duration_in_frames {
            item.start_frame = new_start;
            item.duration_in_frames = new_dur;
            report.moved_items += 1;
        }
    }
    for marker in tl.markers.iter_mut() {
        let mapped = map.map_frame(marker.from_frame).max(0);
        if mapped != marker.from_frame {
            marker.from_frame = mapped;
            report.moved_markers += 1;
        }
    }
    report
}

/// 片段重建后恢复转场。`origin`：新片段 ID → 它取自哪个旧片段。
/// 转场两侧的旧片段在新时间轴上仍前后相接时，接到新的切点上；否则删除
pub fn carry_transitions(tl: &mut Timeline, origin: &HashMap<String, String>) {
    let replaced: HashSet<&String> = origin.values().collect();
    let old_id = |i: &TimelineItem| origin.get(&i.id).unwrap_or(&i.id).clone();
    let ids: HashSet<&String> = tl.items.iter().map(|i| &i.id).collect();
    let mut kept = Vec::with_capacity(tl.transitions.len());
    for t in &tl.transitions {
        if !replaced.contains(&t.outgoing_item_id) && !replaced.contains(&t.incoming_item_id) {
            if ids.contains(&t.outgoing_item_id) && ids.contains(&t.incoming_item_id) {
                kept.push(t.clone());
            }
            continue;
        }
        let pair = tl.items.iter().filter(|a| a.track_id == t.track_id && old_id(a) == t.outgoing_item_id).find_map(|a| {
            let cut = a.start_frame + a.duration_in_frames;
            let b = tl.items.iter().find(|b| {
                b.track_id == t.track_id && b.start_frame == cut && b.id != a.id && old_id(b) == t.incoming_item_id
            })?;
            Some((a.id.clone(), b.id.clone()))
        });
        if let Some((outgoing_item_id, incoming_item_id)) = pair {
            kept.push(TransitionItem { outgoing_item_id, incoming_item_id, ..t.clone() });
        }
    }
    tl.transitions = kept;
}

pub fn is_caption_item(item: &TimelineItem) -> bool {
    item.track_id == "C1" && item.kind == ClipKind::Text
}

/// 清除旧口播区间内的自动字幕（`is_auto`，随后按新口播重生成）；人工字幕保留并跟随内容移动，
/// 只有它对应的那段话被整段剪掉时才删除。区间外的字幕保留、区间后的整体平移。返回被清除的条数。
pub fn clear_captions_in_span(tl: &mut Timeline, map: &RippleMap, is_auto: impl Fn(&TimelineItem) -> bool) -> usize {
    let (span_start, span_end) = map.old_span();
    let in_span = |i: &TimelineItem| i.start_frame >= span_start && i.start_frame < span_end;
    let before = tl.items.len();
    tl.items.retain(|i| {
        !(is_caption_item(i)
            && in_span(i)
            && (is_auto(i) || map.fully_removed(i.start_frame, (i.start_frame + i.duration_in_frames).min(span_end))))
    });
    let removed = before - tl.items.len();
    let delta = map.tail_delta();
    for item in tl.items.iter_mut().filter(|i| is_caption_item(i)) {
        if in_span(item) {
            let start = map.map_frame(item.start_frame).max(0);
            let end = map.map_frame(item.start_frame + item.duration_in_frames - 1) + 1;
            // 中间有内容被剪掉时随之缩短；段落调换顺序导致首尾分开时保持原时长
            if end > start {
                item.duration_in_frames = item.duration_in_frames.min(end - start).max(6);
            }
            item.start_frame = start;
        } else if item.start_frame >= span_end {
            item.start_frame = (item.start_frame + delta).max(0);
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencut_core::{ClipFilters, ClipTransform, MarkerItem};

    fn item(id: &str, track: &str, kind: ClipKind, start: i64, dur: i64) -> TimelineItem {
        TimelineItem {
            id: id.into(),
            kind,
            track_id: track.into(),
            start_frame: start,
            duration_in_frames: dur,
            src_in_frame: 0,
            playback_rate: 1.0,
            source_asset_id: None,
            text: None,
            transform: ClipTransform::default(),
            filters: ClipFilters::default(),
            volume: 1.0,
            fade_in_frames: 0,
            fade_out_frames: 0,
            disabled: false,
            label: None,
            link_group: None,
            audio_detached: false,
            preserve_pitch: true,
            reversed_from: None,
            caption_source: None,
        }
    }

    /// 旧口播 0..300 帧，删掉 100..150 与 250..300：保留 [0,100)→0、[150,250)→100，新结尾 200
    fn sample_map() -> RippleMap {
        RippleMap::new(
            vec![
                RippleSeg { old_start: 0, old_end: 100, new_start: 0 },
                RippleSeg { old_start: 150, old_end: 250, new_start: 100 },
            ],
            (0, 300),
            200,
        )
    }

    #[test]
    fn maps_kept_removed_and_tail_frames() {
        let m = sample_map();
        assert_eq!(m.map_frame(50), 50);
        assert_eq!(m.map_frame(160), 110);
        assert_eq!(m.map_frame(120), 100, "删除区间吸附到下一段起点");
        assert_eq!(m.map_frame(270), 200, "末尾删除区间吸附到前一段结尾");
        assert_eq!(m.map_frame(400), 300, "口播之后整体前移");
    }

    #[test]
    fn reordered_segments_carry_broll_with_their_sentence() {
        // 调换语序：[100,200) 提到最前，[0,100) 放到后面
        let m = RippleMap::new(
            vec![
                RippleSeg { old_start: 100, old_end: 200, new_start: 0 },
                RippleSeg { old_start: 0, old_end: 100, new_start: 100 },
            ],
            (0, 200),
            200,
        );
        assert_eq!(m.map_frame(120), 20);
        assert_eq!(m.map_frame(30), 130);
    }

    #[test]
    fn ripples_broll_music_and_markers_and_only_clears_span_captions() {
        let m = sample_map();
        let mut tl = Timeline::new_default("tl", "主轴");
        tl.items.push(item("broll", "V2", ClipKind::Video, 170, 40));
        tl.items.push(item("music", "A2", ClipKind::Audio, 0, 300));
        tl.items.push(item("after", "V2", ClipKind::Image, 320, 30));
        tl.items.push(item("cap_in", "C1", ClipKind::Text, 160, 20));
        tl.items.push(item("cap_after", "C1", ClipKind::Text, 310, 20));
        tl.markers.push(MarkerItem {
            id: "m".into(),
            from_frame: 200,
            duration_frames: 0,
            label: "hook".into(),
            color: None,
        });

        let removed = clear_captions_in_span(&mut tl, &m, |_| true);
        assert_eq!(removed, 1);
        let report = ripple_linked_items(&mut tl, &m, |i| !is_caption_item(i));
        assert_eq!(report.moved_markers, 1);

        let get = |id: &str| tl.items.iter().find(|i| i.id == id).cloned();
        assert_eq!(get("broll").unwrap().start_frame, 120);
        assert_eq!(get("broll").unwrap().duration_in_frames, 40);
        let music = get("music").unwrap();
        assert_eq!((music.start_frame, music.duration_in_frames), (0, 200), "背景音乐结尾跟随口播结尾");
        assert_eq!(get("after").unwrap().start_frame, 220);
        assert!(get("cap_in").is_none());
        assert_eq!(get("cap_after").unwrap().start_frame, 210);
        assert_eq!(tl.markers[0].from_frame, 150);
    }
}
