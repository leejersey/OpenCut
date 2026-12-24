//! 工程完整性：检查文档结构本身是否自洽（与画面、声音质量无关）。
//!
//! - `problems`：列出结构问题。AI 工具写入前与修改前比较，新增问题的修改会被拒绝；
//! - `repair`：载入工程时修好能确定修法的问题（编号重复、轨道缺失、转场悬空），结果只取决于内容，
//!   界面与 AI 各自载入得到的编号一致。缺素材、复合片段循环引用等无法自动修，留给用户处理。

use crate::compound::{is_compound, MAX_COMPOUND_DEPTH};
use crate::{ClipKind, ProjectDoc, Timeline, TimelineItem, TrackFlags, TrackKind};
use std::collections::{HashMap, HashSet};

/// 一个结构问题；`key` 相同视为同一个问题
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Problem {
    pub key: String,
    pub message: String,
}

fn track_kind_for(kind: &ClipKind) -> TrackKind {
    match kind {
        ClipKind::Audio => TrackKind::Audio,
        ClipKind::Text => TrackKind::Caption,
        _ => TrackKind::Video,
    }
}

/// 从 `tl` 往里展开时的问题：套进自己 / 超过能播放的层数
fn nesting_problem<'a>(doc: &'a ProjectDoc, tl: &'a Timeline, path: &mut Vec<&'a str>) -> Option<&'static str> {
    path.push(&tl.id);
    let found = tl.items.iter().filter(|i| is_compound(i)).find_map(|c| {
        let sub = doc.timelines.iter().find(|t| Some(&t.id) == c.source_asset_id.as_ref())?;
        if path.contains(&sub.id.as_str()) {
            return Some("复合片段里包含了它自己");
        }
        if path.len() > MAX_COMPOUND_DEPTH {
            return Some("复合片段嵌套过深，里面的内容无法播放");
        }
        nesting_problem(doc, sub, path)
    });
    path.pop();
    found
}

pub fn problems(doc: &ProjectDoc) -> Vec<Problem> {
    let mut out = Vec::new();
    let assets: HashSet<&str> = doc.assets.iter().map(|a| a.id.as_str()).collect();
    for tl in &doc.timelines {
        let mut add = |code: &str, id: &str, message: String| out.push(Problem { key: format!("{code}:{}:{id}", tl.id), message });
        let mut seen: HashSet<&str> = HashSet::new();
        for i in &tl.items {
            if !seen.insert(&i.id) {
                add("duplicate", &i.id, format!("片段编号重复: {}", i.id));
            }
            if !tl.tracks.contains_key(&i.track_id) {
                add("track", &i.id, format!("片段 {} 所在的轨道 {} 不存在", i.id, i.track_id));
            }
            if i.duration_in_frames <= 0 || i.start_frame < 0 {
                add("range", &i.id, format!("片段 {} 的时间不合法（起点 {}，时长 {} 帧）", i.id, i.start_frame, i.duration_in_frames));
            }
            let Some(src) = i.source_asset_id.as_deref() else { continue };
            if is_compound(i) {
                if !doc.timelines.iter().any(|t| t.id == src) {
                    add("sub", &i.id, format!("复合片段 {} 的内容不存在", i.id));
                }
            } else if matches!(i.kind, ClipKind::Video | ClipKind::Audio | ClipKind::Image) && !assets.contains(src) {
                add("asset", &i.id, format!("片段 {} 使用的素材 {src} 不在工程里", i.id));
            }
        }
        for t in &tl.transitions {
            if !seen.contains(t.outgoing_item_id.as_str()) || !seen.contains(t.incoming_item_id.as_str()) {
                add("transition", &t.id, format!("转场 {} 两侧的片段不存在", t.id));
            }
        }
        if let Some(msg) = nesting_problem(doc, tl, &mut Vec::new()) {
            add("nesting", "", msg.into());
        }
    }
    out
}

