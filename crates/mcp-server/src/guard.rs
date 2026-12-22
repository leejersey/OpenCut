//! 工程安全护栏：所有工具写入前统一校验（不依赖每个工具各自检查）。
//!
//! 锁定轨道：修改前后同一时间轴上锁定轨道的内容必须完全一致（不允许改动、删除、移入或新增片段）。
//! 目标工程的隔离见 `caller`。

use opencut_core::{ProjectDoc, TimelineItem};

/// 修改是否动到了锁定轨道；返回给 Agent 的说明
pub fn locked_track_violation(before: &ProjectDoc, after: &ProjectDoc) -> Option<String> {
    for old in &before.timelines {
        let Some(new) = after.timelines.iter().find(|t| t.id == old.id) else { continue };
        for (track_id, flags) in old.tracks.iter().filter(|(_, f)| f.locked) {
            let pick = |items: &[TimelineItem]| {
                let mut v: Vec<TimelineItem> = items.iter().filter(|i| &i.track_id == track_id).cloned().collect();
                v.sort_by(|a, b| a.id.cmp(&b.id));
                v
            };
            if pick(&old.items) != pick(&new.items) {
                let _ = flags;
                return Some(format!(
                    "轨道 {track_id} 已锁定，本次修改会改动该轨道上的内容，已拒绝。请只修改未锁定的轨道，或请用户先解锁该轨道"
                ));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::McpServerState;
    use std::sync::{Arc, Mutex};

    fn clip(id: &str, track: &str, start: i64) -> TimelineItem {
        serde_json::from_value(serde_json::json!({ "id": id, "kind": "video", "trackId": track, "startFrame": start, "durationInFrames": 30 })).unwrap()
    }

    #[test]
    fn any_change_on_a_locked_track_is_rejected() {
        let mut before = ProjectDoc::new("t");
        before.timelines[0].items = vec![clip("a", "V1", 0), clip("b", "V2", 0)];
        before.timelines[0].tracks.get_mut("V1").unwrap().locked = true;
        let ok = |f: &dyn Fn(&mut ProjectDoc)| {
            let mut after = before.clone();
            f(&mut after);
            locked_track_violation(&before, &after).is_none()
        };
        assert!(ok(&|d| d.timelines[0].items[1].start_frame = 50), "改未锁定轨道可以");
        assert!(ok(&|d| d.timelines[0].items.reverse()), "只是数组顺序变化不算");
        assert!(!ok(&|d| d.timelines[0].items[0].duration_in_frames = 10), "改锁定轨道片段");
        assert!(!ok(&|d| d.timelines[0].items[0].start_frame = 5), "移动锁定轨道片段");
        assert!(!ok(&|d| { d.timelines[0].items.remove(0); }), "删除锁定轨道片段");
        assert!(!ok(&|d| d.timelines[0].items[1].track_id = "V1".into()), "把片段移进锁定轨道");
        assert!(!ok(&|d| d.timelines[0].items.push(clip("c", "V1", 90))), "往锁定轨道新增片段");
    }

    fn state_with_two_projects() -> (McpServerState, String, String) {
        let store = Arc::new(opencut_storage::ProjectStore::open_in_memory().unwrap());
        let mk = |name: &str| {
            let mut doc = ProjectDoc::new(name);
            doc.timelines[0].items = vec![clip("c1", "V1", 0), clip("c2", "V2", 0)];
            store.save_project(doc.clone(), None).unwrap()
        };
        let (a, b) = (mk("A"), mk("B"));
        let (tx, _rx) = tokio::sync::broadcast::channel(16);
        let state = McpServerState {
            store: Arc::clone(&store),
            compositor: Arc::new(Mutex::new(None)),
            token: "t".into(),
            skills_dir: std::env::temp_dir(),
            bound_port: Arc::new(Mutex::new(0)),
            active_project_id: Arc::new(Mutex::new(Some(a.id.clone()))),
            caller: Default::default(),
            change_tx: tx,
        };
        (state, a.id, b.id)
    }

    /// 复现：通过 MCP 分割 / 修改 / 删除锁定轨道上的片段 → 全部拒绝
    #[test]
    fn tools_cannot_touch_locked_tracks() {
        let (state, a, _) = state_with_two_projects();
        let mut doc = state.store.load_project(&a).unwrap().unwrap();
        doc.timelines[0].tracks.get_mut("V1").unwrap().locked = true;
        state.store.save_project(doc.clone(), Some(doc.revision)).unwrap();
        let call = |name: &str, args: serde_json::Value| crate::tools::handle_tool_call(&state, name, &args);
        for (name, args) in [
            ("split_clip", serde_json::json!({ "itemId": "c1", "splitFrame": 10 })),
            ("update_clip", serde_json::json!({ "itemId": "c1", "volume": 0.5 })),
            ("remove_clip", serde_json::json!({ "itemId": "c1" })),
            ("ripple_delete_clip", serde_json::json!({ "itemId": "c1" })),
        ] {
            let res = call(name, args);
            assert_eq!(res["isError"], true, "{name} 应被拒绝: {res}");
            assert!(res["content"][0]["text"].as_str().unwrap().contains("锁定"));
        }
        let after = state.store.load_project(&a).unwrap().unwrap();
        assert_eq!(after.timelines[0].items.iter().filter(|i| i.track_id == "V1").count(), 1);
        // 未锁定轨道照常
        assert!(call("update_clip", serde_json::json!({ "itemId": "c2", "volume": 0.5 })).get("isError").is_none());
    }
}
