//! 主轨磁吸（与前端 `editor/magnetic.ts` 同一规则，手动剪辑与 AI 剪辑共用）：
//! - 主轨 = 最底层的视频轨；主轨上任何编辑之后，主轨片段从 0 开始首尾相接重排（插入语义）；
//! - 其他轨道（B-Roll / 字幕 / 音乐 / 音效）与标记跟随主轨「内容」移动：比较编辑前后主轨每段源内容的位置，
//!   得到旧帧 → 新帧映射；铺满全片的片段起点不动、随主轨变短；
//! - 本次编辑直接改动过的片段不再被联动；与主轨片段关联的片段（分离出的音频）保持与伙伴的相对错位；锁定轨道不动。

use crate::{ClipKind, Timeline, TimelineItem, TrackKind};
use std::collections::{HashMap, HashSet};

/// 主轨：轨道顺序中最底层的视频轨
pub fn main_track_id(tl: &Timeline) -> Option<String> {
    tl.track_order.iter().rev().find(|id| tl.tracks.get(*id).is_some_and(|t| t.kind == TrackKind::Video)).cloned()
}

#[derive(Debug, Clone, Copy)]
struct Seg {
    old_start: f64,
    old_end: f64,
    new_start: f64,
}

struct RippleMap {
    segs: Vec<Seg>,
    span_start: f64,
    span_end: f64,
    new_span_end: f64,
}

impl RippleMap {
    fn new(mut segs: Vec<Seg>, span_start: f64, span_end: f64, new_span_end: f64) -> Self {
        segs.retain(|s| s.old_end > s.old_start);
        segs.sort_by(|a, b| a.old_start.total_cmp(&b.old_start));
        Self { segs, span_start, span_end, new_span_end }
    }

    fn tail_delta(&self) -> f64 {
        self.new_span_end - self.span_end
    }

    fn map_frame(&self, f: f64) -> f64 {
        if f < self.span_start {
            return f;
        }
        if f >= self.span_end {
            return f + self.tail_delta();
        }
        if let Some(hit) = self.segs.iter().find(|s| f >= s.old_start && f < s.old_end) {
            return hit.new_start + (f - hit.old_start);
        }
        // 落在被删除的内容里：吸附到其后第一段内容的新起点，否则吸附到前一段内容的新结尾
        if let Some(next) = self.segs.iter().find(|s| s.old_start > f) {
            return next.new_start;
        }
        if let Some(prev) = self.segs.iter().rev().find(|s| s.old_end <= f) {
            return prev.new_start + (prev.old_end - prev.old_start);
        }
        self.span_start
    }
}

fn src_end(c: &TimelineItem) -> f64 {
    c.src_in_frame as f64 + c.duration_in_frames as f64 * c.playback_rate
}

/// 与 JS `Math.round` 一致
fn js_round(v: f64) -> i64 {
    (v + 0.5).floor() as i64
}