/// `after` 比 `before` 多出来的结构问题
pub fn introduced(before: &ProjectDoc, after: &ProjectDoc) -> Vec<Problem> {
    let mut known: HashMap<String, usize> = HashMap::new();
    for p in problems(before) {
        *known.entry(p.key).or_default() += 1;
    }
    problems(after)
        .into_iter()
        .filter(|p| match known.get_mut(&p.key) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
        .collect()
}

/// 修好能确定修法的结构问题；返回是否有改动
pub fn repair(doc: &mut ProjectDoc) -> bool {
    let mut changed = false;
    for tl in &mut doc.timelines {
        changed |= dedupe_ids(&mut tl.items);
        for k in 0..tl.items.len() {
            let (track, kind) = (tl.items[k].track_id.clone(), track_kind_for(&tl.items[k].kind));
            if !tl.tracks.contains_key(&track) {
                let flags = TrackFlags {
                    kind,
                    hidden: false,
                    muted: false,
                    locked: false,
                    collapsed: false,
                    ducking: false,
                    ducking_db: -12.0,
                };
                tl.tracks.insert(track, flags);
                changed = true;
            }
        }
        // 轨道表与显示顺序保持一致：缺的补上（音频在下，其余在上）
        let mut missing: Vec<String> = tl.tracks.keys().filter(|t| !tl.track_order.contains(t)).cloned().collect();
        missing.sort();
        for t in missing {
            let at = if tl.tracks[&t].kind == TrackKind::Audio { tl.track_order.len() } else { 0 };
            tl.track_order.insert(at, t);
            changed = true;
        }
        let ids: HashSet<&str> = tl.items.iter().map(|i| i.id.as_str()).collect();
        let n = tl.transitions.len();
        tl.transitions.retain(|t| ids.contains(t.outgoing_item_id.as_str()) && ids.contains(t.incoming_item_id.as_str()));
        changed |= tl.transitions.len() != n;
    }
    changed
}

/// 重复编号的片段从第二个起改名为 `<原编号>_2`、`_3`…
fn dedupe_ids(items: &mut [TimelineItem]) -> bool {
    let mut taken: HashSet<String> = HashSet::with_capacity(items.len());
    let repeated: Vec<usize> = items.iter().enumerate().filter(|(_, i)| !taken.insert(i.id.clone())).map(|(k, _)| k).collect();
    for k in &repeated {
        let id = (2..).map(|n| format!("{}_{n}", items[*k].id)).find(|c| !taken.contains(c)).unwrap_or_default();
        taken.insert(id.clone());
        items[*k].id = id;
    }
    !repeated.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn clip(id: &str, track: &str, start: i64) -> TimelineItem {
        serde_json::from_value(json!({ "id": id, "kind": "video", "trackId": track, "startFrame": start, "durationInFrames": 30, "sourceAssetId": "a" })).unwrap()
    }

    fn sound() -> ProjectDoc {
        let mut doc = ProjectDoc::new("t");
        doc.assets = serde_json::from_value(json!([{ "id": "a", "kind": "video", "name": "a", "src": "/a.mp4" }])).unwrap();
        doc.timelines[0].items = vec![clip("x", "V1", 0), clip("y", "V1", 30)];
        doc.timelines[0].transitions = serde_json::from_value(json!([
            { "id": "t", "type": "crossfade", "durationInFrames": 4, "outgoingItemId": "x", "incomingItemId": "y", "trackId": "V1" }
        ]))
        .unwrap();
        doc
    }

    #[test]
    fn a_sound_project_has_no_problems_and_is_left_alone() {
        let doc = sound();
        assert_eq!(problems(&doc), []);
        let mut same = doc.clone();
        assert!(!repair(&mut same));
        assert_eq!(same, doc);
    }

    #[test]
    fn broken_structures_are_found_and_the_fixable_ones_repaired() {
        let mut doc = sound();
        let tl = &mut doc.timelines[0];
        tl.items.push(clip("x", "V1", 60));
        tl.items.push(clip("x", "V9", 0));
        tl.items.push(clip("x_2", "V1", 90));
        tl.items[1].id = "z".into();
        let before = doc.clone();
        let codes = |d: &ProjectDoc| problems(d).iter().map(|p| p.key.split(':').next().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(codes(&doc), ["duplicate", "duplicate", "track", "transition"]);
        assert!(repair(&mut doc));
        assert_eq!(codes(&doc), Vec::<String>::new());
        let ids: Vec<&str> = doc.timelines[0].items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["x", "z", "x_3", "x_4", "x_2"], "已有的编号不变");
        assert!(doc.timelines[0].track_order.contains(&"V9".to_string()));
        // 结果只取决于内容
        let mut again = before;
        repair(&mut again);
        assert_eq!(again, doc);
    }

    #[test]
    fn only_newly_introduced_problems_are_reported() {
        let mut before = sound();
        before.timelines[0].items[0].source_asset_id = Some("gone".into());
        let mut after = before.clone();
        after.timelines[0].items[0].start_frame = 5;
        assert_eq!(introduced(&before, &after), []);
        after.timelines[0].items[1].source_asset_id = Some("gone".into());
        assert_eq!(introduced(&before, &after).len(), 1);
    }

    #[test]
    fn missing_recursive_and_too_deep_compounds_are_reported() {
        let sub = |id: &str, inner: &str| {
            let mut tl = Timeline::new_default(id, id);
            let mut c = clip("c", "V1", 0);
            c.kind = ClipKind::Sequence;
            c.source_asset_id = Some(inner.into());
            tl.items = vec![c];
            tl
        };
        let with = |tls: Vec<Timeline>| {
            let mut doc = ProjectDoc::new("t");
            doc.timelines = tls;
            problems(&doc).into_iter().map(|p| p.message).collect::<Vec<_>>().join("；")
        };
        assert!(with(vec![sub("a", "nope")]).contains("内容不存在"));
        assert!(with(vec![sub("a", "b"), sub("b", "a")]).contains("它自己"));
        let chain = |n: usize| {
            let mut v: Vec<Timeline> = (0..n).map(|k| sub(&format!("s{k}"), &format!("s{}", k + 1))).collect();
            v.push(Timeline::new_default(format!("s{n}"), "底"));
            with(v)
        };
        assert_eq!(chain(MAX_COMPOUND_DEPTH), "");
        assert!(chain(MAX_COMPOUND_DEPTH + 1).contains("过深"));
    }
}
