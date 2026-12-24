//! 草稿编辑会话：会话期间 AI 的所有修改写入内存草稿副本，不落盘；
//! 用户预览后「应用」（一次性按开始时的 revision CAS 写回，可撤回）或「放弃」。
//!
//! - `auto`：Agent 可自行提交（`commit_edit_session`）；
//! - `manual`：只能由用户在 OpenCut 界面确认提交。
//!
//! 审批模式（是否在每轮 Agent 运行前自动开启 manual 会话）存于 KV。手动审批的一轮 Agent 在整轮里都不能直接落盘：
//! 它改到哪个工程就为哪个工程开草稿；用户中途批准后接着改会进入新草稿，中途放弃后这个工程不再接受本轮的修改。
//!
//! 全部写入（草稿或落盘）都经过 `write`，写完才放锁：一轮 Agent 停止或结束后，还在执行的工具也不能再写入。

use opencut_core::{ClipKind, ProjectDoc, TimelineItem};
use opencut_storage::ProjectStore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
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
    /// 草稿内容的版本：每次修改都变，用户批准时核对是不是自己看过的那一版
    pub draft_revision: u64,
    /// 会话内执行过的修改类工具
    pub tool_calls: Vec<String>,
}

#[derive(Default)]
struct Sessions {
    drafts: HashMap<String, DraftSession>,
    /// 正在运行的各轮 Agent：不在其中的一律不能写入
    active: HashSet<String>,
    /// 草稿版本计数（全部草稿共用，放弃后重开也不会重复）
    revisions: u64,
    /// 全部修改都要经用户确认的调用方（手动审批的一轮 Agent）
    approval: HashSet<String>,
    /// 被用户放弃过草稿的 (调用方, 工程)
    rejected: HashSet<(String, String)>,
}

fn sessions() -> &'static Mutex<Sessions> {
    static SESSIONS: OnceLock<Mutex<Sessions>> = OnceLock::new();
    SESSIONS.get_or_init(Default::default)
}

fn lock() -> Result<std::sync::MutexGuard<'static, Sessions>, String> {
    sessions().lock().map_err(|_| "草稿锁异常".to_string())
}

impl Sessions {
    /// 一轮 Agent 只有在运行期间才能写入；其他调用方不受限
    fn check_running(&self, owner: &str) -> Result<(), String> {
        if !crate::caller::is_turn(owner) || self.active.contains(owner) {
            return Ok(());
        }
        Err("本轮 AI 剪辑已结束或被停止，这次修改没有写入".into())
    }

    fn next_revision(&mut self) -> u64 {
        self.revisions += 1;
        self.revisions
    }

    /// 没有草稿时能否继续修改
    fn check_rejected(&self, project_id: &str, owner: &str) -> Result<(), String> {
        if !self.rejected.contains(&(owner.to_string(), project_id.to_string())) {
            return Ok(());
        }
        Err(if crate::caller::is_turn(owner) {
            "用户已放弃本轮的草稿，这次修改没有写入。请停止修改这个工程，直接向用户说明已停下并询问想怎么改".into()
        } else {
            "用户已放弃这份草稿，这次修改没有写入。用户要求继续时，先调用 begin_edit_session 开一份新草稿".into()
        })
    }

    fn open(&mut self, store: &ProjectStore, project_id: &str, mode: &str, owner: &str) -> Result<DraftSession, String> {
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
            draft_revision: self.next_revision(),
            tool_calls: Vec::new(),
        };
        self.drafts.insert(project_id.to_string(), session.clone());
        Ok(session)
    }
}

/// 一轮 Agent 开始：之后它才能写入。`approval` = 全部修改都要经用户确认
pub fn start_turn(owner: &str, approval: bool) {
    if let Ok(mut s) = lock() {
        s.active.insert(owner.to_string());
        if approval {
            s.approval.insert(owner.to_string());
        }
    }
}

/// 停止一轮 Agent 的写入。返回时正在进行的写入已完成，之后的一律拒绝；已有的草稿留给用户处理
pub fn stop_turn(owner: &str) {
    if let Ok(mut s) = lock() {
        s.active.remove(owner);
    }
}

/// 该调用方现在能否写入（一轮 Agent 须在运行中）
pub fn is_running(owner: &str) -> bool {
    lock().is_ok_and(|s| s.check_running(owner).is_ok())
}

pub fn needs_approval(owner: &str) -> bool {
    lock().is_ok_and(|s| s.approval.contains(owner))
}

