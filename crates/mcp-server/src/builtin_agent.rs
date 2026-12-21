//! 内置 Agent：OpenCut 直接用用户的 API Key 调用大模型，在本进程内执行剪辑工具（与 MCP 工具同一套实现）。
//!
//! - Anthropic：Messages API（`POST /v1/messages`）+ 工具调用；固定的规则与工具清单每轮不变以命中提示缓存；
//!   每轮把模型返回的完整 `content`（含 thinking 块）原样追加到历史（只追加不改写）；
//!   默认开启服务端 `fallbacks: "default"`（安全分类拒答时由服务端换推荐模型重试）。
//! - OpenAI 兼容：`POST {base}/chat/completions` + function calling（DeepSeek / Kimi / 通义 / OpenRouter 等）。
//!
//! HTTP 通过 `curl` 子进程发出（与云端 ASR 一致，走系统代理）；API Key 只写入 0600 临时请求头文件，不出现在命令行。
//! API Key 存在 macOS 钥匙串（`security` 命令），其余设置存 SQLite KV。

use crate::agent_bridge::{agent_turn_context, ExternalAgentTurnRequest, ExternalAgentTurnResponse, AGENT_RULES};
use crate::tools::{handle_tool_call, tool_definitions};
use crate::McpServerState;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const SETTINGS_KEY: &str = "builtin_agent:settings:v1";
const KEYCHAIN_SERVICE_PREFIX: &str = "opencut-llm";
const DEFAULT_MAX_STEPS: u32 = 40;

/// 全局取消标记：`cancel_running_agent` 置位，每一步之间检查
static CANCEL: AtomicBool = AtomicBool::new(false);

