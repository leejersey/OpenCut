//! 调用方会话：每个调用方（OpenCut 发起的一轮 Agent、每个外部 MCP 会话、界面自身）各自持有目标工程，互不影响。
//!
//! - 界面：跟随当前打开的工程；界面按钮触发的工具用 `McpServerState::for_project` 指定工程；
//! - OpenCut 发起的一轮 Agent：固定本轮的工程。Codex 每轮带专属凭证（`x-opencut-turn`），本轮结束凭证即失效，
//!   没退干净的进程不能再改工程；Antigravity 不支持按次传凭证，本轮期间新建的会话归本轮，已有会话须重新确认目标；
//! - 外部 MCP 客户端：按 `mcp-session-id` 区分。首次使用时绑定界面打开的工程；之后界面换了工程而它没有明确选过目标，
//!   则报错要求先 `target_project`，不猜测也不悄悄改到别的工程。

use crate::McpServerState;
use axum::http::HeaderMap;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub const TURN_HEADER: &str = "x-opencut-turn";
pub const SESSION_HEADER: &str = "mcp-session-id";
const MAX_SESSIONS: usize = 256;
const TURN_PREFIX: &str = "turn_";

/// 该调用方是 OpenCut 发起的一轮 Agent
pub fn is_turn(owner: &str) -> bool {
    owner.starts_with(TURN_PREFIX)
}

#[derive(Debug, Default, Clone)]
struct Target {
    project: Option<String>,
    /// 明确选择过（target_project / create_project / 本轮固定），不受界面切换影响
    explicit: bool,
    /// 需要重新选择工程的原因（选择后清除）
    confirm: Option<String>,
}

#[derive(Debug)]
pub struct CallerSession {
    id: String,
    /// 界面自身：没有指定工程时跟随当前打开的工程
    follow_ui: bool,
    turn: bool,
    target: Mutex<Target>,
    /// 归属的无凭证一轮 Agent（Antigravity）：之后即使换了目标工程，仍算那一轮的操作
    member: Mutex<Option<String>>,
}

impl CallerSession {
    fn new(id: impl Into<String>, target: Target) -> Arc<Self> {
        Arc::new(Self { id: id.into(), follow_ui: false, turn: false, target: Mutex::new(target), member: Mutex::default() })
    }
}

/// 没有凭证的一轮 Agent（Antigravity）
#[derive(Debug, Clone)]
struct OpenTurn {
    id: String,
    project: String,
}

#[derive(Debug, Default)]
struct Registry {
    /// 会话 → (会话, 最近使用序号)
    sessions: Mutex<(HashMap<String, (Arc<CallerSession>, u64)>, u64)>,
    turns: Mutex<HashMap<String, Arc<CallerSession>>>,
    open_turn: Mutex<Option<OpenTurn>>,
}

/// 当前调用方 + 全部会话登记表（`Default` = 界面自身）
#[derive(Debug, Clone)]
pub struct CallerContext {
    session: Arc<CallerSession>,
    registry: Arc<Registry>,
}

impl Default for CallerContext {
    fn default() -> Self {
        Self {
            session: Arc::new(CallerSession { id: "ui".into(), follow_ui: true, turn: false, target: Mutex::default(), member: Mutex::default() }),
            registry: Arc::default(),
        }
    }
}

fn explicit(project: &str) -> Target {
    Target { project: Some(project.to_string()), explicit: true, confirm: None }
}

impl CallerContext {
    /// 草稿归属：同一轮 Agent 的全部调用算同一个调用方。那一轮结束后仍算它的，
    /// 重新选过工程才算独立的客户端（否则结束时还在执行的工具会变成不受约束的外部修改）
    pub fn owner(&self) -> String {
        self.session.member.lock().expect("member").clone().unwrap_or_else(|| self.session.id.clone())
    }