/// 一轮 Agent 结束：清除它的规则（留下的草稿继续等用户处理）
pub fn forget_turn(owner: &str) {
    if let Ok(mut s) = lock() {
        s.active.remove(owner);
        s.approval.remove(owner);
        s.rejected.retain(|(o, _)| o != owner);
    }
}

/// 本轮是否被用户放弃过这个工程的草稿
pub fn was_rejected(project_id: &str, owner: &str) -> bool {
    lock().is_ok_and(|s| s.check_rejected(project_id, owner).is_err())
}

/// 归该调用方所有的草稿：丢掉没有实际改动的，返回其余的工程 ID
pub fn settle(store: &ProjectStore, owner: &str) -> Vec<String> {
    let ids: Vec<String> = lock()
        .map(|s| s.drafts.values().filter(|d| d.owner == owner).map(|d| d.project_id.clone()).collect())
        .unwrap_or_default();
    let (pending, unchanged): (Vec<_>, Vec<_>) =
        ids.into_iter().partition(|id| view(store, id).is_some_and(|v| v["summary"]["changed"].as_bool().unwrap_or(false)));
    for id in &unchanged {
        discard(id);
    }
    pending
}

/// 修改前取得自己的草稿：需要确认的调用方没有草稿时当场开一份（以调用方读到的版本为准）。
/// 返回 `None` 表示可以直接落盘；别人的草稿、用户已放弃时报错
pub fn prepare(store: &ProjectStore, project_id: &str, owner: &str, revision: u64) -> Result<Option<DraftSession>, String> {
    let mut s = lock()?;
    s.check_running(owner)?;
    if let Some(d) = s.drafts.get(project_id) {
        return if d.owner == owner { Ok(Some(d.clone())) } else { Err(foreign_draft_error()) };
    }
    s.check_rejected(project_id, owner)?;
    if !s.approval.contains(owner) {
        return Ok(None);
    }
    let draft = s.open(store, project_id, "manual", owner)?;
    if draft.base_revision != revision {
        s.drafts.remove(project_id);
        return Err("工程刚刚有新的修改，请重新读取后再改".into());
    }
    Ok(Some(draft))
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

/// 新一轮 Agent 接手上一轮留下的草稿，在它的基础上继续修改。
/// 外部客户端的、或另一轮还在写的草稿不能接手，报错让用户先处理
pub fn adopt(project_id: &str, owner: &str) -> Result<(), String> {
    let mut s = lock()?;
    let needs_approval = s.approval.contains(owner);
    let Some(d) = s.drafts.get(project_id) else { return Ok(()) };
    if d.owner != owner && (!crate::caller::is_turn(&d.owner) || s.active.contains(&d.owner)) {
        return Err(foreign_draft_error());
    }
    let d = s.drafts.get_mut(project_id).expect("草稿存在");
    d.owner = owner.to_string();
    // 上一轮开的是「可自行提交」的草稿：需要确认的一轮接手后也必须由用户确认
    if needs_approval {
        d.mode = "manual".into();
    }
    Ok(())
}

/// 开启会话；自己已有会话时直接返回（不覆盖未确认的草稿）
pub fn begin(store: &ProjectStore, project_id: &str, mode: &str, owner: &str) -> Result<DraftSession, String> {
    if !matches!(mode, "auto" | "manual") {
        return Err(format!("会话模式只能是 auto 或 manual: {mode}"));
    }
    let mut s = lock()?;
    s.check_running(owner)?;
    if let Some(existing) = s.drafts.get(project_id) {
        if existing.owner != owner {
            return Err(foreign_draft_error());
        }
        return Ok(existing.clone());
    }
    if crate::caller::is_turn(owner) {
        s.check_rejected(project_id, owner)?;
    } else {
        s.rejected.remove(&(owner.to_string(), project_id.to_string()));
    }
    // 需要用户确认的一轮不能自己换成可自行提交的草稿
    let mode = if s.approval.contains(owner) { "manual" } else { mode };
    s.open(store, project_id, mode, owner)
}

pub fn get(project_id: &str) -> Option<DraftSession> {
    lock().ok()?.drafts.get(project_id).cloned()
}

/// 写入工具修改后的文档：有自己的草稿就进草稿，否则直接落盘。返回 (写入后的文档, 是否进了草稿)。
/// 检查和写入在同一把锁里完成，停止、批准、放弃不会插进中间。`expected_rev` = 调用方读到的工程版本
pub fn write(
    store: &ProjectStore,
    owner: &str,
    doc: ProjectDoc,
    expected_rev: u64,
    tool: &str,
) -> Result<(ProjectDoc, bool), String> {
    let project_id = doc.id.clone();
    let mut s = lock()?;
    s.check_running(owner)?;
    if !s.drafts.contains_key(&project_id) {
        // 刚才还在的草稿被用户批准或放弃了：不能退回直接落盘
        s.check_rejected(&project_id, owner)?;
        if s.approval.contains(owner) {
            return Err("草稿刚被用户处理，这次修改没有写入，请重新读取工程后再改".into());
        }
        // 工具（Agent / 逐字稿剪辑等）改工程前先存一个版本，20 秒内的连续修改只存一次
        let _ = store.create_snapshot(&project_id, "tool", Some(tool), 20);
        return store.save_project(doc, Some(expected_rev)).map(|d| (d, false)).map_err(|e| e.to_string());
    }
    let draft_revision = s.next_revision();
    let session = s.drafts.get_mut(&project_id).expect("草稿存在");
    if session.owner != owner {
        return Err(foreign_draft_error());
    }
    // 读取之后草稿被批准、又开了新的一份：旧内容不能盖掉新草稿
    if session.base_revision != expected_rev {
        return Err("草稿刚被用户处理，这次修改没有写入，请重新读取工程后再改".into());
    }
    session.doc = doc.clone();
    session.draft_revision = draft_revision;
    if !tool.is_empty() {
        session.tool_calls.push(tool.to_string());
    }
    Ok((doc, true))
}

pub fn discard(project_id: &str) -> bool {
    lock().map(|mut s| s.drafts.remove(project_id).is_some()).unwrap_or(false)
}

/// 用户在界面点了「放弃」：开这份草稿的调用方不能接着改这个工程
pub fn reject(project_id: &str) -> bool {
    let Ok(mut s) = lock() else { return false };
    let Some(d) = s.drafts.remove(project_id) else { return false };
    s.rejected.insert((d.owner, project_id.to_string()));
    true
}

/// 用户批准草稿。`reviewed` = 用户看到的草稿版本，之后 AI 又改过就不应用，让用户重新确认
pub fn commit(store: &ProjectStore, project_id: &str, reviewed: u64) -> Result<ProjectDoc, String> {
    commit_if(store, project_id, |_, d| {
        if d.draft_revision == reviewed {
            return Ok(());
        }
        Err("草稿在你查看后又有新的修改，这次没有应用；请看过最新内容后重新确认".into())
    })
}

/// Agent 自行提交：只限自己的、不需要用户确认的草稿
pub fn commit_own(store: &ProjectStore, project_id: &str, owner: &str) -> Result<ProjectDoc, String> {
    commit_if(store, project_id, |s, d| {
        s.check_running(owner)?;
        if d.owner != owner {
            return Err(foreign_draft_error());
        }
        if d.mode != "auto" || s.approval.contains(owner) {
            return Err("当前为需要用户确认的草稿（manual），请告诉用户在 OpenCut 的 AI 面板中点击「应用」".into());
        }
        Ok(())
    })
}

/// 把草稿一次性写回数据库：以开启会话时的 revision 做 CAS，期间工程被改过则拒绝覆盖
fn commit_if(
    store: &ProjectStore,
    project_id: &str,
    allow: impl FnOnce(&Sessions, &DraftSession) -> Result<(), String>,
) -> Result<ProjectDoc, String> {
    // 写回期间一直持锁：AI 同时在改的话，要么进这份草稿，要么进下一份，不会丢
    let mut s = lock()?;
    let session = s.drafts.get(project_id).cloned().ok_or_else(|| "当前没有待提交的草稿".to_string())?;
    allow(&s, &session)?;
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
    s.drafts.remove(project_id);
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
    if (b.width, b.height) != (d.width, d.height) {
        steps.push(format!("画布 {}×{} → {}×{}", b.width, b.height, d.width, d.height));
    }
    if steps.is_empty() && !crate::tools::same_content(base, draft) {
        steps.push("其他设置有变化（复合片段内部、素材信息等）".into());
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
        "draftRevision": session.draft_revision,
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

        let saved = commit(&state.store, &pid, get(&pid).unwrap().draft_revision).unwrap();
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
        let err = commit(&state.store, &pid, get(&pid).unwrap().draft_revision).unwrap_err();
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
