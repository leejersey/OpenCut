//! 剪辑引擎 WebAssembly 接口：前端与 AI 工具共用同一份剪辑规则（opencut-core::edit / magnetic）。
//!
//! 调用约定（不依赖 wasm-bindgen）：前端用 `oc_alloc` 申请内存写入 UTF-8 JSON，调用 `oc_call(op, input)`，
//! 返回值高 32 位为结果指针、低 32 位为长度，读出 JSON 后用 `oc_free` 释放。
//! 每个操作都返回同一种「补丁」：只描述时间轴上哪些片段被删除 / 修改 / 新增，前端按 ID 合并回去，
//! 未改动的片段保持原对象（前端独有的字段也不会丢）。

use opencut_core::{MarkerItem, Timeline, TimelineItem, TransitionItem};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Patch {
    pub changed: bool,
    pub removed: Vec<String>,
    /// 按结果顺序：修改或新增的片段，`after` 为它在结果中前一个片段的 ID（None = 排在最前）
    pub upserts: Vec<Upsert>,
    pub markers: Option<Vec<MarkerItem>>,
    pub transitions: Option<Vec<TransitionItem>>,
    /// 轨道有增减（如分离音频新建了音频轨）时给出完整轨道表与顺序
    pub tracks: Option<std::collections::BTreeMap<String, opencut_core::TrackFlags>>,
    pub track_order: Option<Vec<String>>,
    /// 操作自身的返回值（如修剪到播放头命中的片段 ID）
    pub result: Value,
}

#[derive(Debug, Serialize)]
pub struct Upsert {
    /// 片段的完整字段（存储时省略的空值在这里显式写出，前端合并时才能区分「被清空」和「没给」）
    pub item: Value,
    pub after: Option<String>,
}

/// 存储格式里「为空则省略」的字段在补丁里显式写出
fn explicit_item(item: &TimelineItem) -> Value {
    // 先序列化成字符串再解析：f32 字段按最短表示输出（0.1 而不是 0.10000000149），前端拿到的数值与原来一致
    let mut v: Value = serde_json::to_string(item).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    if let Some(o) = v.as_object_mut() {
        for (k, d) in [("linkGroup", Value::Null), ("audioDetached", json!(false)), ("reversedFrom", Value::Null)] {
            o.entry(k).or_insert(d);
        }
        if let Some(t) = o.get_mut("transform").and_then(Value::as_object_mut) {
            t.entry("keyframes").or_insert(json!([]));
            for k in ["cropLeft", "cropTop", "cropRight", "cropBottom"] {
                t.entry(k).or_insert(json!(0));
            }
        }
    }
    v
}