    /// 所属的一轮 Agent 停止或结束后不再执行工具；已结束的允许重新选择工程，之后按独立客户端继续
    pub fn check_running(&self, tool: &str) -> Result<(), String> {
        let owner = self.owner();
        if crate::edit_session::is_running(&owner) {
            return Ok(());
        }
        let can_rejoin = !self.session.turn && self.open_turn().is_none_or(|t| t.id != owner);
        match (can_rejoin, tool) {
            (true, "target_project" | "list_projects" | "opencut_status") => Ok(()),
            (true, _) => Err("本轮 AI 剪辑已结束，不能再修改工程。用户要求继续时，先调用 target_project 明确要操作的工程".into()),
            (false, _) => Err("本轮 AI 剪辑已结束或被停止，不能再修改工程".into()),
        }
    }

    fn open_turn(&self) -> Option<OpenTurn> {
        self.registry.open_turn.lock().expect("open turn").clone()
    }

    /// 该调用是否显示在 AI 面板的执行过程里（其他客户端的操作不混进本轮步骤）
    pub fn is_agent_turn(&self) -> bool {
        self.session.turn || self.open_turn().is_some_and(|t| t.id == self.owner())
    }

    /// 明确选择目标工程：只影响这个调用方自己
    pub fn set_target(&self, project: &str) {
        *self.session.target.lock().expect("target") = explicit(project);
        // 本轮期间确认要操作本轮工程的会话归本轮
        if let Some(open) = self.open_turn().filter(|t| t.project == project && !self.session.turn && !self.session.follow_ui) {
            *self.session.member.lock().expect("member") = Some(open.id);
            return;
        }
        // 原来那一轮已经结束：重新选过工程，按独立客户端继续
        let mut member = self.session.member.lock().expect("member");
        if member.as_deref().is_some_and(|m| !crate::edit_session::is_running(m)) {
            *member = None;
        }
    }
}

impl McpServerState {
    fn with_session(&self, session: Arc<CallerSession>) -> Self {
        Self { caller: CallerContext { session, registry: Arc::clone(&self.caller.registry) }, ..self.clone() }
    }

    /// 界面对指定工程调用工具（不改变其他调用方的目标）
    pub fn for_project(&self, project: &str) -> Self {
        self.with_session(CallerSession::new("ui", explicit(project)))
    }

    /// 开始一轮 Agent。`tagged` = 该 Agent 的请求会带本轮凭证（内置 Agent / Codex）
    pub fn begin_turn(&self, project: &str, tagged: bool) -> Turn {
        let id = format!("{TURN_PREFIX}{}", uuid::Uuid::new_v4().simple());
        let session = Arc::new(CallerSession { id: id.clone(), follow_ui: false, turn: true, target: Mutex::new(explicit(project)), member: Mutex::default() });
        let registry = &self.caller.registry;
        registry.turns.lock().expect("turns").insert(id.clone(), Arc::clone(&session));
        if !tagged {
            *registry.open_turn.lock().expect("open turn") = Some(OpenTurn { id: id.clone(), project: project.to_string() });
            // 该 Agent 可能复用以前建立的会话（仍指着上一轮的工程）：要求先确认目标
            for (s, _) in registry.sessions.lock().expect("sessions").0.values() {
                s.target.lock().expect("target").confirm = Some("OpenCut 开始了新一轮 AI 剪辑".into());
            }
        }
        // 审批要求跟着整轮走：中途丢了草稿、换了工程也不会变成直接落盘
        crate::edit_session::start_turn(&id, crate::edit_session::approval_mode(&self.store) == "manual");
        Turn { id, state: self.with_session(session), registry: Arc::clone(registry) }
    }

    /// 用户点了停止：正在运行的各轮 Agent 立刻不能再写入（返回时已写到一半的也已写完）
    pub fn cancel_turns(&self) {
        let ids: Vec<String> = self.caller.registry.turns.lock().expect("turns").keys().cloned().collect();
        for id in &ids {
            crate::edit_session::stop_turn(id);
        }
    }