pub fn request_cancel() {
    CANCEL.store(true, Ordering::SeqCst);
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinAgentSettings {
    /// anthropic | openai
    pub provider: String,
    pub model: String,
    /// OpenAI 兼容接口地址，如 https://api.deepseek.com/v1；Anthropic 留空使用官方地址
    #[serde(default)]
    pub base_url: String,
    /// Anthropic effort：low | medium | high | xhigh | max
    #[serde(default = "default_effort")]
    pub effort: String,
    /// OpenAI 兼容模型是否支持看图（不支持时截图只回传文字说明）
    #[serde(default)]
    pub vision: bool,
    #[serde(default = "default_max_steps")]
    pub max_steps: u32,
    /// Anthropic 服务端拒答回退（默认开启）
    #[serde(default = "default_true")]
    pub fallbacks: bool,
}

fn default_effort() -> String {
    "high".into()
}
fn default_max_steps() -> u32 {
    DEFAULT_MAX_STEPS
}
fn default_true() -> bool {
    true
}

impl Default for BuiltinAgentSettings {
    fn default() -> Self {
        Self {
            provider: "anthropic".into(),
            model: "claude-opus-5-5".into(),
            base_url: String::new(),
            effort: default_effort(),
            vision: false,
            max_steps: DEFAULT_MAX_STEPS,
            fallbacks: true,
        }
    }
}

/// 设置页展示用：不含 API Key 本身，只告诉前端是否已保存
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinAgentSettingsView {
    #[serde(flatten)]
    pub settings: BuiltinAgentSettings,
    pub has_api_key: bool,
}

pub fn load_settings(state: &McpServerState) -> BuiltinAgentSettings {
    state
        .store
        .get_kv(SETTINGS_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn settings_view(state: &McpServerState) -> BuiltinAgentSettingsView {
    let settings = load_settings(state);
    let has_api_key = read_api_key(&settings.provider).is_some();
    BuiltinAgentSettingsView { settings, has_api_key }
}

/// 保存设置；`api_key` 为 Some 时写入钥匙串（空字符串表示删除）
pub fn save_settings(state: &McpServerState, settings: &BuiltinAgentSettings, api_key: Option<&str>) -> Result<(), String> {
    if !matches!(settings.provider.as_str(), "anthropic" | "openai") {
        return Err(format!("不支持的服务商: {}", settings.provider));
    }
    if settings.provider == "openai" && settings.base_url.trim().is_empty() {
        return Err("OpenAI 兼容接口需要填写接口地址（如 https://api.deepseek.com/v1）".into());
    }
    if settings.model.trim().is_empty() {
        return Err("请填写模型名".into());
    }
    let raw = serde_json::to_string(settings).map_err(|e| e.to_string())?;
    state.store.set_kv(SETTINGS_KEY, &raw).map_err(|e| e.to_string())?;
    if let Some(key) = api_key {
        write_api_key(&settings.provider, key.trim())?;
    }
    Ok(())
}

fn keychain_service(provider: &str) -> String {
    format!("{KEYCHAIN_SERVICE_PREFIX}-{provider}")
}

/// 从 macOS 钥匙串读取 API Key（其他平台回退到环境变量）
pub fn read_api_key(provider: &str) -> Option<String> {
    if cfg!(target_os = "macos") {
        let out = std::process::Command::new("security")
            .args(["find-generic-password", "-a", "opencut", "-s", &keychain_service(provider), "-w"])
            .output()
            .ok()?;
        if out.status.success() {
            let key = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !key.is_empty() {
                return Some(key);
            }
        }
    }
    let env = if provider == "anthropic" { "ANTHROPIC_API_KEY" } else { "OPENAI_API_KEY" };
    std::env::var(env).ok().filter(|k| !k.trim().is_empty())
}

fn write_api_key(provider: &str, key: &str) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err("当前平台暂不支持安全保存 API Key，请改用环境变量 ANTHROPIC_API_KEY / OPENAI_API_KEY".into());
    }
    let service = keychain_service(provider);
    if key.is_empty() {
        let _ = std::process::Command::new("security")
            .args(["delete-generic-password", "-a", "opencut", "-s", &service])
            .output();
        return Ok(());
    }
    // -U 覆盖已有条目；-w 放在最后从参数读取（security 不支持从 stdin 读密码，进程存活时间极短）
    let out = std::process::Command::new("security")
        .args(["add-generic-password", "-U", "-a", "opencut", "-s", &service, "-l", "OpenCut AI API Key", "-w", key])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("写入钥匙串失败: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

/// 用 curl 发 JSON POST；请求头（含 API Key）写入 0600 临时文件，运行中的 curl 进程号登记以便取消
fn post_json(
    url: &str,
    headers: &[(String, String)],
    body: &Value,
    running_pid: &Arc<Mutex<Option<u32>>>,
) -> Result<Value, String> {
    use std::io::Write;
    let dir = std::env::temp_dir();
    let header_path = dir.join(format!("opencut-llm-{}.headers", uuid::Uuid::new_v4().simple()));
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&header_path).map_err(|e| e.to_string())?;
        for (k, v) in headers {
            writeln!(f, "{k}: {v}").map_err(|e| e.to_string())?;
        }
    }
    let mut child = std::process::Command::new("curl")
        .args(["-sS", "--max-time", "600", "-X", "POST", url, "-H"])
        .arg(format!("@{}", header_path.display()))
        .args(["--data-binary", "@-", "-w", "\n%{http_code}"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("无法启动 curl: {e}"))?;
    *running_pid.lock().expect("pid lock") = child.id().into();
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(body.to_string().as_bytes());
    }
    let out = child.wait_with_output();
    *running_pid.lock().expect("pid lock") = None;
    let _ = std::fs::remove_file(&header_path);
    if CANCEL.load(Ordering::SeqCst) {
        return Err("已停止".into());
    }
    let out = out.map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("请求失败: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (body_text, code) = text.rsplit_once('\n').unwrap_or((&text, "0"));
    let code: u16 = code.trim().parse().unwrap_or(0);
    let parsed: Value = serde_json::from_str(body_text).unwrap_or_else(|_| json!({ "raw": body_text }));
    if !(200..300).contains(&code) {
        let msg = parsed["error"]["message"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| body_text.chars().take(400).collect());
        return Err(format!("模型接口返回 HTTP {code}: {msg}"));
    }
    Ok(parsed)
}

/// 工具执行结果（MCP content 数组）→ (文本, [(mime, base64)], 是否出错)
fn split_tool_result(result: &Value) -> (String, Vec<(String, String)>, bool) {
    let mut text = String::new();
    let mut images = Vec::new();
    for block in result["content"].as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("image") => {
                if let (Some(mime), Some(data)) = (block["mimeType"].as_str(), block["data"].as_str()) {
                    images.push((mime.to_string(), data.to_string()));
                }
            }
            _ => {
                if let Some(t) = block["text"].as_str() {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(t);
                }
            }
        }
    }
    (text, images, result["isError"].as_bool().unwrap_or(false))
}

