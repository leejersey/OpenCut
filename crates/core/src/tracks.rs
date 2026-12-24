//! 片段放到哪条轨道：同一条轨道上不重叠，换轨道后看到的、听到的不变。
//! 粘贴、复制、拖动、添加素材（手动经 WebAssembly）、AI 添加 / 挪动片段、解包复合片段共用。

use crate::{ClipKind, Timeline, TimelineItem, TrackFlags, TrackKind};
use std::collections::{HashMap, HashSet};

/// 这条轨道上的文字使用时间轴的字幕样式（其他轨道上的文字用默认的标题样式）
pub fn uses_caption_style(track_id: &str, flags: Option<&TrackFlags>) -> bool {
    track_id == "C1" || flags.is_some_and(|f| f.captions)
}

/// 片段从轨道 a 挪到轨道 b 后，画面和声音不变（只比较该类轨道有意义的开关）
pub fn plays_alike(a: (&str, &TrackFlags), b: (&str, &TrackFlags)) -> bool {
    let (fa, fb) = (a.1, b.1);
    let picture = fa.kind == TrackKind::Audio || fa.hidden == fb.hidden;
    let sound = fa.kind == TrackKind::Caption
        || (fa.muted == fb.muted && fa.ducking == fb.ducking && (!fa.ducking || fa.ducking_db == fb.ducking_db));
    let text = fa.kind != TrackKind::Caption || uses_caption_style(a.0, Some(fa)) == uses_caption_style(b.0, Some(fb));
    fa.kind == fb.kind && picture && sound && text
}

/// 新建一条与 `like` 效果相同的轨道，插在 `at` 处；`name` 没被占用时用它
pub fn new_track_like(tl: &mut Timeline, like: (&str, &TrackFlags), name: Option<&str>, at: usize) -> String {
    let captions = uses_caption_style(like.0, Some(like.1));
    let letter = match like.1.kind {
        TrackKind::Video => "V",
        TrackKind::Audio => "A",
        TrackKind::Caption => "C",
    };
    // C1 固定使用字幕样式，不能给标题文字用
    let free = |t: &str| !tl.tracks.contains_key(t) && (t != "C1" || captions);
    let id = match name.filter(|n| free(n)) {
        Some(name) => name.to_string(),
        None => (1..).map(|n| format!("{letter}{n}")).find(|t| free(t)).unwrap_or_default(),
    };
    let flags = TrackFlags { locked: false, collapsed: false, captions: captions && id != "C1", ..like.1.clone() };
    tl.tracks.insert(id.clone(), flags);
    tl.track_order.insert(at.min(tl.track_order.len()), id.clone());
    id
}

fn position(tl: &Timeline, track: &str) -> usize {
    tl.track_order.iter().position(|x| x == track).unwrap_or(0)
}

/// 这一次编辑新放进来的、或换过位置 / 轨道的片段
pub fn placed_ids(prev: &Timeline, next: &Timeline) -> Vec<String> {
    let before: HashMap<&str, (&str, i64)> = prev.items.iter().map(|i| (i.id.as_str(), (i.track_id.as_str(), i.start_frame))).collect();
    next.items.iter().filter(|i| before.get(i.id.as_str()) != Some(&(i.track_id.as_str(), i.start_frame))).map(|i| i.id.clone()).collect()
}

/// 刚放到（挪到）轨道上的片段 `ids` 压住了同轨别的内容时，挪到空着的同类轨道，没有就在上方新建一条。
///
/// 已有内容不动；同一条轨道上的一起挪，保持相对位置和它们之间的转场。开着磁吸的主轨是插入，不会重叠，不处理。
pub fn avoid_overlaps(tl: &mut Timeline, ids: &[String]) -> bool {
    let wanted: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let main = crate::magnetic::main_track_id(tl).filter(|_| tl.magnetic);
    let mut groups: HashMap<String, Vec<TimelineItem>> = HashMap::new();
    for i in tl.items.iter().filter(|i| wanted.contains(i.id.as_str())) {
        let inserted = main.as_ref() == Some(&i.track_id) && !matches!(i.kind, ClipKind::Audio | ClipKind::Text);
        if !inserted && tl.tracks.get(&i.track_id).is_some_and(|t| !t.locked) {
            groups.entry(i.track_id.clone()).or_default().push(i.clone());
        }
    }
    let mut order: Vec<String> = groups.keys().cloned().collect();
    order.sort_by_key(|t| std::cmp::Reverse(position(tl, t)));
    // 从下往上放：一起放进来的画面，上下层次不变
    let mut below: Option<String> = None;
    let mut changed = false;
    for from in order {
        let group = &groups[&from];
        let members: HashSet<&str> = group.iter().map(|i| i.id.as_str()).collect();
        let busy = |tl: &Timeline, track: &str| {
            tl.items.iter().filter(|o| o.track_id == track && !members.contains(o.id.as_str())).any(|o| {
                group.iter().any(|i| o.start_frame < i.start_frame + i.duration_in_frames && i.start_frame < o.start_frame + o.duration_in_frames)
            })
        };
        let flags = tl.tracks[&from].clone();
        let video = flags.kind == TrackKind::Video;
        let ceiling = below.as_ref().map_or(usize::MAX, |b| position(tl, b));
        let at = position(tl, &from);
        if !busy(tl, &from) && (!video || at < ceiling) {
            continue;
        }
        let reuse = tl
            .track_order
            .iter()
            .enumerate()
            .filter(|(k, id)| **id != from && (!video || (*k < at && *k < ceiling)))
            .filter(|(_, id)| tl.tracks.get(*id).is_some_and(|t| !t.locked && plays_alike((&from, &flags), (id, t))))
            .filter(|(_, id)| !busy(tl, id))
            .min_by_key(|(k, _)| k.abs_diff(at))
            .map(|(_, id)| id.clone());
        let target = reuse.unwrap_or_else(|| {
            let at = if flags.kind == TrackKind::Audio { tl.track_order.len() } else { at.min(ceiling) };
            new_track_like(tl, (&from, &flags), None, at)
        });
        for i in tl.items.iter_mut().filter(|i| members.contains(i.id.as_str())) {
            i.track_id = target.clone();
        }
        // 转场只能连同一条轨道上的片段：两头一起挪的跟着走，只挪了一头的去掉
        tl.transitions.retain(|t| members.contains(t.outgoing_item_id.as_str()) == members.contains(t.incoming_item_id.as_str()));
        for t in tl.transitions.iter_mut().filter(|t| members.contains(t.outgoing_item_id.as_str())) {
            t.track_id = target.clone();
        }
        if video {
            below = Some(target);
        }
        changed = true;
    }
    changed
}
