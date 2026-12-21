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
}

#[derive(Debug, Serialize)]
pub struct Upsert {
    pub item: TimelineItem,
    pub after: Option<String>,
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
            p.upserts.push(Upsert { item: i.clone(), after: prev.clone() });
        }
        prev = Some(i.id.clone());
    }
    if before.markers != after.markers {
        p.markers = Some(after.markers.clone());
    }
    if before.transitions != after.transitions {
        p.transitions = Some(after.transitions.clone());
    }
    p.changed = !p.removed.is_empty() || !p.upserts.is_empty() || p.markers.is_some() || p.transitions.is_some();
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
    frame: i64,
    #[serde(default)]
    right_id: String,
}

#[derive(Deserialize)]
struct MagnetizeInput {
    prev: Timeline,
    next: Timeline,
    #[serde(default)]
    force: bool,
}

/// 执行一个剪辑操作，返回补丁 JSON（出错时 `{"error": "..."}`）
pub fn call(op: &str, input: &str) -> Value {
    let result: Result<Patch, String> = (|| match op {
        "split" | "remove" | "rippleDelete" => {
            let inp: EditInput = serde_json::from_str(input).map_err(|e| format!("输入解析失败: {e}"))?;
            let mut tl = inp.timeline.clone();
            match op {
                "split" => {
                    opencut_core::edit::split_linked(&mut tl, &inp.item_id, inp.frame, &inp.right_id)?;
                }
                "remove" => {
                    opencut_core::edit::remove_items(&mut tl, &inp.item_ids);
                }
                _ => {
                    opencut_core::edit::ripple_delete_items(&mut tl, &inp.item_ids);
                }
            }
            Ok(diff(&inp.timeline, &tl))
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
        Ok(p) => serde_json::to_value(p).unwrap_or_else(|e| json!({ "error": e.to_string() })),
        Err(e) => json!({ "error": e }),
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
    let out = call(op, input).to_string().into_bytes();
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
        assert!(call("split", &json!({ "timeline": tl, "itemId": "a", "frame": 0, "rightId": "b" }).to_string())["error"].is_string());
    }
}
