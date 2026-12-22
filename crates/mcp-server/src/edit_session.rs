//! 草稿编辑会话：会话期间 AI 的所有修改写入内存草稿副本，不落盘；
//! 用户预览后「应用」（一次性按开始时的 revision CAS 写回，可撤回）或「放弃」。
//!
//! - `auto`：Agent 可自行提交（`commit_edit_session`）；
//! - `manual`：只能由用户在 OpenCut 界面确认提交。
//!
//! 审批模式（是否在每轮 Agent 运行前自动开启 manual 会话）存于 KV。

use opencut_core::{ClipKind, ProjectDoc, TimelineItem};
use opencut_storage::ProjectStore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

const APPROVAL_MODE_KEY: &str = "agent:approval_mode";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftSession {
    pub project_id: String,
    /// 开启会话时数据库中的工程版本，提交时据此 CAS
    pub base_revision: u64,
    /// manual | auto
    pub mode: String,
    /// 草稿归属的调用方（见 `caller`）：其他调用方不能写入 / 提交 / 放弃
    pub owner: String,
    pub doc: ProjectDoc,
    /// 会话内执行过的修改类工具
    pub tool_calls: Vec<String>,
}

fn drafts() -> &'static Mutex<HashMap<String, DraftSession>> {
    static DRAFTS: OnceLock<Mutex<HashMap<String, DraftSession>>> = OnceLock::new();
    DRAFTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 每轮 Agent 运行前是否自动开启需用户确认的草稿会话
pub fn approval_mode(store: &ProjectStore) -> String {
    store
        .get_kv(APPROVAL_MODE_KEY)
        .ok()
        .flatten()
        .filter(|m| m == "manual")
        .unwrap_or_else(|| "auto".into())
}

pub fn set_approval_mode(store: &ProjectStore, mode: &str) -> Result<(), String> {
    if !matches!(mode, "auto" | "manual") {
        return Err(format!("审批模式只能是 auto 或 manual: {mode}"));
    }
    store.set_kv(APPROVAL_MODE_KEY, mode).map_err(|e| e.to_string())
}

fn foreign_draft_error() -> String {
    "该工程有其他 AI 会话的草稿等待处理，请先在 OpenCut 的 AI 面板中「应用」或「放弃」，再修改这个工程".into()
}

/// 自己的草稿会话；工程上有别人的草稿时报错
pub fn own(project_id: &str, owner: &str) -> Result<Option<DraftSession>, String> {
    match get(project_id) {
        Some(s) if s.owner != owner => Err(foreign_draft_error()),
        other => Ok(other),
    }
}

/// 新一轮 Agent 接手该工程上还没处理的草稿，在它的基础上继续修改
pub fn adopt(project_id: &str, owner: &str) {
    if let Ok(mut map) = drafts().lock() {
        if let Some(s) = map.get_mut(project_id) {
            s.owner = owner.to_string();
        }
    }
}

/// 开启会话；自己已有会话时直接返回（不覆盖未确认的草稿）
pub fn begin(store: &ProjectStore, project_id: &str, mode: &str, owner: &str) -> Result<DraftSession, String> {
    if !matches!(mode, "auto" | "manual") {
        return Err(format!("会话模式只能是 auto 或 manual: {mode}"));
    }
    let mut map = drafts().lock().map_err(|_| "草稿锁异常".to_string())?;
    if let Some(existing) = map.get(project_id) {
        if existing.owner != owner {
            return Err(foreign_draft_error());
        }
        return Ok(existing.clone());
    }
    let doc = store
        .load_project(project_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("工程不存在: {project_id}"))?;
    let session = DraftSession {
        project_id: project_id.to_string(),
        base_revision: doc.revision,
        mode: mode.to_string(),
        owner: owner.to_string(),
        doc,
        tool_calls: Vec::new(),
    };
    map.insert(project_id.to_string(), session.clone());
    Ok(session)
}

pub fn get(project_id: &str) -> Option<DraftSession> {
    drafts().lock().ok()?.get(project_id).cloned()
}

/// 自己的会话存在时把工具修改后的文档写入草稿（返回 false 表示没有会话，应正常落盘；别人的草稿报错）
pub fn update_doc(project_id: &str, owner: &str, doc: ProjectDoc, tool: &str) -> Result<bool, String> {
    let mut map = drafts().lock().map_err(|_| "草稿锁异常".to_string())?;
    let Some(session) = map.get_mut(project_id) else {
        return Ok(false);
    };
    if session.owner != owner {
        return Err(foreign_draft_error());
    }
    session.doc = doc;
    if !tool.is_empty() {
        session.tool_calls.push(tool.to_string());
    }
    Ok(true)
}

pub fn discard(project_id: &str) -> bool {
    drafts().lock().map(|mut m| m.remove(project_id).is_some()).unwrap_or(false)
}