/// 计算 before → after 的补丁（按 ID 建索引，线性时间）
pub fn diff(before: &Timeline, after: &Timeline) -> Patch {
    let mut p = Patch::default();
    let old: std::collections::HashMap<&str, &TimelineItem> = before.items.iter().map(|i| (i.id.as_str(), i)).collect();
    let kept: std::collections::HashSet<&str> = after.items.iter().map(|i| i.id.as_str()).collect();
    p.removed = before.items.iter().filter(|o| !kept.contains(o.id.as_str())).map(|o| o.id.clone()).collect();
    let mut prev: Option<String> = None;
    for i in &after.items {
        if old.get(i.id.as_str()).is_none_or(|o| *o != i) {
            p.upserts.push(Upsert { item: explicit_item(i), after: prev.clone() });
        }
        prev = Some(i.id.clone());
    }
    if before.markers != after.markers {
        p.markers = Some(after.markers.clone());
    }
    if before.transitions != after.transitions {
        p.transitions = Some(after.transitions.clone());
    }
    if before.tracks != after.tracks || before.track_order != after.track_order {
        p.tracks = Some(after.tracks.clone());
        p.track_order = Some(after.track_order.clone());
    }
    p.changed = !p.removed.is_empty()
        || !p.upserts.is_empty()
        || p.markers.is_some()
        || p.transitions.is_some()
        || p.tracks.is_some();
    p
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditInput {
    timeline: Timeline,
    #[serde(default)]
    item_id: String,
    #[serde(default)]
    item_ids: Vec<String>,
    #[serde(default)]
    frame: f64,
    #[serde(default)]
    right_id: String,
    #[serde(default)]
    moves: Vec<opencut_core::edit::MoveSpec>,
    #[serde(default)]
    solo: bool,
    #[serde(default)]
    left_side: bool,
    #[serde(default)]
    ripple: bool,
    #[serde(default)]
    selected_ids: Vec<String>,
    #[serde(default)]
    left_id: String,
    #[serde(default)]
    delta: i64,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    frames: i64,
    /// 左段素材总长（帧），滚动编辑 / J-L 剪辑向后延长时的上限
    #[serde(default)]
    left_src_frames: Option<f64>,
    #[serde(default)]
    curve: Option<String>,
    #[serde(default)]
    duration: i64,
    #[serde(default)]
    asset_id: String,
    #[serde(default)]
    still_id: String,
    #[serde(default)]
    fps: u32,
}

#[derive(Deserialize)]
struct MagnetizeInput {
    prev: Timeline,
    next: Timeline,
    #[serde(default)]
    force: bool,
}

/// 涉及多条时间轴的操作（复合片段）用整份工程作输入
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DocInput {
    doc: opencut_core::ProjectDoc,
    #[serde(default)]
    timeline_id: String,
    #[serde(default)]
    item_ids: Vec<String>,
    #[serde(default)]
    item_id: String,
    #[serde(default)]
    compound_id: String,
    #[serde(default)]
    sub_timeline_id: String,
    #[serde(default)]
    suffix: String,
}

/// 时间轴转 JSON：f32 最短表示，片段的空值字段显式写出
fn timeline_value(tl: &Timeline) -> Value {
    let mut v: Value = serde_json::to_string(tl).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    if let Some(o) = v.as_object_mut() {
        o.insert("items".into(), Value::Array(tl.items.iter().map(explicit_item).collect()));
    }
    v
}

/// 复合片段：展开（预览 / 合成 / 导出同一规则）、打包、解包
fn call_doc(op: &str, input: &str) -> Result<Value, String> {
    let mut inp: DocInput = serde_json::from_str(input).map_err(|e| format!("输入解析失败: {e}"))?;
    let tl_id = if inp.timeline_id.is_empty() { inp.doc.active_timeline_id.clone() } else { inp.timeline_id.clone() };
    match op {
        "flatten" => {
            let tl = inp.doc.timelines.iter().find(|t| t.id == tl_id).ok_or("未找到时间轴")?;
            Ok(json!({ "timeline": opencut_core::compound::flatten_timeline(&inp.doc, tl).map(|t| timeline_value(&t)) }))
        }
        "pack" => {
            let id = opencut_core::compound::pack_compound(&mut inp.doc, &tl_id, &inp.item_ids, &inp.compound_id, &inp.sub_timeline_id)?;
            Ok(json!({ "result": id, "timelines": inp.doc.timelines.iter().map(timeline_value).collect::<Vec<_>>() }))
        }
        "unpack" => {
            let ids = opencut_core::compound::unpack_compound(&mut inp.doc, &tl_id, &inp.item_id, &inp.suffix)?;
            Ok(json!({ "result": ids, "timelines": inp.doc.timelines.iter().map(timeline_value).collect::<Vec<_>>() }))
        }
        _ => Err(format!("未知操作 {op}")),
    }
}

/// 执行一个剪辑操作，返回补丁 JSON（出错时 `{"error": "..."}`）
pub fn call(op: &str, input: &str) -> Value {
    serde_json::from_str(&call_str(op, input)).unwrap_or(Value::Null)
}

/// 同 `call`，直接输出 JSON 字符串（f32 字段保持最短表示）
pub fn call_str(op: &str, input: &str) -> String {
    if matches!(op, "flatten" | "pack" | "unpack") {
        return match call_doc(op, input) {
            Ok(v) => v.to_string(),
            Err(e) => json!({ "error": e }).to_string(),
        };
    }
    let result: Result<Patch, String> = (|| match op {
        "split" | "remove" | "rippleDelete" | "move" | "trimLeft" | "trimRight" | "trimToPlayhead" | "roll" | "jlCut"
        | "detachAudio" | "reattachAudio" | "speedCurve" | "freeze" | "reverse" | "unreverse"
        | "convertFps" | "avoidOverlaps" => {
            use opencut_core::edit;
            let inp: EditInput = serde_json::from_str(input).map_err(|e| format!("输入解析失败: {e}"))?;
            let mut tl = inp.timeline.clone();
            let result = match op {
                "split" => json!(edit::split_linked(&mut tl, &inp.item_id, inp.frame.round() as i64, &inp.right_id)?),
                "remove" => json!(edit::remove_items(&mut tl, &inp.item_ids)),
                "rippleDelete" => json!(edit::ripple_delete_items(&mut tl, &inp.item_ids)),
                "move" => json!(edit::move_items(&mut tl, &inp.moves, inp.solo)),
                "trimLeft" => json!(edit::trim_left(&mut tl, &inp.item_id, inp.frame, inp.solo)),
                "trimRight" => json!(edit::trim_right(&mut tl, &inp.item_id, inp.frame, inp.solo)),
                "trimToPlayhead" => json!(edit::trim_to_playhead(&mut tl, inp.frame, inp.left_side, inp.ripple, &inp.selected_ids)),
                "roll" => json!(tl.roll_cut(&inp.left_id, &inp.right_id, inp.delta, inp.left_src_frames)),
                // 前端语义：滚不动时什么都不做（不报错）
                "jlCut" => json!(tl.jl_cut(&inp.item_id, inp.mode == "J", inp.frames, inp.left_src_frames).unwrap_or(0)),
                "convertFps" => {
                    edit::convert_fps(&mut tl, inp.fps);
                    json!(tl.fps)
                }
                "avoidOverlaps" => json!(opencut_core::tracks::avoid_overlaps(&mut tl, &inp.item_ids)),
                "detachAudio" => json!(tl.detach_audio(&inp.item_ids)),
                "speedCurve" => json!(opencut_core::clip_ops::set_speed_curve(&mut tl, &inp.item_id, inp.curve.as_deref())),
                "freeze" => json!(opencut_core::clip_ops::freeze_frame(
                    &mut tl,
                    &inp.item_id,
                    inp.frame.round() as i64,
                    inp.duration,
                    &inp.asset_id,
                    &inp.still_id
                )?),
                "reverse" => {
                    opencut_core::clip_ops::reverse_item(&mut tl, &inp.item_id, &inp.asset_id)?;
                    json!(true)
                }
                "unreverse" => {
                    opencut_core::clip_ops::unreverse_item(&mut tl, &inp.item_id)?;
                    json!(true)
                }
                _ => json!(tl.reattach_audio(&inp.item_ids)),
            };
            let mut p = diff(&inp.timeline, &tl);
            p.result = result;
            Ok(p)
        }
        "magnetize" => {
            let inp: MagnetizeInput = serde_json::from_str(input).map_err(|e| format!("输入解析失败: {e}"))?;
            let mut next = inp.next.clone();
            opencut_core::magnetic::magnetize_with(&inp.prev, &mut next, inp.force);
            Ok(diff(&inp.next, &next))
        }
        _ => Err(format!("未知操作 {op}")),
    })();
    match result {
        Ok(p) => serde_json::to_string(&p).unwrap_or_else(|e| json!({ "error": e.to_string() }).to_string()),
        Err(e) => json!({ "error": e }).to_string(),
    }
}

// ───────────────────────── WebAssembly 导出 ─────────────────────────

#[unsafe(no_mangle)]
pub extern "C" fn oc_alloc(len: usize) -> *mut u8 {
    let mut buf: Vec<u8> = Vec::with_capacity(len.max(1));
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

/// # Safety
/// `ptr` / `len` 必须来自 `oc_alloc` 或 `oc_call` 的返回值
#[unsafe(no_mangle)]
pub unsafe extern "C" fn oc_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        drop(unsafe { Vec::from_raw_parts(ptr, 0, len.max(1)) });
    }
}