/// 主轨片段的源内容区间映射：编辑前（old）→ 编辑后已重排（packed）位置
fn build_segs(old_main: &[&TimelineItem], packed: &[TimelineItem]) -> Vec<Seg> {
    let mut segs = Vec::new();
    let mut covered: HashMap<String, Vec<(f64, f64)>> = HashMap::new();
    let overlap = |oc: &TimelineItem, nc: &TimelineItem, lo: f64, hi: f64| -> Option<Seg> {
        let ov_start = lo.max(nc.src_in_frame as f64);
        let ov_end = hi.min(src_end(nc));
        if ov_end - ov_start < 1e-6 {
            return None;
        }
        let o_rate = oc.playback_rate.max(0.05);
        let n_rate = nc.playback_rate.max(0.05);
        Some(Seg {
            old_start: oc.start_frame as f64 + (ov_start - oc.src_in_frame as f64) / o_rate,
            old_end: oc.start_frame as f64 + (ov_end - oc.src_in_frame as f64) / o_rate,
            new_start: nc.start_frame as f64 + (ov_start - nc.src_in_frame as f64) / n_rate,
        })
    };
    let by_id: HashMap<&str, &TimelineItem> = old_main.iter().map(|c| (c.id.as_str(), *c)).collect();
    // 1) 同 ID：移动 / 修剪 / 分割后的左半段
    for nc in packed {
        let Some(oc) = by_id.get(nc.id.as_str()) else { continue };
        if let Some(seg) = overlap(oc, nc, oc.src_in_frame as f64, src_end(oc)) {
            segs.push(seg);
            covered
                .entry(oc.id.clone())
                .or_default()
                .push(((oc.src_in_frame as f64).max(nc.src_in_frame as f64), src_end(oc).min(src_end(nc))));
        }
    }
    // 2) 新 ID（如分割出的右半段）：只认领旧片段中尚未被同 ID 片段覆盖的源内容
    for nc in packed {
        if by_id.contains_key(nc.id.as_str()) {
            continue;
        }
        for oc in old_main {
            if oc.source_asset_id != nc.source_asset_id || oc.kind != nc.kind {
                continue;
            }
            let mut taken = covered.get(&oc.id).cloned().unwrap_or_default();
            taken.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut cursor = oc.src_in_frame as f64;
            let mut free = Vec::new();
            for (a, b) in taken {
                if a > cursor {
                    free.push((cursor, a));
                }
                cursor = cursor.max(b);
            }
            if src_end(oc) > cursor {
                free.push((cursor, src_end(oc)));
            }
            for (lo, hi) in free {
                if let Some(seg) = overlap(oc, nc, lo, hi) {
                    segs.push(seg);
                    covered.entry(oc.id.clone()).or_default().push((lo.max(nc.src_in_frame as f64), hi.min(src_end(nc))));
                }
            }
        }
    }
    segs
}

/// 本次编辑直接改动过的片段（位置 / 轨道 / 时长与编辑前不同，或新出现）
fn touched_ids(prev: &Timeline, next: &Timeline) -> HashSet<String> {
    let before: HashMap<&str, &TimelineItem> = prev.items.iter().map(|i| (i.id.as_str(), i)).collect();
    next.items
        .iter()
        .filter(|i| {
            before.get(i.id.as_str()).is_none_or(|o| {
                o.track_id != i.track_id || o.start_frame != i.start_frame || o.duration_in_frames != i.duration_in_frames
            })
        })
        .map(|i| i.id.clone())
        .collect()
}

/// 对一次编辑的前后时间轴应用主轨磁吸（就地修改 `next`）；返回是否有改动
pub fn magnetize(prev: &Timeline, next: &mut Timeline) -> bool {
    magnetize_with(prev, next, false)
}