/// 把草稿一次性写回数据库：以开启会话时的 revision 做 CAS，期间工程被改过则拒绝覆盖
pub fn commit(store: &ProjectStore, project_id: &str) -> Result<ProjectDoc, String> {
    let session = get(project_id).ok_or_else(|| "当前没有待提交的草稿".to_string())?;
    // 批准 AI 草稿前先存一个版本，随时可以回到 AI 修改之前
    let _ = store.create_snapshot(project_id, "tool", Some("批准 AI 草稿"), 0);
    let saved = store
        .save_project(session.doc.clone(), Some(session.base_revision))
        .map_err(|e| {
            let msg = e.to_string();
            if msg.contains("冲突") {
                "草稿期间工程已被修改，无法直接覆盖；请放弃草稿后重新让 AI 执行".to_string()
            } else {
                msg
            }
        })?;
    discard(project_id);
    Ok(saved)
}

fn active_timeline(doc: &ProjectDoc) -> Option<&opencut_core::Timeline> {
    doc.timelines
        .iter()
        .find(|t| t.id == doc.active_timeline_id)
        .or_else(|| doc.timelines.first())
}

fn kind_label(kind: &ClipKind) -> &'static str {
    match kind {
        ClipKind::Video => "视频",
        ClipKind::Audio => "音频",
        ClipKind::Image => "图片",
        ClipKind::Text => "字幕/文字",
        _ => "其他",
    }
}

fn content_end(items: &[TimelineItem]) -> i64 {
    items
        .iter()
        .filter(|i| !i.disabled && matches!(i.kind, ClipKind::Video | ClipKind::Audio | ClipKind::Image))
        .map(|i| i.start_frame + i.duration_in_frames)
        .max()
        .unwrap_or(0)
}

/// 草稿相对开启时工程的变更摘要（供用户审批）
pub fn summarize(base: &ProjectDoc, draft: &ProjectDoc) -> Value {
    let (Some(b), Some(d)) = (active_timeline(base), active_timeline(draft)) else {
        return json!({ "steps": ["时间轴结构发生变化"], "changed": true });
    };
    let fps = d.fps.max(1) as f64;
    let before: HashMap<&str, &TimelineItem> = b.items.iter().map(|i| (i.id.as_str(), i)).collect();
    let after: HashMap<&str, &TimelineItem> = d.items.iter().map(|i| (i.id.as_str(), i)).collect();
    let mut added: HashMap<&'static str, usize> = HashMap::new();
    let mut removed: HashMap<&'static str, usize> = HashMap::new();
    let mut modified: HashMap<&'static str, usize> = HashMap::new();
    for (id, item) in &after {
        match before.get(id) {
            None => *added.entry(kind_label(&item.kind)).or_default() += 1,
            Some(old) if old != item => *modified.entry(kind_label(&item.kind)).or_default() += 1,
            _ => {}
        }
    }
    for (id, item) in &before {
        if !after.contains_key(id) {
            *removed.entry(kind_label(&item.kind)).or_default() += 1;
        }
    }
    let fmt = |m: &HashMap<&'static str, usize>| {
        let mut v: Vec<String> = m.iter().map(|(k, n)| format!("{k} {n}")).collect();
        v.sort();
        v.join("、")
    };
    let mut steps = Vec::new();
    let (db, dd) = (content_end(&b.items) as f64 / fps, content_end(&d.items) as f64 / fps);
    if (db - dd).abs() >= 0.05 {
        steps.push(format!("成片时长 {db:.1}s → {dd:.1}s（{:+.1}s）", dd - db));
    }
    if !removed.is_empty() {
        steps.push(format!("删除片段：{}", fmt(&removed)));
    }
    if !added.is_empty() {
        steps.push(format!("新增片段：{}", fmt(&added)));
    }
    if !modified.is_empty() {
        steps.push(format!("修改片段：{}", fmt(&modified)));
    }
    if b.transitions != d.transitions {
        steps.push(format!("转场 {} → {} 个", b.transitions.len(), d.transitions.len()));
    }
    if b.caption_style != d.caption_style {
        steps.push(format!("字幕样式改为「{}」", d.caption_style.preset));
    }
    if b.tracks != d.tracks || b.track_order != d.track_order {
        steps.push("轨道设置有变化（新增轨道 / 闪避 / 静音等）".into());
    }
    if b.markers != d.markers {
        steps.push(format!("标记 {} → {} 个", b.markers.len(), d.markers.len()));
    }
    if base.assets.len() != draft.assets.len() {
        steps.push(format!("素材 {} → {} 个", base.assets.len(), draft.assets.len()));
    }
    let changed = !steps.is_empty();
    json!({
        "changed": changed,
        "steps": steps,
        "durationBeforeSec": (db * 100.0).round() / 100.0,
        "durationAfterSec": (dd * 100.0).round() / 100.0,
    })
}