pub type ProgressFn = dyn Fn(&str) + Send + Sync;

fn system_prompt() -> String {
    format!(
        "你是 OpenCut 内置的 AI 剪辑助手，通过下方提供的剪辑工具直接操作用户的视频工程时间轴。\n\
         只使用提供的工具，不要编造工具结果；工具返回错误时根据错误信息调整后再试。\n{AGENT_RULES}"
    )
}

fn first_user_message(state: &McpServerState, req: &ExternalAgentTurnRequest) -> String {
    format!(
        "当前工程 projectId={}，播放头在第 {} 帧。\n{}",
        req.project_id,
        req.playhead_frame,
        agent_turn_context(state, req)
    )
}

/// 执行一轮内置 Agent 对话（多步工具调用直到模型结束）
pub fn run_builtin_agent_turn(
    state: &McpServerState,
    req: &ExternalAgentTurnRequest,
    running_pid: Arc<Mutex<Option<u32>>>,
    progress: &ProgressFn,
) -> Result<ExternalAgentTurnResponse, String> {
    CANCEL.store(false, Ordering::SeqCst);
    *state.active_project_id.lock().expect("active lock") = Some(req.project_id.clone());
    // 新一轮对话：改动记录从零开始（改完看图验收只看本轮改动）
    crate::inspect::clear_changes(&req.project_id);
    let mut settings = load_settings(state);
    if !req.model.trim().is_empty() && req.model != "builtin" {
        settings.model = req.model.clone();
    }
    if !req.effort.trim().is_empty() {
        settings.effort = req.effort.to_ascii_lowercase();
    }
    let api_key = read_api_key(&settings.provider)
        .ok_or_else(|| "尚未设置 API Key：请在 AI 面板的「内置 Agent 设置」中填写".to_string())?;
    let reply = match settings.provider.as_str() {
        "anthropic" => run_anthropic(state, req, &settings, &api_key, &running_pid, progress)?,
        _ => run_openai(state, req, &settings, &api_key, &running_pid, progress)?,
    };
    Ok(ExternalAgentTurnResponse {
        agent_id: "builtin".into(),
        model: settings.model,
        reply,
        auto_connected: true,
    })
}

fn check_cancel() -> Result<(), String> {
    if CANCEL.load(Ordering::SeqCst) {
        Err("已停止".into())
    } else {
        Ok(())
    }
}

fn run_tool(state: &McpServerState, name: &str, input: &Value, progress: &ProgressFn) -> Value {
    progress(&format!("调用工具 {name}"));
    handle_tool_call(state, name, input)
}