/// `force`：开启磁吸时即使主轨没变也立即收拢已有空隙
pub fn magnetize_with(prev: &Timeline, next: &mut Timeline, force: bool) -> bool {
    if !next.magnetic {
        return false;
    }
    let Some(main) = main_track_id(next) else { return false };
    if next.tracks.get(&main).is_some_and(|t| t.locked) {
        return false;
    }
    let is_main = |i: &TimelineItem| i.track_id == main && i.kind != ClipKind::Audio && i.kind != ClipKind::Text;
    let old_main: Vec<&TimelineItem> = prev.items.iter().filter(|i| is_main(i)).collect();
    let new_main: Vec<TimelineItem> = next.items.iter().filter(|i| is_main(i)).cloned().collect();
    let same_main = old_main.len() == new_main.len() && old_main.iter().zip(&new_main).all(|(o, n)| *o == n);
    if same_main && !force {
        return false;
    }

    // 主轨首尾相接重排（插入语义）
    let touched = touched_ids(prev, next);
    let rank: HashMap<&str, usize> = new_main.iter().enumerate().map(|(k, c)| (c.id.as_str(), k)).collect();
    let settled: Vec<&TimelineItem> = new_main.iter().filter(|c| !touched.contains(&c.id)).collect();
    let sort_key = |c: &TimelineItem| -> f64 {
        if !touched.contains(&c.id) {
            return c.start_frame as f64;
        }
        let host = settled.iter().find(|u| c.start_frame >= u.start_frame && c.start_frame < u.start_frame + u.duration_in_frames);
        match host {
            None => c.start_frame as f64 - 0.5,
            Some(h) => {
                let mid = h.start_frame as f64 + h.duration_in_frames as f64 / 2.0;
                if (c.start_frame as f64) < mid {
                    h.start_frame as f64 - 0.5
                } else {
                    (h.start_frame + h.duration_in_frames) as f64 - 0.5
                }
            }
        }
    };
    let mut order: Vec<&TimelineItem> = new_main.iter().collect();
    order.sort_by(|a, b| sort_key(a).total_cmp(&sort_key(b)).then(rank[a.id.as_str()].cmp(&rank[b.id.as_str()])));
    let mut cursor = 0_i64;
    let mut packed_start: HashMap<String, i64> = HashMap::new();
    for c in &order {
        packed_start.insert(c.id.clone(), cursor);
        cursor += c.duration_in_frames;
    }
    let packed: Vec<TimelineItem> =
        order.iter().map(|c| TimelineItem { start_frame: packed_start[&c.id], ..(*c).clone() }).collect();
    let changed_positions = order.iter().any(|c| c.start_frame != packed_start[&c.id]);
    let old_span_start = old_main.iter().map(|c| c.start_frame).min().unwrap_or(0) as f64;
    let old_span_end = old_main.iter().map(|c| c.start_frame + c.duration_in_frames).max().unwrap_or(0) as f64;
    let map = RippleMap::new(build_segs(&old_main, &packed), old_span_start, old_span_end, cursor as f64);

    let mut main_by_group: HashMap<String, (String, i64)> = HashMap::new();
    for c in &new_main {
        if let Some(g) = &c.link_group {
            main_by_group.entry(g.clone()).or_insert((c.id.clone(), c.start_frame));
        }
    }

    let locked: HashSet<String> = next.tracks.iter().filter(|(_, f)| f.locked).map(|(k, _)| k.clone()).collect();
    let mut rippled = false;
    for i in next.items.iter_mut() {
        if is_main(i) {
            let s = packed_start[&i.id];
            if s != i.start_frame {
                i.start_frame = s;
            }
            continue;
        }
        if locked.contains(&i.track_id) {
            continue;
        }
        if let Some((pid, pstart)) = i.link_group.as_ref().and_then(|g| main_by_group.get(g)) {
            let linked = (packed_start[pid] + (i.start_frame - pstart)).max(0);
            if linked != i.start_frame {
                i.start_frame = linked;
                rippled = true;
            }
            continue;
        }
        if touched.contains(&i.id) {
            continue;
        }
        let old_start = i.start_frame as f64;
        let old_end = (i.start_frame + i.duration_in_frames) as f64;
        // 覆盖整条主轨的片段（如铺满全片的背景音乐）不跟随某一段内容，起点保持不变
        let covers_main = old_start <= map.span_start && old_end >= map.span_end;
        let new_start = if covers_main { i.start_frame } else { js_round(map.map_frame(old_start)).max(0) };
        // 原本与主轨内容同时结束的片段，结尾跟随新的主轨结尾
        let ends_with_main = old_end == map.span_end && old_start < map.span_end;
        let mut duration = if ends_with_main {
            (map.new_span_end as i64 - new_start).max(1)
        } else if covers_main {
            (old_end as i64 + map.tail_delta() as i64 - new_start).max(1)
        } else {
            i.duration_in_frames
        };
        // 音视频素材不能拉长到超出源文件，只跟随缩短
        if matches!(i.kind, ClipKind::Audio | ClipKind::Video) && duration > i.duration_in_frames {
            duration = i.duration_in_frames;
        }
        if new_start != i.start_frame || duration != i.duration_in_frames {
            i.start_frame = new_start;
            i.duration_in_frames = duration;
            rippled = true;
        }
    }
    for m in next.markers.iter_mut() {
        let f = js_round(map.map_frame(m.from_frame as f64)).max(0);
        if f != m.from_frame {
            m.from_frame = f;
            rippled = true;
        }
    }
    changed_positions || rippled
}