/// 会话视图：摘要 + 草稿文档（前端预览用）
pub fn view(store: &ProjectStore, project_id: &str) -> Option<Value> {
    let session = get(project_id)?;
    let base = store.load_project(project_id).ok().flatten()?;
    let summary = summarize(&base, &session.doc);
    Some(json!({
        "projectId": project_id,
        "mode": session.mode,
        "baseRevision": session.base_revision,
        "toolCalls": session.tool_calls,
        "summary": summary,
        "doc": session.doc,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::handle_tool_call;
    use crate::McpServerState;
    use opencut_core::{ClipFilters, ClipTransform};
    use std::sync::Arc;

    fn state_with_clip() -> (McpServerState, String) {
        let store = Arc::new(ProjectStore::open_in_memory().unwrap());
        let mut doc = store.create_project("草稿测试").unwrap();
        doc.timelines[0].items.push(TimelineItem {
            id: "c1".into(),
            kind: ClipKind::Video,
            track_id: "V1".into(),
            start_frame: 0,
            duration_in_frames: 300,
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
        });
        let saved = store.save_project(doc.clone(), Some(doc.revision)).unwrap();
        let (tx, _rx) = tokio::sync::broadcast::channel(16);
        let state = McpServerState {
            store,
            compositor: Arc::new(std::sync::Mutex::new(None)),
            token: "t".into(),
            skills_dir: std::env::temp_dir(),
            bound_port: Arc::new(std::sync::Mutex::new(0)),
            active_project_id: Arc::new(std::sync::Mutex::new(Some(saved.id.clone()))),
            caller: Default::default(),
            change_tx: tx,
        };
        (state, saved.id)
    }

    #[test]
    fn manual_session_keeps_real_project_untouched_until_user_commits() {
        let (state, pid) = state_with_clip();
        let call = |name: &str, args: Value| handle_tool_call(&state, name, &args);
        assert!(call("begin_edit_session", json!({ "mode": "manual" })).get("isError").is_none());
        let res = call("split_clip", json!({ "itemId": "c1", "splitFrame": 120 }));
        assert!(res.get("isError").is_none(), "{res}");

        // 真实工程未变；草稿里已拆成两段
        assert_eq!(state.store.load_project(&pid).unwrap().unwrap().timelines[0].items.len(), 1);
        assert_eq!(get(&pid).unwrap().doc.timelines[0].items.len(), 2);
        assert_eq!(get(&pid).unwrap().tool_calls, vec!["split_clip".to_string()]);
        // 读取类工具看到的是草稿
        let tl = call("read_timeline", json!({}));
        assert!(tl["content"][0]["text"].as_str().unwrap().matches("\"id\"").count() >= 2);

        let review = call("review_edit_session", json!({}));
        let text = review["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("新增片段") && text.contains("修改片段"), "{text}");
        // manual 模式下 Agent 不能自行提交
        assert!(call("commit_edit_session", json!({})).get("isError").is_some());

        let saved = commit(&state.store, &pid).unwrap();
        assert_eq!(saved.timelines[0].items.len(), 2);
        assert!(get(&pid).is_none());
    }

    #[test]
    fn commit_refuses_to_overwrite_concurrent_edits_and_discard_restores() {
        let (state, pid) = state_with_clip();
        begin(&state.store, &pid, "auto", "ui").unwrap();
        handle_tool_call(&state, "split_clip", &json!({ "itemId": "c1", "splitFrame": 100 }));
        // 用户在草稿期间直接改了真实工程
        let mut real = state.store.load_project(&pid).unwrap().unwrap();
        real.name = "用户改名".into();
        state.store.save_project(real.clone(), Some(real.revision)).unwrap();
        let err = commit(&state.store, &pid).unwrap_err();
        assert!(err.contains("已被修改"), "{err}");
        assert!(discard(&pid));
        assert_eq!(state.store.load_project(&pid).unwrap().unwrap().timelines[0].items.len(), 1);

        // auto 模式下 Agent 可以自行提交
        begin(&state.store, &pid, "auto", "ui").unwrap();
        handle_tool_call(&state, "split_clip", &json!({ "itemId": "c1", "splitFrame": 100 }));
        let res = handle_tool_call(&state, "commit_edit_session", &json!({}));
        assert!(res.get("isError").is_none(), "{res}");
        assert_eq!(state.store.load_project(&pid).unwrap().unwrap().timelines[0].items.len(), 2);
    }

    #[test]
    fn approval_mode_defaults_to_auto() {
        let store = ProjectStore::open_in_memory().unwrap();
        assert_eq!(approval_mode(&store), "auto");
        set_approval_mode(&store, "manual").unwrap();
        assert_eq!(approval_mode(&store), "manual");
        assert!(set_approval_mode(&store, "yolo").is_err());
    }
}