    /// 按请求头确定调用方。返回 (该调用方的状态, 要回给客户端的会话 ID)
    pub fn for_request(&self, headers: &HeaderMap, initialize: bool) -> Result<(Self, Option<String>), String> {
        let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).filter(|v| !v.trim().is_empty()).map(str::to_string);
        let sent = header(SESSION_HEADER);
        if let Some(turn) = header(TURN_HEADER) {
            let session = self.caller.registry.turns.lock().expect("turns").get(&turn).cloned();
            return match session {
                Some(s) => Ok((self.with_session(s), sent.or_else(|| initialize.then(new_session_id)))),
                None => Err("本轮 AI 剪辑已结束或被停止，不能再修改工程".into()),
            };
        }
        // 不带会话 ID 的简单客户端共用一个会话
        let id = sent.unwrap_or_else(|| if initialize { new_session_id() } else { "anonymous".into() });
        let open = self.caller.open_turn();
        let mut guard = self.caller.registry.sessions.lock().expect("sessions");
        let (map, clock) = &mut *guard;
        *clock += 1;
        let now = *clock;
        let session = match map.get_mut(&id) {
            Some((s, used)) => {
                *used = now;
                Arc::clone(s)
            }
            None => {
                let target = match &open {
                    Some(t) if initialize => explicit(&t.project),
                    // 会话 ID 只由本服务签发：不认识说明 OpenCut 重启过，它原来的目标已丢失
                    _ if !initialize && id != "anonymous" => Target { confirm: Some("OpenCut 重新启动过".into()), ..Default::default() },
                    _ => Target::default(),
                };
                let s = CallerSession::new(id.clone(), target);
                *s.member.lock().expect("member") = open.as_ref().filter(|_| initialize).map(|t| t.id.clone());
                map.insert(id.clone(), (Arc::clone(&s), now));
                if map.len() > MAX_SESSIONS {
                    if let Some(oldest) = map.iter().min_by_key(|(_, (_, used))| *used).map(|(k, _)| k.clone()) {
                        map.remove(&oldest);
                    }
                }
                s
            }
        };
        Ok((self.with_session(session), (id != "anonymous").then_some(id)))
    }

    /// 当前调用方的目标工程
    pub fn target_project_id(&self) -> Result<String, String> {
        let ui = self.active_project_id.lock().expect("active project").clone();
        let mut target = self.caller.session.target.lock().expect("target");
        let ask = |why: &str| {
            let current = ui.as_deref().map(|u| format!("界面当前打开的工程是 {u}。")).unwrap_or_default();
            format!("{why}，为避免改错工程请先调用 target_project 明确要操作的工程。{current}可用 list_projects 查看全部工程")
        };
        if let Some(why) = &target.confirm {
            return Err(ask(why));
        }
        if target.explicit {
            if let Some(p) = &target.project {
                return Ok(p.clone());
            }
        }
        let current = match &ui {
            Some(id) => id.clone(),
            None => match self.store.get_kv("lastProjectId") {
                Ok(Some(last)) => last,
                _ => self
                    .store
                    .list_projects()
                    .map_err(|e| e.to_string())?
                    .first()
                    .map(|p| p.id.clone())
                    .ok_or_else(|| "当前没有可用工程，请先调用 create_project 创建工程".to_string())?,
            },
        };
        if self.caller.session.follow_ui {
            return Ok(current);
        }
        match &target.project {
            Some(bound) if *bound != current => Err(ask(&format!("本会话一直在操作工程 {bound}，但界面已切换到别的工程"))),
            _ => {
                target.project = Some(current.clone());
                Ok(current)
            }
        }
    }
}