fn run_anthropic(
    state: &McpServerState,
    req: &ExternalAgentTurnRequest,
    settings: &BuiltinAgentSettings,
    api_key: &str,
    running_pid: &Arc<Mutex<Option<u32>>>,
    progress: &ProgressFn,
) -> Result<String, String> {
    let base = if settings.base_url.trim().is_empty() {
        "https://api.anthropic.com".to_string()
    } else {
        settings.base_url.trim_end_matches('/').to_string()
    };
    let url = format!("{base}/v1/messages");
    let mut headers = vec![
        ("content-type".to_string(), "application/json".to_string()),
        ("x-api-key".to_string(), api_key.to_string()),
        ("anthropic-version".to_string(), "2023-06-01".to_string()),
    ];
    if settings.fallbacks {
        headers.push(("anthropic-beta".to_string(), "server-side-fallback-2026-07-01".to_string()));
    }
    // 工具清单顺序固定、内容不变 → 与 system 一起构成可缓存前缀
    let tools: Vec<Value> = tool_definitions()
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| json!({ "name": t["name"], "description": t["description"], "input_schema": t["inputSchema"] }))
        .collect();
    let mut messages: Vec<Value> = vec![json!({ "role": "user", "content": first_user_message(state, req) })];
    let mut final_text = String::new();

    for step in 0..settings.max_steps.max(1) {
        check_cancel()?;
        progress(if step == 0 { "思考中…" } else { "继续处理…" });
        let mut body = json!({
            "model": settings.model,
            "max_tokens": 16000,
            "system": system_prompt(),
            "tools": tools,
            "messages": messages,
            "cache_control": { "type": "ephemeral" },
            "output_config": { "effort": settings.effort },
        });
        if settings.fallbacks {
            body["fallbacks"] = json!("default");
        }
        let resp = post_json(&url, &headers, &body, running_pid)?;
        let content = resp["content"].clone();
        let stop = resp["stop_reason"].as_str().unwrap_or("");
        // 原样追加完整 content（含 thinking / fallback 块），历史只追加不改写
        messages.push(json!({ "role": "assistant", "content": content }));
        let text: String = content
            .as_array()
            .into_iter()
            .flatten()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if !text.trim().is_empty() {
            final_text = text.clone();
        }
        match stop {
            "tool_use" => {
                // 调工具前的说明（如「先读取逐字稿」）实时显示在 AI 面板
                crate::activity::emit_message(&text);
                let mut results = Vec::new();
                for block in content.as_array().into_iter().flatten().filter(|b| b["type"] == "tool_use") {
                    check_cancel()?;
                    let name = block["name"].as_str().unwrap_or("");
                    let result = run_tool(state, name, &block["input"], progress);
                    let (text, images, is_error) = split_tool_result(&result);
                    let mut parts = vec![json!({ "type": "text", "text": if text.is_empty() { "OK".to_string() } else { text } })];
                    for (mime, data) in images {
                        parts.push(json!({ "type": "image", "source": { "type": "base64", "media_type": mime, "data": data } }));
                    }
                    results.push(json!({
                        "type": "tool_result",
                        "tool_use_id": block["id"],
                        "content": parts,
                        "is_error": is_error,
                    }));
                }
                // 同一轮的全部工具结果放在一条 user 消息里
                messages.push(json!({ "role": "user", "content": results }));
            }
            // 服务端暂停：原样继续请求
            "pause_turn" => continue,
            "refusal" => {
                let why = resp["stop_details"]["explanation"].as_str().unwrap_or("");
                return Err(format!("模型拒绝了这次请求{}", if why.is_empty() { String::new() } else { format!("：{why}") }));
            }
            "max_tokens" => {
                messages.push(json!({ "role": "user", "content": "请继续，并在完成后用简洁中文汇报结果。" }));
            }
            _ => return Ok(final_text),
        }
    }
    Ok(if final_text.is_empty() {
        format!("已达到单轮最多 {} 步的上限，请查看时间轴改动后继续下达指令。", settings.max_steps)
    } else {
        final_text
    })
}