/// # Safety
/// 两个参数都是 `oc_alloc` 申请并写入了 UTF-8 的内存
#[unsafe(no_mangle)]
pub unsafe extern "C" fn oc_call(op_ptr: *const u8, op_len: usize, in_ptr: *const u8, in_len: usize) -> u64 {
    let (op, input) = unsafe { (std::slice::from_raw_parts(op_ptr, op_len), std::slice::from_raw_parts(in_ptr, in_len)) };
    let op = std::str::from_utf8(op).unwrap_or("");
    let input = std::str::from_utf8(input).unwrap_or("");
    let out = call_str(op, input).into_bytes();
    let len = out.len();
    let mut boxed = out.into_boxed_slice();
    let ptr = boxed.as_mut_ptr();
    std::mem::forget(boxed);
    ((ptr as u64) << 32) | len as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_returns_a_patch_with_the_right_half() {
        let mut tl = opencut_core::Timeline::new_default("tl", "主时间轴");
        tl.items = vec![serde_json::from_value(json!({
            "id": "a", "kind": "video", "trackId": "V1", "startFrame": 0, "durationInFrames": 100,
            "srcInFrame": 10, "playbackRate": 1.0, "sourceAssetId": "s", "volume": 1.0, "fadeInFrames": 0, "fadeOutFrames": 0
        }))
        .unwrap()];
        let input = json!({ "timeline": tl, "itemId": "a", "frame": 40, "rightId": "b" }).to_string();
        let out = call("split", &input);
        assert_eq!(out["changed"], true);
        let ups = out["upserts"].as_array().unwrap();
        assert_eq!(ups.len(), 2, "左半段改短 + 新增右半段");
        assert_eq!(ups[1]["item"]["id"], "b");
        assert_eq!(ups[1]["after"], "a");
        assert_eq!(ups[1]["item"]["srcInFrame"], 50);
        assert_eq!(ups[1]["item"]["audioDetached"], false, "空值显式写出");
        let mut t = tl.clone();
        t.items[0].transform.crop_left = 0.1;
        let text = call_str("split", &json!({ "timeline": t, "itemId": "a", "frame": 40, "rightId": "b" }).to_string());
        assert!(text.contains("\"cropLeft\":0.1,") || text.contains("\"cropLeft\":0.1}"), "f32 保持最短表示: {text}");
        assert!(ups[1]["item"]["linkGroup"].is_null());
        assert!(call("split", &json!({ "timeline": tl, "itemId": "a", "frame": 0, "rightId": "b" }).to_string())["error"].is_string());
    }
}