fn new_session_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// 进行中的一轮 Agent；释放时凭证失效
#[must_use]
pub struct Turn {
    pub id: String,
    pub state: McpServerState,
    registry: Arc<Registry>,
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.registry.turns.lock().expect("turns").remove(&self.id);
        let mut open = self.registry.open_turn.lock().expect("open turn");
        if open.as_ref().is_some_and(|t| t.id == self.id) {
            *open = None;
            // 没退干净的进程（或误归本轮的其他客户端）：继续操作前要重新确认工程
            for (s, _) in self.registry.sessions.lock().expect("sessions").0.values() {
                if s.member.lock().expect("member").as_deref() == Some(self.id.as_str()) {
                    s.target.lock().expect("target").confirm = Some("本轮 AI 剪辑已结束".into());
                }
            }
        }
        drop(open);
        crate::edit_session::forget_turn(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit_session;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use serde_json::{json, Value};
    use tower::ServiceExt;

    /// 两个工程，界面打开的是 A
    fn setup() -> (McpServerState, String, String) {
        let store = Arc::new(opencut_storage::ProjectStore::open_in_memory().unwrap());
        let a = store.create_project("A").unwrap().id;
        let b = store.create_project("B").unwrap().id;
        let (tx, _) = tokio::sync::broadcast::channel(64);
        let state = McpServerState {
            store,
            compositor: Arc::new(Mutex::new(None)),
            token: "t".into(),
            skills_dir: std::env::temp_dir(),
            bound_port: Arc::new(Mutex::new(0)),
            active_project_id: Arc::new(Mutex::new(Some(a.clone()))),
            caller: Default::default(),
            change_tx: tx,
        };
        (state, a, b)
    }

    async fn rpc(state: &McpServerState, headers: &[(&str, &str)], method: &str, params: Value) -> (Option<String>, Value) {
        let mut req = Request::builder().method("POST").uri("/api/external-mcp/mcp").header("content-type", "application/json").header("authorization", "Bearer t");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string();
        let resp = crate::build_router(state.clone()).oneshot(req.body(Body::from(body)).unwrap()).await.unwrap();
        let sid = resp.headers().get(SESSION_HEADER).map(|v| v.to_str().unwrap().to_string());
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (sid, serde_json::from_slice::<Value>(&bytes).unwrap()["result"].clone())
    }
    async fn connect(state: &McpServerState) -> String {
        rpc(state, &[], "initialize", json!({})).await.0.expect("签发会话 ID")
    }
    /// Ok = 成功，Err = 工具返回的错误文字
    async fn tool(state: &McpServerState, headers: &[(&str, &str)], name: &str, args: Value) -> Result<(), String> {
        let res = rpc(state, headers, "tools/call", json!({ "name": name, "arguments": args })).await.1;
        if res["isError"] == true { Err(res["content"][0]["text"].as_str().unwrap().to_string()) } else { Ok(()) }
    }
    async fn mark(state: &McpServerState, headers: &[(&str, &str)]) -> Result<(), String> {
        tool(state, headers, "add_marker", json!({ "frame": 5, "label": "m" })).await
    }
    fn markers(state: &McpServerState, id: &str) -> usize {
        state.store.load_project(id).unwrap().unwrap().timelines[0].markers.len()
    }
    fn draft_markers(id: &str) -> usize {
        edit_session::get(id).expect("有草稿").doc.timelines[0].markers.len()
    }
    fn open_in_ui(state: &McpServerState, id: &str) {
        *state.active_project_id.lock().unwrap() = Some(id.to_string());
    }

    /// 审查复现：A 的草稿审批进行中，另一个客户端选择 B、界面也切到 B → 本轮修改仍进 A 的草稿
    #[tokio::test]
    async fn a_turn_is_not_redirected_by_other_callers_or_the_ui() {
        let (s, a, b) = setup();
        let turn = s.begin_turn(&a, true);
        edit_session::begin(&s.store, &a, "manual", &turn.id).unwrap();
        let other = connect(&s).await;
        tool(&s, &[(SESSION_HEADER, &other)], "target_project", json!({ "projectId": b })).await.unwrap();
        open_in_ui(&s, &b);

        mark(&s, &[(TURN_HEADER, &turn.id)]).await.unwrap();
        assert_eq!((draft_markers(&a), markers(&s, &a), markers(&s, &b)), (1, 0, 0));
        // 另一个客户端照常改它自己选的 B，内置 Agent（直接用本轮状态）也只改 A
        mark(&s, &[(SESSION_HEADER, &other)]).await.unwrap();
        let res = crate::tools::handle_tool_call(&turn.state, "add_marker", &json!({ "frame": 9 }));
        assert_ne!(res["isError"], true);
        assert_eq!((draft_markers(&a), markers(&s, &a), markers(&s, &b)), (2, 0, 1));
        // 本轮里切换目标只影响本轮自己
        tool(&s, &[(TURN_HEADER, &turn.id)], "create_project", json!({ "name": "C" })).await.unwrap();
        mark(&s, &[(SESSION_HEADER, &other)]).await.unwrap();
        assert_eq!(markers(&s, &b), 2);
        assert_eq!(s.active_project_id.lock().unwrap().as_deref(), Some(b.as_str()), "界面打开的工程不被 AI 改变");
        edit_session::discard(&a);
    }

    #[tokio::test]
    async fn a_finished_turn_can_no_longer_edit() {
        let (s, a, _) = setup();
        let turn = s.begin_turn(&a, true);
        let id = turn.id.clone();
        mark(&s, &[(TURN_HEADER, &id)]).await.unwrap();
        drop(turn);
        assert!(mark(&s, &[(TURN_HEADER, &id)]).await.unwrap_err().contains("已结束"));
        assert_eq!(markers(&s, &a), 1);
    }

    #[tokio::test]
    async fn external_sessions_never_silently_follow_the_ui_to_another_project() {
        let (s, a, b) = setup();
        let sid = connect(&s).await;
        let h = [(SESSION_HEADER, sid.as_str())];
        mark(&s, &h).await.unwrap();
        open_in_ui(&s, &b);
        assert!(mark(&s, &h).await.unwrap_err().contains("target_project"));
        assert_eq!((markers(&s, &a), markers(&s, &b)), (1, 0));
        // 明确选择后继续，之后不再受界面切换影响
        tool(&s, &h, "target_project", json!({ "projectId": a })).await.unwrap();
        mark(&s, &h).await.unwrap();
        assert_eq!((markers(&s, &a), markers(&s, &b)), (2, 0));
        // OpenCut 重启过（不认识的会话）：同样要求先确认
        assert!(mark(&s, &[(SESSION_HEADER, "stale")]).await.unwrap_err().contains("重新启动"));
        // 不带会话的简单客户端：选择的目标保持有效
        tool(&s, &[], "target_project", json!({ "projectId": a })).await.unwrap();
        mark(&s, &[]).await.unwrap();
        assert_eq!((markers(&s, &a), markers(&s, &b)), (3, 0));
    }

    #[tokio::test]
    async fn drafts_belong_to_the_caller_that_opened_them() {
        let (s, a, _) = setup();
        let turn = s.begin_turn(&a, true);
        edit_session::begin(&s.store, &a, "manual", &turn.id).unwrap();
        mark(&s, &[(TURN_HEADER, &turn.id)]).await.unwrap();
        let sid = connect(&s).await;
        let h = [(SESSION_HEADER, sid.as_str())];
        assert!(mark(&s, &h).await.unwrap_err().contains("草稿"));
        for name in ["begin_edit_session", "commit_edit_session", "discard_edit_session", "review_edit_session"] {
            assert!(tool(&s, &h, name, json!({})).await.is_err(), "{name}");
        }
        let ui = crate::tools::handle_tool_call(&s.for_project(&a), "add_marker", &json!({ "frame": 1 }));
        assert_eq!(ui["isError"], true, "界面工具也不能混进待审批草稿");
        assert_eq!((draft_markers(&a), markers(&s, &a)), (1, 0));
        // 下一轮接手未处理的草稿
        drop(turn);
        let next = s.begin_turn(&a, true);
        edit_session::adopt(&a, &next.id).unwrap();
        mark(&s, &[(TURN_HEADER, &next.id)]).await.unwrap();
        assert_eq!(draft_markers(&a), 2);
        edit_session::discard(&a);
    }

    /// 用户批准当前看到的草稿
    fn approve(state: &McpServerState, id: &str) -> Result<(), String> {
        let seen = edit_session::view(&state.store, id).expect("有草稿")["draftRevision"].as_u64().unwrap();
        edit_session::commit(&state.store, id, seen).map(|_| ())
    }

    /// 上一轮留下「可自行提交」的草稿，需要确认的一轮接手后不能自己提交；外部客户端的草稿不能接手
    #[tokio::test]
    async fn a_turn_under_approval_cannot_commit_an_adopted_draft() {
        let (s, a, b) = setup();
        let first = s.begin_turn(&a, true);
        let h = [(TURN_HEADER, first.id.as_str())];
        tool(&s, &h, "begin_edit_session", json!({ "mode": "auto" })).await.unwrap();
        mark(&s, &h).await.unwrap();
        // 上一轮还在运行时不能抢它的草稿
        let early = s.begin_turn(&a, true);
        assert!(edit_session::adopt(&a, &early.id).is_err());
        drop((first, early));

        edit_session::set_approval_mode(&s.store, "manual").unwrap();
        let next = s.begin_turn(&a, true);
        let h = [(TURN_HEADER, next.id.as_str())];
        edit_session::adopt(&a, &next.id).unwrap();
        mark(&s, &h).await.unwrap();
        assert!(tool(&s, &h, "commit_edit_session", json!({})).await.unwrap_err().contains("确认"));
        assert_eq!((draft_markers(&a), markers(&s, &a)), (2, 0));
        approve(&s, &a).unwrap();
        assert_eq!(markers(&s, &a), 2);

        // 外部客户端自己开的草稿：下一轮不接手，也不改动它
        let sid = connect(&s).await;
        let ext = [(SESSION_HEADER, sid.as_str())];
        tool(&s, &ext, "target_project", json!({ "projectId": b })).await.unwrap();
        tool(&s, &ext, "begin_edit_session", json!({ "mode": "auto" })).await.unwrap();
        mark(&s, &ext).await.unwrap();
        assert!(edit_session::adopt(&b, &next.id).unwrap_err().contains("应用"));
        tool(&s, &ext, "commit_edit_session", json!({})).await.unwrap();
        assert_eq!(markers(&s, &b), 1);
    }

    /// 点「停止」或本轮结束后，执行到一半的工具不能写入（不论是否需要审批、是否带凭证）
    #[tokio::test]
    async fn work_in_flight_is_not_written_after_stop() {
        for (approval, tagged, stop) in [(false, true, true), (true, true, true), (false, true, false), (true, true, false), (false, false, true), (true, false, true), (false, false, false), (true, false, false)] {
            let case = format!("审批 {approval}，凭证 {tagged}，停止 {stop}");
            let (s, a, _) = setup();
            edit_session::set_approval_mode(&s.store, if approval { "manual" } else { "auto" }).unwrap();
            let turn = s.begin_turn(&a, tagged);
            let sid = connect(&s).await;
            let turn_id = turn.id.clone();
            let h = if tagged { [(TURN_HEADER, turn_id.as_str())] } else { [(SESSION_HEADER, sid.as_str())] };
            mark(&s, &h).await.unwrap();
            // 工具已读到工程、正准备写入
            let caller = if tagged {
                turn.state.clone()
            } else {
                let mut headers = HeaderMap::new();
                headers.insert(SESSION_HEADER, sid.parse().unwrap());
                s.for_request(&headers, false).unwrap().0
            };
            let mut doc = edit_session::get(&a).map(|d| d.doc).unwrap_or_else(|| s.store.load_project(&a).unwrap().unwrap());
            let (rev, before) = (doc.revision, markers(&s, &a));
            doc.timelines[0].markers.clear();
            let kept = if stop {
                s.cancel_turns();
                Some(turn)
            } else {
                drop(turn);
                None
            };
            let late = edit_session::write(&s.store, &caller.caller.owner(), doc, rev, "late");
            assert!(late.unwrap_err().contains("停止"), "{case}");
            assert!(mark(&s, &h).await.is_err(), "{case}：之后的调用也不执行");
            assert_eq!(markers(&s, &a), before, "{case}");
            if approval {
                assert_eq!(draft_markers(&a), 1, "{case}：停止前的草稿留给用户处理");
            }
            drop(kept);
            edit_session::discard(&a);
            // 没有凭证的客户端重新选过工程后按独立客户端继续；停止不影响新的一轮
            if !tagged {
                tool(&s, &h, "target_project", json!({ "projectId": a })).await.unwrap();
                mark(&s, &h).await.unwrap();
                assert_eq!(markers(&s, &a), before + 1, "{case}");
            }
            let next = s.begin_turn(&a, true);
            mark(&s, &[(TURN_HEADER, &next.id)]).await.unwrap();
            edit_session::discard(&a);
        }
    }

    /// 用户看过之后 AI 又改了：不应用没看过的内容
    #[tokio::test]
    async fn approval_only_applies_the_version_the_user_saw() {
        let (s, a, _) = setup();
        edit_session::set_approval_mode(&s.store, "manual").unwrap();
        let turn = s.begin_turn(&a, true);
        let h = [(TURN_HEADER, turn.id.as_str())];
        mark(&s, &h).await.unwrap();
        let seen = edit_session::view(&s.store, &a).unwrap()["draftRevision"].as_u64().unwrap();
        mark(&s, &h).await.unwrap();
        assert!(edit_session::commit(&s.store, &a, seen).unwrap_err().contains("重新确认"));
        assert_eq!((draft_markers(&a), markers(&s, &a)), (2, 0));
        // 放弃后重开的草稿也不会与看过的版本撞号
        edit_session::discard(&a);
        mark(&s, &h).await.unwrap();
        assert!(edit_session::commit(&s.store, &a, seen).is_err());
        approve(&s, &a).unwrap();
        assert_eq!(markers(&s, &a), 1);
    }

    fn undo(state: &McpServerState) -> bool {
        crate::tools::handle_tool_call(state, "undo_edit", &json!({}))["isError"] != true
    }

    /// 手动审批：草稿没了、换了工程、自己开关草稿，都不能变成直接落盘
    #[tokio::test]
    async fn approval_covers_the_whole_turn() {
        let (s, a, b) = setup();
        edit_session::set_approval_mode(&s.store, "manual").unwrap();
        let turn = s.begin_turn(&a, true);
        edit_session::begin(&s.store, &a, "manual", &turn.id).unwrap();
        let h = [(TURN_HEADER, turn.id.as_str())];
        mark(&s, &h).await.unwrap();
        // 用户中途批准：已看过的落盘，之后的进新草稿（撤销也一样）
        approve(&s, &a).unwrap();
        assert!(undo(&turn.state));
        assert_eq!((draft_markers(&a), markers(&s, &a)), (0, 1));
        mark(&s, &h).await.unwrap();
        // AI 自己丢掉草稿、再开一份「可自行提交」的：仍然要用户确认
        tool(&s, &h, "discard_edit_session", json!({})).await.unwrap();
        tool(&s, &h, "begin_edit_session", json!({ "mode": "auto" })).await.unwrap();
        mark(&s, &h).await.unwrap();
        assert!(tool(&s, &h, "commit_edit_session", json!({})).await.is_err());
        assert_eq!((draft_markers(&a), markers(&s, &a)), (2, 1));
        // 用户放弃：这个工程不再接受本轮的修改，也不能重开草稿
        assert!(edit_session::reject(&a));
        assert!(mark(&s, &h).await.unwrap_err().contains("放弃"));
        assert!(!undo(&turn.state));
        assert!(tool(&s, &h, "begin_edit_session", json!({})).await.is_err());
        assert_eq!(markers(&s, &a), 1);
        // 换到别的工程、新建工程：同样只进草稿
        tool(&s, &h, "target_project", json!({ "projectId": b })).await.unwrap();
        mark(&s, &h).await.unwrap();
        tool(&s, &h, "create_project", json!({ "name": "C" })).await.unwrap();
        mark(&s, &h).await.unwrap();
        let c = s.store.list_projects().unwrap().into_iter().find(|p| p.name == "C").unwrap().id;
        assert_eq!((markers(&s, &b), draft_markers(&b), markers(&s, &c), draft_markers(&c)), (0, 1, 0, 1));
        let mut pending = edit_session::settle(&s.store, &turn.id);
        pending.sort();
        let mut want = vec![b.clone(), c.clone()];
        want.sort();
        assert_eq!(pending, want);
        assert!(edit_session::was_rejected(&a, &turn.id));
        drop(turn);
        // 下一轮重新开始
        let next = s.begin_turn(&a, true);
        mark(&s, &[(TURN_HEADER, &next.id)]).await.unwrap();
        assert_eq!((draft_markers(&a), markers(&s, &a)), (2, 1));
        for id in [&a, &b, &c] {
            edit_session::discard(id);
        }
    }

    #[tokio::test]
    async fn approval_follows_an_untagged_turn_to_other_projects_and_ends_with_it() {
        let (s, a, b) = setup();
        edit_session::set_approval_mode(&s.store, "manual").unwrap();
        let turn = s.begin_turn(&a, false);
        let sid = connect(&s).await;
        let h = [(SESSION_HEADER, sid.as_str())];
        mark(&s, &h).await.unwrap();
        tool(&s, &h, "target_project", json!({ "projectId": b })).await.unwrap();
        mark(&s, &h).await.unwrap();
        assert_eq!((draft_markers(&a), draft_markers(&b), markers(&s, &a), markers(&s, &b)), (1, 1, 0, 0));
        // 只改了画布也算有改动，不会被当成空草稿丢掉
        edit_session::discard(&a);
        tool(&s, &h, "target_project", json!({ "projectId": a })).await.unwrap();
        tool(&s, &h, "reframe_timeline", json!({ "aspect": "9:16", "inPlace": true })).await.unwrap();
        assert!(edit_session::settle(&s.store, &turn.id).contains(&a));
        // 本轮结束后没退干净的进程不能接着改
        drop(turn);
        for id in [&a, &b] {
            edit_session::discard(id);
        }
        assert!(mark(&s, &h).await.unwrap_err().contains("已结束"));
        assert_eq!((markers(&s, &a), markers(&s, &b)), (0, 0));
    }

    /// 外部客户端自己开的草稿被用户放弃后，不会悄悄变成直接修改
    #[tokio::test]
    async fn an_external_client_must_reopen_a_rejected_draft() {
        let (s, a, _) = setup();
        let sid = connect(&s).await;
        let h = [(SESSION_HEADER, sid.as_str())];
        tool(&s, &h, "begin_edit_session", json!({})).await.unwrap();
        mark(&s, &h).await.unwrap();
        edit_session::reject(&a);
        assert!(mark(&s, &h).await.unwrap_err().contains("begin_edit_session"));
        tool(&s, &h, "begin_edit_session", json!({})).await.unwrap();
        mark(&s, &h).await.unwrap();
        assert_eq!((draft_markers(&a), markers(&s, &a)), (1, 0));
        edit_session::discard(&a);
    }

    /// Antigravity 不能带凭证：本轮期间新建的会话归本轮；以前的会话先确认目标再继续
    #[tokio::test]
    async fn untagged_turns_bind_new_sessions_and_recheck_old_ones() {
        let (s, a, b) = setup();
        let old = connect(&s).await;
        let h_old = [(SESSION_HEADER, old.as_str())];
        tool(&s, &h_old, "target_project", json!({ "projectId": b })).await.unwrap();
        let turn = s.begin_turn(&a, false);
        edit_session::begin(&s.store, &a, "manual", &turn.id).unwrap();
        let new = connect(&s).await;
        mark(&s, &[(SESSION_HEADER, &new)]).await.unwrap();
        assert!(mark(&s, &h_old).await.unwrap_err().contains("target_project"));
        tool(&s, &h_old, "target_project", json!({ "projectId": a })).await.unwrap();
        mark(&s, &h_old).await.unwrap();
        assert_eq!((draft_markers(&a), markers(&s, &a), markers(&s, &b)), (2, 0, 0));
        edit_session::discard(&a);
    }
}