fn run_openai(
    state: &McpServerState,
    req: &ExternalAgentTurnRequest,
    settings: &BuiltinAgentSettings,
    api_key: &str,
    running_pid: &Arc<Mutex<Option<u32>>>,
    progress: &ProgressFn,
) -> Result<String, String> {
    let url = format!("{}/chat/completions", settings.base_url.trim_end_matches('/'));
    let headers = vec![
        ("content-type".to_string(), "application/json".to_string()),
        ("authorization".to_string(), format!("Bearer {api_key}")),
    ];
    let tools: Vec<Value> = tool_definitions()
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| json!({ "type": "function", "function": { "name": t["name"], "description": t["description"], "parameters": t["inputSchema"] } }))
        .collect();
    let mut messages: Vec<Value> = vec![
        json!({ "role": "system", "content": system_prompt() }),
        json!({ "role": "user", "content": first_user_message(state, req) }),
    ];
    let mut final_text = String::new();

    for step in 0..settings.max_steps.max(1) {
        check_cancel()?;
        progress(if step == 0 { "思考中…" } else { "继续处理…" });
        let body = json!({ "model": settings.model, "messages": messages, "tools": tools, "tool_choice": "auto" });
        let resp = post_json(&url, &headers, &body, running_pid)?;
        let msg = resp["choices"][0]["message"].clone();
        if msg.is_null() {
            return Err(format!("模型接口返回格式异常: {}", resp.to_string().chars().take(300).collect::<String>()));
        }
        if let Some(t) = msg["content"].as_str().filter(|t| !t.trim().is_empty()) {
            final_text = t.to_string();
        }
        let calls = msg["tool_calls"].as_array().cloned().unwrap_or_default();
        if !calls.is_empty() {
            crate::activity::emit_message(msg["content"].as_str().unwrap_or(""));
        }
        messages.push(msg);
        if calls.is_empty() {
            return Ok(final_text);
        }
        let mut pending_images: Vec<Value> = Vec::new();
        for call in calls {
            check_cancel()?;
            let name = call["function"]["name"].as_str().unwrap_or("");
            let input: Value = call["function"]["arguments"]
                .as_str()
                .and_then(|a| serde_json::from_str(a).ok())
                .unwrap_or_else(|| json!({}));
            let result = run_tool(state, name, &input, progress);
            let (text, images, is_error) = split_tool_result(&result);
            let mut content = if is_error { format!("[工具出错] {text}") } else if text.is_empty() { "OK".into() } else { text };
            if !images.is_empty() {
                if settings.vision {
                    content.push_str(&format!("\n（{} 张画面截图附在下一条消息中）", images.len()));
                    for (mime, data) in images {
                        pending_images.push(json!({ "type": "image_url", "image_url": { "url": format!("data:{mime};base64,{data}") } }));
                    }
                } else {
                    content.push_str(&format!("\n（已渲染 {} 张画面截图，但当前模型未开启看图，无法查看）", images.len()));
                }
            }
            messages.push(json!({ "role": "tool", "tool_call_id": call["id"], "content": content }));
        }
        // tool 消息只能是文本：截图作为随后的一条 user 消息附上
        if !pending_images.is_empty() {
            let mut parts = vec![json!({ "type": "text", "text": "以上工具渲染的画面截图：" })];
            parts.extend(pending_images);
            messages.push(json!({ "role": "user", "content": parts }));
        }
    }
    Ok(if final_text.is_empty() {
        format!("已达到单轮最多 {} 步的上限，请查看时间轴改动后继续下达指令。", settings.max_steps)
    } else {
        final_text
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_mcp_tool_result_into_text_and_images() {
        let r = json!({ "content": [
            { "type": "text", "text": "第一段" },
            { "type": "image", "mimeType": "image/png", "data": "AAAA" },
            { "type": "text", "text": "第二段" }
        ]});
        let (text, images, err) = split_tool_result(&r);
        assert_eq!(text, "第一段\n第二段");
        assert_eq!(images, vec![("image/png".to_string(), "AAAA".to_string())]);
        assert!(!err);
        assert!(split_tool_result(&json!({ "isError": true, "content": [] })).2);
    }

    #[test]
    fn settings_validation_and_defaults() {
        let d = BuiltinAgentSettings::default();
        assert_eq!((d.provider.as_str(), d.model.as_str(), d.effort.as_str()), ("anthropic", "claude-opus-5-5", "high"));
        assert!(d.fallbacks);
        let parsed: BuiltinAgentSettings = serde_json::from_str(r#"{"provider":"openai","model":"deepseek-chat","baseUrl":"https://api.deepseek.com/v1"}"#).unwrap();
        assert_eq!(parsed.max_steps, DEFAULT_MAX_STEPS);
        assert!(!parsed.vision);
    }

    #[test]
    fn tool_definitions_convert_for_both_providers() {
        let defs = tool_definitions();
        let first = &defs.as_array().unwrap()[0];
        assert!(first["name"].is_string() && first["inputSchema"]["type"] == "object");
        assert!(system_prompt().contains("核心 AI 剪辑规范"));
    }

    /// 本地模拟模型接口：按顺序回放预设响应，记录收到的请求体与请求头
    fn mock_server(responses: Vec<Value>) -> (String, Arc<Mutex<Vec<(String, Value)>>>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = Arc::clone(&seen);
        std::thread::spawn(move || {
            for resp in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                    head.push_str(&line);
                }
                let mut body = vec![0u8; len];
                reader.read_exact(&mut body).unwrap();
                seen2.lock().unwrap().push((head, serde_json::from_slice(&body).unwrap()));
                let out = resp.to_string();
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", out.len(), out).unwrap();
            }
        });
        (addr, seen)
    }

    fn test_state() -> (McpServerState, String) {
        let store = Arc::new(opencut_storage::ProjectStore::open_in_memory().unwrap());
        let doc = store.create_project("内置 Agent 测试").unwrap();
        let (tx, _rx) = tokio::sync::broadcast::channel(4);
        let state = McpServerState {
            store,
            compositor: Arc::new(Mutex::new(None)),
            token: "t".into(),
            skills_dir: std::env::temp_dir(),
            bound_port: Arc::new(Mutex::new(0)),
            active_project_id: Arc::new(Mutex::new(None)),
            pinned_project_id: Arc::new(std::sync::Mutex::new(None)),
            change_tx: tx,
        };
        (state, doc.id)
    }

    fn turn(project_id: &str) -> ExternalAgentTurnRequest {
        ExternalAgentTurnRequest {
            agent_id: "builtin".into(),
            model: "builtin".into(),
            effort: String::new(),
            prompt: "检查一下时间轴".into(),
            project_id: project_id.into(),
            playhead_frame: 0,
            skill_content: None,
        }
    }

    #[test]
    fn anthropic_loop_runs_tools_and_keeps_append_only_history() {
        // SAFETY: 测试内设置环境变量作为 API Key 兜底（钥匙串中若已有条目则使用钥匙串，模拟服务器不校验）
        unsafe { std::env::set_var("ANTHROPIC_API_KEY", "test-key") };
        let (state, pid) = test_state();
        let (url, seen) = mock_server(vec![
            json!({ "content": [
                { "type": "thinking", "thinking": "", "signature": "sig" },
                { "type": "text", "text": "先自查。" },
                { "type": "tool_use", "id": "toolu_1", "name": "validate_timeline", "input": {} }
            ], "stop_reason": "tool_use" }),
            json!({ "content": [{ "type": "text", "text": "时间轴没有问题。" }], "stop_reason": "end_turn" }),
        ]);
        let settings = BuiltinAgentSettings { base_url: url, ..Default::default() };
        save_settings(&state, &settings, None).unwrap();
        let steps = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&steps);
        let res = run_builtin_agent_turn(&state, &turn(&pid), Arc::new(Mutex::new(None)), &move |s: &str| sink.lock().unwrap().push(s.to_string())).unwrap();
        assert_eq!(res.reply, "时间轴没有问题。");
        assert!(steps.lock().unwrap().iter().any(|s| s.contains("validate_timeline")));

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        let (head, first) = &seen[0];
        assert!(head.to_ascii_lowercase().contains("anthropic-version: 2023-06-01"));
        assert!(head.contains("server-side-fallback-2026-07-01"));
        assert_eq!(first["model"], "claude-opus-5-5");
        assert_eq!(first["fallbacks"], "default");
        assert_eq!(first["cache_control"]["type"], "ephemeral");
        assert_eq!(first["output_config"]["effort"], "high");
        assert!(first["tools"].as_array().unwrap().iter().any(|t| t["name"] == "apply_script" && t["input_schema"]["type"] == "object"));
        // 两次请求的 system 与 tools 完全一致（可缓存前缀）
        let second = &seen[1].1;
        assert_eq!(first["system"], second["system"]);
        assert_eq!(first["tools"], second["tools"]);
        // 第二次请求：原样追加上一轮 assistant content（含 thinking 块）与 tool_result
        let msgs = second["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[1]["content"][0]["type"], "thinking");
        assert_eq!(msgs[2]["content"][0]["type"], "tool_result");
        assert_eq!(msgs[2]["content"][0]["tool_use_id"], "toolu_1");
    }

    #[test]
    fn openai_compatible_loop_runs_tool_calls() {
        unsafe { std::env::set_var("OPENAI_API_KEY", "test-key") };
        let (state, pid) = test_state();
        let (url, seen) = mock_server(vec![
            json!({ "choices": [{ "message": { "role": "assistant", "content": null, "tool_calls": [
                { "id": "call_1", "type": "function", "function": { "name": "read_timeline", "arguments": "{}" } }
            ]}}]}),
            json!({ "choices": [{ "message": { "role": "assistant", "content": "读完了。" } }] }),
        ]);
        let settings = BuiltinAgentSettings { provider: "openai".into(), model: "deepseek-chat".into(), base_url: url, ..Default::default() };
        save_settings(&state, &settings, None).unwrap();
        let res = run_builtin_agent_turn(&state, &turn(&pid), Arc::new(Mutex::new(None)), &|_: &str| {}).unwrap();
        assert_eq!(res.reply, "读完了。");
        let seen = seen.lock().unwrap();
        assert!(seen[0].0.to_ascii_lowercase().contains("authorization: bearer"));
        let msgs = seen[1].1["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs.last().unwrap()["role"], "tool");
        assert_eq!(msgs.last().unwrap()["tool_call_id"], "call_1");
        assert_eq!(seen[0].1["tools"][0]["type"], "function");
    }
}
