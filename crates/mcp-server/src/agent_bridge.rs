//! 外部 Agent CLI 自动探测、MCP 配置自动注入（自动链接）与统一回合调度
//!
//! 支持本机已安装的 Antigravity (`agy`)、Codex (`codex`)、Claude Code (`claude`)
//! 以及内置 OpenAI 兼容 API 与本地离线快速意图引擎。

use crate::McpServerState;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentModelOption {
    pub id: String,
    pub label: String,
    pub is_new: bool,
    #[serde(default)]
    pub default_effort: String,
    #[serde(default)]
    pub efforts: Vec<String>,
    /// 当同一模型族按强度拆分不同 CLI slug（如 agy 的 `gemini-4-neon-high`）时记录精确映射
    #[serde(default)]
    pub effort_slugs: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProviderInfo {
    pub id: String,
    pub name: String,
    pub detected: bool,
    pub binary_path: Option<String>,
    pub mcp_connected: bool,
    pub default_model: String,
    pub default_effort: String,
    pub models: Vec<AgentModelOption>,
    pub efforts: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoConnectResult {
    pub agent_id: String,
    pub connected: bool,
    pub config_path: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalAgentTurnRequest {
    pub agent_id: String,
    pub model: String,
    pub effort: String,
    pub prompt: String,
    pub project_id: String,
    pub playhead_frame: i64,
    #[serde(default)]
    pub skill_content: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalAgentTurnResponse {
    pub agent_id: String,
    pub model: String,
    pub reply: String,
    pub auto_connected: bool,
}

fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// 扫描 PATH 与 macOS/Linux 常见用户级安装目录（解决 GUI App 缺失 nvm/homebrew/local PATH 的问题）
pub fn resolve_cli_binary(bin_name: &str) -> Option<PathBuf> {
    let mut search_dirs = opencut_pal::process::path_dirs();
    let home = home_dir();
    // npm / pnpm 在 Windows 上的全局安装目录
    search_dirs.extend(dirs::config_dir().filter(|_| cfg!(windows)).map(|d| d.join("npm")));
    search_dirs.extend(dirs::data_local_dir().filter(|_| cfg!(windows)).map(|d| d.join("pnpm")));
    search_dirs.extend([
        home.join(".local/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        home.join(".bun/bin"),
        home.join(".npm-global/bin"),
        home.join(".cargo/bin"),
    ]);

    // 扫描 nvm 管理的 node/bin 目录（倒序优先最新版本）
    for nvm_root in [
        home.join(".local/share/nvm"),
        home.join(".nvm/versions/node"),
    ] {
        if let Ok(rd) = std::fs::read_dir(&nvm_root) {
            let mut versions: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path().join("bin"))
                .filter(|p| p.is_dir())
                .collect();
            versions.sort();
            versions.reverse();
            search_dirs.extend(versions);
        }
    }

    opencut_pal::process::find_executable(bin_name, search_dirs)
}

/// 构造包含二进制所在目录与常见工具链路径的子进程 PATH，避免 `#!/usr/bin/env node` 找不到 node
fn build_augmented_path(bin_path: &Path) -> String {
    let mut parts: Vec<PathBuf> = Vec::new();
    if let Some(parent) = bin_path.parent() {
        parts.push(parent.to_path_buf());
    }
    let home = home_dir();
    parts.push(home.join(".local/bin"));
    parts.push(PathBuf::from("/opt/homebrew/bin"));
    parts.push(PathBuf::from("/usr/local/bin"));
    if let Ok(existing) = std::env::var("PATH") {
        parts.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(parts)
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// 若路径是软链接，沿软链接定位真实目标路径，防止原子替换破坏用户软链接
fn resolve_write_target(path: &Path) -> PathBuf {
    if path.exists() {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    }
}

/// 将 `opencut` HTTP MCP 配置安全合并写入 JSON 文件（保留全部已有 mcpServers）
pub fn upsert_json_mcp_config(
    config_path: &Path,
    endpoint: &str,
    token: &str,
    use_http_url_field: bool,
) -> std::io::Result<PathBuf> {
    let target = resolve_write_target(config_path);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let mut root: Value = if let Ok(raw) = std::fs::read_to_string(&target) {
        serde_json::from_str(&raw).unwrap_or_else(|_| json!({}))
    } else {
        json!({})
    };
    if !root.is_object() {
        root = json!({});
    }

    let entry = if use_http_url_field {
        json!({
            "serverUrl": endpoint,
            "headers": {
                "Authorization": format!("Bearer {token}")
            }
        })
    } else {
        json!({
            "type": "http",
            "url": endpoint,
            "headers": {
                "Authorization": format!("Bearer {token}")
            }
        })
    };

    let obj = root.as_object_mut().expect("json root object");
    let servers = obj
        .entry("mcpServers")
        .or_insert_with(|| json!({}));
    if !servers.is_object() {
        *servers = json!({});
    }
    servers
        .as_object_mut()
        .expect("mcpServers object")
        .insert("opencut".to_string(), entry);

    let serialized = serde_json::to_string_pretty(&root).unwrap_or_else(|_| "{}".to_string());
    let tmp = target.with_extension("json.opencut.tmp");
    std::fs::write(&tmp, format!("{serialized}\n"))?;
    opencut_pal::replace_file(&tmp, &target)?;
    Ok(target)
}

/// 将 `[mcp_servers.opencut]` 幂等合并写入 Codex `config.toml`（保留原有其他配置）
pub fn upsert_codex_toml_mcp(
    config_path: &Path,
    endpoint: &str,
    token: &str,
) -> std::io::Result<PathBuf> {
    let target = resolve_write_target(config_path);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let existing = std::fs::read_to_string(&target).unwrap_or_default();
    let start_marker = "# BEGIN OPENCUT MCP";
    let end_marker = "# END OPENCUT MCP";

    let block = format!(
        "{start_marker}\n[mcp_servers.opencut]\nurl = \"{endpoint}\"\nhttp_headers = {{ Authorization = \"Bearer {token}\" }}\n{end_marker}\n"
    );

    let next_content = if let (Some(s), Some(e)) =
        (existing.find(start_marker), existing.find(end_marker))
    {
        let after_end = e + end_marker.len();
        let tail = existing[after_end..].trim_start_matches('\n');
        let head = existing[..s].trim_end_matches('\n');
        if head.is_empty() {
            format!("{block}{tail}")
        } else {
            format!("{head}\n\n{block}{tail}")
        }
    } else if existing.contains("[mcp_servers.opencut]") {
        // 已有手工配置但无标记：仅替换 url 行或原样保留后由运行时 -c 覆盖
        existing
    } else if existing.trim().is_empty() {
        block
    } else {
        format!("{}\n\n{block}", existing.trim_end())
    };

    let tmp = target.with_extension("toml.opencut.tmp");
    std::fs::write(&tmp, next_content)?;
    opencut_pal::replace_file(&tmp, &target)?;
    Ok(target)
}

fn check_json_mcp_connected(config_path: &Path, endpoint: &str) -> bool {
    let target = resolve_write_target(config_path);
    let Ok(raw) = std::fs::read_to_string(target) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    let Some(entry) = val.get("mcpServers").and_then(|s| s.get("opencut")) else {
        return false;
    };
    entry
        .get("serverUrl")
        .or_else(|| entry.get("url"))
        .or_else(|| entry.get("httpUrl"))
        .and_then(Value::as_str)
        .map(|u| u == endpoint)
        .unwrap_or(false)
}

fn check_codex_mcp_connected(config_path: &Path, endpoint: &str) -> bool {
    let target = resolve_write_target(config_path);
    let Ok(raw) = std::fs::read_to_string(target) else {
        return false;
    };
    raw.contains("[mcp_servers.opencut]") && raw.contains(endpoint)
}

fn capitalize_effort(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "low" => "Low".into(),
        "medium" => "Medium".into(),
        "high" => "High".into(),
        "xhigh" => "XHigh".into(),
        "max" => "Max".into(),
        "ultra" => "Ultra".into(),
        "persistent" => "Persistent".into(),
        other if !other.is_empty() => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => "High".into(),
            }
        }
        _ => "High".into(),
    }
}

fn read_codex_config_defaults(config_path: &Path) -> (Option<String>, Option<String>) {
    let Ok(raw) = std::fs::read_to_string(config_path) else {
        return (None, None);
    };
    let mut model = None;
    let mut effort = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            break; // 只读顶层默认配置段
        }
        if let Some(rest) = trimmed.strip_prefix("model =") {
            let v = rest.trim().trim_matches('"').trim_matches('\'');
            if !v.is_empty() {
                model = Some(v.to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix("model_reasoning_effort =") {
            let v = rest.trim().trim_matches('"').trim_matches('\'');
            if !v.is_empty() {
                effort = Some(capitalize_effort(v));
            }
        }
    }
    (model, effort)
}

/// 从 `~/.codex/models_cache.json` 动态解析本机 Codex 最新可用模型与各模型推理强度
pub fn parse_codex_models_cache(raw_json: &str) -> Vec<AgentModelOption> {
    let Ok(root) = serde_json::from_str::<Value>(raw_json) else {
        return Vec::new();
    };
    let Some(arr) = root.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut entries: Vec<(i64, AgentModelOption)> = Vec::new();
    for item in arr {
        let visibility = item
            .get("visibility")
            .and_then(Value::as_str)
            .unwrap_or("list");
        if visibility != "list" {
            continue;
        }
        let Some(slug) = item.get("slug").and_then(Value::as_str) else {
            continue;
        };
        let label = item
            .get("display_name")
            .and_then(Value::as_str)
            .unwrap_or(slug)
            .to_string();
        let priority = item.get("priority").and_then(Value::as_i64).unwrap_or(999);
        let default_effort = capitalize_effort(
            item.get("default_reasoning_level")
                .and_then(Value::as_str)
                .unwrap_or("medium"),
        );

        let mut efforts: Vec<String> = item
            .get("supported_reasoning_levels")
            .and_then(Value::as_array)
            .map(|levels| {
                levels
                    .iter()
                    .filter_map(|lvl| lvl.get("effort").and_then(Value::as_str))
                    .map(capitalize_effort)
                    .collect()
            })
            .unwrap_or_default();
        if efforts.is_empty() {
            efforts = vec!["Low".into(), "Medium".into(), "High".into(), "Max".into()];
        }

        entries.push((
            priority,
            AgentModelOption {
                id: slug.to_string(),
                label,
                is_new: false,
                default_effort,
                efforts,
                effort_slugs: std::collections::BTreeMap::new(),
            },
        ));
    }

    entries.sort_by_key(|(prio, _)| *prio);
    let mut models: Vec<AgentModelOption> = entries.into_iter().map(|(_, m)| m).collect();
    for m in models.iter_mut().take(2) {
        m.is_new = true;
    }
    models
}

fn load_codex_models_dynamic(home: &Path) -> (Vec<AgentModelOption>, String, String) {
    let cache_path = home.join(".codex/models_cache.json");
    let mut models = std::fs::read_to_string(&cache_path)
        .ok()
        .map(|raw| parse_codex_models_cache(&raw))
        .unwrap_or_default();

    if models.is_empty() {
        models = vec![
            AgentModelOption {
                id: "gpt-6.3-astra".into(),
                label: "GPT-6.3-Astra".into(),
                is_new: true,
                default_effort: "Medium".into(),
                efforts: vec!["Low".into(), "Medium".into(), "High".into(), "XHigh".into(), "Max".into()],
                effort_slugs: Default::default(),
            },
            AgentModelOption {
                id: "gpt-6.2-sol".into(),
                label: "GPT-6.2-Sol".into(),
                is_new: true,
                default_effort: "Medium".into(),
                efforts: vec!["Low".into(), "Medium".into(), "High".into(), "XHigh".into(), "Max".into()],
                effort_slugs: Default::default(),
            },
            AgentModelOption {
                id: "gpt-6.2-astra".into(),
                label: "GPT-6.2-Astra".into(),
                is_new: false,
                default_effort: "Medium".into(),
                efforts: vec!["Low".into(), "Medium".into(), "High".into(), "XHigh".into(), "Max".into()],
                effort_slugs: Default::default(),
            },
        ];
    }

    let (cfg_model, cfg_effort) = read_codex_config_defaults(&home.join(".codex/config.toml"));
    let default_model = cfg_model
        .filter(|m| models.iter().any(|opt| &opt.id == m))
        .unwrap_or_else(|| models[0].id.clone());
    let default_effort = cfg_effort
        .or_else(|| {
            models
                .iter()
                .find(|m| m.id == default_model)
                .map(|m| m.default_effort.clone())
        })
        .unwrap_or_else(|| "High".into());

    (models, default_model, default_effort)
}

/// 解析 `agy models` 输出的 `<slug>\t<Family> (<Variant>)` 文本，按模型族聚合并保留精确 CLI slug 映射
pub fn parse_agy_models_output(output: &str) -> Vec<AgentModelOption> {
    let mut order: Vec<String> = Vec::new();
    let mut grouped: std::collections::HashMap<String, AgentModelOption> =
        std::collections::HashMap::new();

    for raw_line in output.lines() {
        let line = raw_line.trim();
        let Some((slug_raw, disp_raw)) = line.split_once('\t') else {
            continue;
        };
        let slug = slug_raw.trim();
        let disp = disp_raw.trim();
        if slug.is_empty() || disp.is_empty() {
            continue;
        }

        let (family, variant) = if let (Some(lp), Some(rp)) = (disp.rfind('('), disp.rfind(')')) {
            if rp > lp {
                (disp[..lp].trim().to_string(), disp[lp + 1..rp].trim().to_string())
            } else {
                (disp.to_string(), "High".to_string())
            }
        } else {
            (disp.to_string(), "High".to_string())
        };

        if !grouped.contains_key(&family) {
            order.push(family.clone());
            grouped.insert(
                family.clone(),
                AgentModelOption {
                    id: family.clone(),
                    label: family.clone(),
                    is_new: family.contains("Neon") || family.contains("Orchestrator"),
                    default_effort: variant.clone(),
                    efforts: Vec::new(),
                    effort_slugs: std::collections::BTreeMap::new(),
                },
            );
        }

        if let Some(opt) = grouped.get_mut(&family) {
            if !opt.efforts.contains(&variant) {
                opt.efforts.push(variant.clone());
            }
            opt.effort_slugs.insert(variant, slug.to_string());
        }
    }

    order
        .into_iter()
        .filter_map(|k| grouped.remove(&k))
        .map(|mut opt| {
            // 将常见推理强度按 Low -> Medium -> High -> XHigh -> Max 排序
            let rank = |e: &str| match e.to_ascii_lowercase().as_str() {
                "low" => 1,
                "medium" => 2,
                "high" => 3,
                "xhigh" => 4,
                "max" => 5,
                _ => 50,
            };
            opt.efforts.sort_by_key(|e| rank(e));
            if opt.efforts.iter().any(|e| e == "High") {
                opt.default_effort = "High".into();
            } else if let Some(first) = opt.efforts.first() {
                opt.default_effort = first.clone();
            }
            opt
        })
        .collect()
}

fn default_agy_models_fallback() -> Vec<AgentModelOption> {
    parse_agy_models_output(
        "gemini-4-neon-low\tGemini 4 Neon (Low)\n\
         gemini-4-neon-medium\tGemini 4 Neon (Medium)\n\
         gemini-4-neon-high\tGemini 4 Neon (High)\n\
         gemini-4-neon-xhigh\tGemini 4 Neon (XHigh)\n\
         gemini-4-carbon-low\tGemini 4 Carbon (Low)\n\
         gemini-4-carbon-medium\tGemini 4 Carbon (Medium)\n\
         gemini-4-carbon-high\tGemini 4 Carbon (High)\n\
         gemini-4-hydrogen-low\tGemini 4 Hydrogen (Low)\n\
         gemini-4-hydrogen-medium\tGemini 4 Hydrogen (Medium)\n\
         gemini-4-hydrogen-high\tGemini 4 Hydrogen (High)\n\
         gemini-4-hydrogen-xhigh\tGemini 4 Hydrogen (XHigh)\n\
         gemini-pro-orchestrator-neon\tOrchestrator (Neon)\n\
         gemini-pro-orchestrator\tOrchestrator (Carbon)\n\
         gemini-pro-orchestrator-argon\tOrchestrator (Argon)\n\
         claude-opus-5-5-low\tClaude Opus 5.5 (Low)\n\
         claude-opus-5-5-medium\tClaude Opus 5.5 (Medium)\n\
         claude-opus-5-5-high\tClaude Opus 5.5 (High)\n\
         claude-sonnet-5-5-low\tClaude Sonnet 5.5 (Low)\n\
         claude-sonnet-5-5-medium\tClaude Sonnet 5.5 (Medium)\n\
         claude-sonnet-5-5-high\tClaude Sonnet 5.5 (High)\n",
    )
}

async fn load_agy_models_dynamic(
    agy_bin: Option<&Path>,
    home: &Path,
    force_refresh: bool,
) -> Vec<AgentModelOption> {
    let cache_file = home.join(".opencut/cache/agy-models.json");

    if !force_refresh {
        if let Ok(raw) = std::fs::read_to_string(&cache_file) {
            if let Ok(cached) = serde_json::from_str::<Vec<AgentModelOption>>(&raw) {
                if !cached.is_empty() {
                    return cached;
                }
            }
        }
    }

    if let Some(bin) = agy_bin {
        let mut cmd = Command::from(opencut_pal::cli_command(bin));
        cmd.env("PATH", build_augmented_path(bin)).arg("models");
        if let Ok(Ok(out)) =
            tokio::time::timeout(std::time::Duration::from_secs(12), cmd.output()).await
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                let parsed = parse_agy_models_output(&text);
                if !parsed.is_empty() {
                    if let Some(parent) = cache_file.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    if let Ok(json) = serde_json::to_string_pretty(&parsed) {
                        let _ = std::fs::write(&cache_file, json);
                    }
                    return parsed;
                }
            }
        }
    }

    if let Ok(raw) = std::fs::read_to_string(&cache_file) {
        if let Ok(cached) = serde_json::from_str::<Vec<AgentModelOption>>(&raw) {
            if !cached.is_empty() {
                return cached;
            }
        }
    }
    default_agy_models_fallback()
}

/// 扫描本机可用的 Codex 与 Antigravity (agy) CLI 并动态读取实时最新模型与推理强度
pub async fn discover_agents(state: &McpServerState, force_refresh: bool) -> Vec<AgentProviderInfo> {
    let info = state.connection_info();
    let home = home_dir();

    let codex_bin = resolve_cli_binary("codex");
    let agy_bin = resolve_cli_binary("agy");

    let codex_cfg = home.join(".codex/config.toml");
    let agy_cfg = home.join(".gemini/antigravity/mcp_config.json");

    let (codex_models, codex_default_model, codex_default_effort) =
        load_codex_models_dynamic(&home);
    let codex_efforts = codex_models
        .iter()
        .find(|m| m.id == codex_default_model)
        .map(|m| m.efforts.clone())
        .unwrap_or_else(|| vec!["Low".into(), "Medium".into(), "High".into(), "XHigh".into(), "Max".into()]);

    let agy_models = load_agy_models_dynamic(agy_bin.as_deref(), &home, force_refresh).await;
    let agy_default_model = agy_models
        .first()
        .map(|m| m.id.clone())
        .unwrap_or_else(|| "Gemini 4 Neon".into());
    let agy_default_effort = agy_models
        .first()
        .map(|m| m.default_effort.clone())
        .unwrap_or_else(|| "High".into());
    let agy_efforts = agy_models
        .first()
        .map(|m| m.efforts.clone())
        .unwrap_or_else(|| vec!["Low".into(), "Medium".into(), "High".into(), "XHigh".into()]);

    vec![
        AgentProviderInfo {
            id: "codex".into(),
            name: "Codex".into(),
            detected: codex_bin.is_some(),
            binary_path: codex_bin.map(|p| p.to_string_lossy().to_string()),
            mcp_connected: check_codex_mcp_connected(&codex_cfg, &info.endpoint),
            default_model: codex_default_model,
            default_effort: codex_default_effort,
            models: codex_models,
            efforts: codex_efforts,
        },
        AgentProviderInfo {
            id: "antigravity".into(),
            name: "Antigravity".into(),
            detected: agy_bin.is_some(),
            binary_path: agy_bin.map(|p| p.to_string_lossy().to_string()),
            mcp_connected: check_json_mcp_connected(&agy_cfg, &info.endpoint),
            default_model: agy_default_model,
            default_effort: agy_default_effort,
            models: agy_models,
            efforts: agy_efforts,
        },
        builtin_provider_info(state),
    ]
}

/// 内置 Agent（API Key 直连模型）：始终可选；未设置 API Key 时 detected=false，界面引导去设置
fn builtin_provider_info(state: &McpServerState) -> AgentProviderInfo {
    let view = crate::builtin_agent::settings_view(state);
    let s = &view.settings;
    let model = |id: &str, label: &str| AgentModelOption {
        id: id.into(),
        label: label.into(),
        is_new: false,
        default_effort: "High".into(),
        efforts: vec!["Low".into(), "Medium".into(), "High".into(), "XHigh".into(), "Max".into()],
        effort_slugs: Default::default(),
    };
    let models = if s.provider == "anthropic" {
        let mut m = vec![
            model("claude-opus-5-5", "Claude Opus 5.5"),
            model("claude-sonnet-5-5", "Claude Sonnet 5.5"),
            model("claude-haiku-5-5", "Claude Haiku 5.5"),
        ];
        if !m.iter().any(|x| x.id == s.model) {
            m.insert(0, model(&s.model, &s.model));
        }
        m
    } else {
        vec![AgentModelOption { efforts: vec!["Default".into()], default_effort: "Default".into(), ..model(&s.model, &s.model) }]
    };
    AgentProviderInfo {
        id: "builtin".into(),
        name: if s.provider == "anthropic" { "内置 · Anthropic".into() } else { "内置 · OpenAI 兼容".into() },
        detected: view.has_api_key,
        binary_path: None,
        mcp_connected: true,
        default_model: s.model.clone(),
        default_effort: if s.provider == "anthropic" { "High".into() } else { "Default".into() },
        efforts: models[0].efforts.clone(),
        models,
    }
}

/// 自动将 OpenCut 本地 MCP Server 注入 Codex 或 Antigravity 配置文件
pub fn auto_connect_agent(state: &McpServerState, agent_id: &str) -> Result<AutoConnectResult, String> {
    let info = state.connection_info();
    let home = home_dir();

    match agent_id {
        "antigravity" => {
            // 优先调用官方 `agy mcp add --type http` 确保 100% 对齐最新版 agy 配置 Schema
            if let Some(bin) = resolve_cli_binary("agy") {
                let auth_header = format!("Authorization: Bearer {}", info.token);
                let out = opencut_pal::cli_command(&bin)
                    .env("PATH", build_augmented_path(&bin))
                    .args([
                        "mcp",
                        "add",
                        "--type",
                        "http",
                        "--header",
                        &auth_header,
                        "opencut",
                        &info.endpoint,
                    ])
                    .output();
                if let Ok(res) = out {
                    if res.status.success() {
                        let cfg = home.join(".gemini/antigravity/mcp_config.json");
                        return Ok(AutoConnectResult {
                            agent_id: agent_id.into(),
                            connected: true,
                            config_path: Some(resolve_write_target(&cfg).to_string_lossy().to_string()),
                            message: format!("已通过 agy CLI 自动链接 MCP -> {}", info.endpoint),
                        });
                    }
                }
            }
            let cfg = home.join(".gemini/antigravity/mcp_config.json");
            let written = upsert_json_mcp_config(&cfg, &info.endpoint, &info.token, true)
                .map_err(|e| format!("写入 Antigravity MCP 配置失败: {e}"))?;
            Ok(AutoConnectResult {
                agent_id: agent_id.into(),
                connected: true,
                config_path: Some(written.to_string_lossy().to_string()),
                message: format!("已自动链接 Antigravity MCP -> {}", info.endpoint),
            })
        }
        "codex" => {
            let cfg = home.join(".codex/config.toml");
            let written = upsert_codex_toml_mcp(&cfg, &info.endpoint, &info.token)
                .map_err(|e| format!("写入 Codex MCP 配置失败: {e}"))?;
            Ok(AutoConnectResult {
                agent_id: agent_id.into(),
                connected: true,
                config_path: Some(written.to_string_lossy().to_string()),
                message: format!("已自动链接 Codex MCP -> {}", info.endpoint),
            })
        }
        _ => Ok(AutoConnectResult {
            agent_id: agent_id.into(),
            connected: true,
            config_path: None,
            message: "内置引擎无需外部 MCP 配置，已就绪".into(),
        }),
    }
}

async fn run_cancellable_command(
    mut cmd: Command,
    running_pid: &std::sync::Arc<std::sync::Mutex<Option<u32>>>,
) -> Result<std::process::Output, String> {
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = cmd
        .spawn()
        .map_err(|e| format!("启动 Agent CLI 失败: {e}"))?;
    if let Some(pid) = child.id() {
        *running_pid.lock().expect("pid lock") = Some(pid);
    }
    let result = child.wait_with_output().await;
    *running_pid.lock().expect("pid lock") = None;
    result.map_err(|e| format!("等待 Agent CLI 输出失败: {e}"))
}

/// 同 `run_cancellable_command`，但逐行读取 stdout 并回调 `on_line`（用于 Codex `--json` 事件流实时展示进度）
async fn run_streaming_command<F>(
    mut cmd: Command,
    running_pid: &std::sync::Arc<std::sync::Mutex<Option<u32>>>,
    mut on_line: F,
) -> Result<std::process::Output, String>
where
    F: FnMut(&str),
{
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(std::process::Stdio::null());
    let mut child = cmd.spawn().map_err(|e| format!("启动 Agent CLI 失败: {e}"))?;
    if let Some(pid) = child.id() {
        *running_pid.lock().expect("pid lock") = Some(pid);
    }
    let stdout = child.stdout.take().ok_or("无法读取 Agent CLI 输出")?;
    let mut stderr = child.stderr.take().ok_or("无法读取 Agent CLI 错误输出")?;
    let err_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf).await;
        buf
    });
    let mut lines = BufReader::new(stdout).lines();
    let mut out = Vec::new();
    while let Ok(Some(line)) = lines.next_line().await {
        on_line(&line);
        out.extend_from_slice(line.as_bytes());
        out.push(b'\n');
    }
    let status = child.wait().await;
    *running_pid.lock().expect("pid lock") = None;
    let status = status.map_err(|e| format!("等待 Agent CLI 输出失败: {e}"))?;
    let stderr = err_task.await.unwrap_or_default();
    Ok(std::process::Output { status, stdout: out, stderr })
}

/// Codex `exec --json` 的一行事件：阶段说明转给 AI 面板，返回最终回复（如有）
fn handle_codex_event(line: &str) -> Option<String> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v["type"] != "item.completed" {
        return None;
    }
    let item = &v["item"];
    match item["type"].as_str()? {
        "agent_message" => {
            let text = item["text"].as_str()?.to_string();
            if item["phase"].as_str() == Some("final_answer") {
                return Some(text);
            }
            crate::activity::emit_message(&text);
            None
        }
        "reasoning" => {
            if let Some(t) = item["text"].as_str().or(item["summary"].as_str()) {
                crate::activity::emit(json!({ "kind": "thinking", "text": t.trim() }));
            }
            None
        }
        _ => None,
    }
}

/// 终止当前正在运行的外部 Agent CLI 进程
pub fn cancel_running_agent(running_pid: &std::sync::Arc<std::sync::Mutex<Option<u32>>>) -> bool {
    // 内置 Agent 在两步之间检查该标记；正在进行的模型请求由下面结束 curl 进程中断
    crate::builtin_agent::request_cancel();
    let pid_opt = { running_pid.lock().expect("pid lock").take() };
    let Some(pid) = pid_opt else {
        return true;
    };
    opencut_pal::process::terminate(pid);
    true
}

/// AI 剪辑规范（外部 CLI 与内置 Agent 共用；内置 Agent 放在 system 中，每轮不变以命中提示缓存）
pub(crate) const AGENT_RULES: &str = "【核心 AI 剪辑规范（对齐 OpenChatCut）】\n\
        1. 口播粗剪 / 内容提炼重剪 / 去气口 / 删口误重拍 / 挑高光 / 调语序：必须依赖 ASR 逐字稿与文档式剪辑！\n\
           - **先分清任务类型**：\n\
             (a) **完整故事精剪 / 长视频、连麦、直播内容分析与删冗余**（或用户要求先分析怎么剪）：优先加载 `content-edit-guide` 技能，先调 `read_script({\"includeTimecodes\": true})` 从头到尾通读全文，**坚持保完整故事线（起承转合不割裂、绝不剪成局部高光碎片）的减法原则**，只识别真正不重要的冷场/跑题/重复车轱辘/失败重拍；用 `apply_script({\"preview\": true, \"dropSegments\": [...]})` 算准预计时长，向用户输出覆盖全片的《完整故事删减方案》并**暂停等待确认**；确认后用 `apply_script({\"dropSegments\": [...]})` 做减法落刀（仅用户要求调序/前置 Hook 时才用 `keepSegments`），再调 `clean_script` 清气口与真实波形空白，最后按需细修口误。\n\
             (b) **保真去气口 / 删口误重拍**（有脚本录制好的口播）：先 `read_script`（未转写先 `transcribe_asset_local`），再用 `clean_script`（不传 `silence`，默认按用户设置的松紧偏好；不要用 `max:` 统一封顶）清理固定语气词与长空白，重读 `read_script` 后用 `apply_script` 删口误重拍，再用 `fix_repeats` 删一口气说出来的连读重复。\n\
           - 用户嫌气口多、不够紧凑：在当前时间轴上直接再跑一次 `clean_script`，传比当前偏好更小的档（`compress:120`，已是紧凑则 `compress:90`），不用从头重剪；删完口误重拍后也要再跑一次 `clean_script`，收掉删除处留下的空档。\n\
           - 下刀规则：大段删留/重组优先用 `apply_script` 的 `keepSegments` / `dropSegments`（无需全文回写 `timelineMd`）；局部词级精修只在停顿处下刀、不删与前后字连读的词（连读的重复如「我去我去招人」用 `fix_repeats`：先列出，只把确认是口误的 id 传回去；叠词、强调、正常行文不删）、重拍只留最后完整一遍、严禁编造或改写原台词。\n\
        2. 字幕：口播剪辑定稿后（切点已修好、不再删改）必须用 `read_captions` 分页读完全部字幕，结合上下文把识别错的人名、产品名、术语、同音字用 `edit_captions` 一次批量改正；只改错字，不改说法。拿不准的不要猜，汇报时列出时间点与原文请用户确认；一处没改也要说明已读完。定位口播锚点贴 B-Roll 或文字卡用 `find_transcript`。\n\
        3. 【改完必自查再汇报】完成修改后按顺序自查，最多 3 轮，问题清零（或只剩需要用户决定的）再汇报：\n\
           ① `validate_timeline`：blocker 必须修，warn 应修，info 视情况；\n\
           ② 机械问题（BLACK_GAP / TINY_CLIP / AV_OUT_OF_SYNC / KEYFRAME_OUT_OF_RANGE / AUDIO_AFTER_VIDEO_END / OVERLAY_AFTER_VIDEO_END）直接调 `fix_timeline_issues`；\n\
           ③ 需要判断的问题按问题码修：`CUT_IN_SPEECH` → `refine_cuts`（一次修完，不必重复调用）；`CUT_IN_CONNECTED_SPEECH` → 把删除扩展到完整短语再 `apply_script`；`CUT_PAUSE_TOO_SHORT` → 放宽停顿；`AUDIO_CLIPPING` → 降低该处音量 / 给背景音乐开闪避 / `normalize_loudness`；`TRACK_OVERLAP`、`INVISIBLE_CLIP`、`OFF_CANVAS`、`CROP_TOO_MUCH` 等 → `update_clip` / `set_keyframes` 调整；\n\
           ④ 看图验收：有口播剪辑时 `view_timeline_frames({\"cuts\": true})` 抽检切点（按 cutOffset 翻页直到覆盖全部）；做过画面类修改（变速、动画、定格、倒放、裁剪、复合片段、加 B-Roll / 文字）时 `view_timeline_frames({\"changes\": true})` 看改动处（按 remaining 继续直到看完），检查黑屏、画面跑出画布或被裁坏、动画方向幅度、文字被挡或越界；发现问题修复后用 includeReviewed=true 复查；\n\
           ⑤ 修复后重新 `validate_timeline` 确认；某一步改完反而更差或剪错了，用 `undo_edit` 退回再换做法，不要逐个删片段重来。\n\
        4. 画面创意剪辑：变速 / 慢动作 / 子弹时间用 `set_speed`（rate 匀速或 curve 曲线预设，自动顺延后续内容）；淡入淡出以外的动画（位移、缩放、旋转、透明度、调色、音量渐变）用 `set_keyframes`，镜头推拉优先 `apply_zoom`；结尾或强调瞬间定格用 `freeze_frame`；倒放用 `reverse_clip`；裁边 / 画中画裁剪用 `update_clip` 的 cropLeft/Top/Right/Bottom；需要对一组片段整体加动画 / 调色 / 变速时先 `pack_compound` 再对复合片段操作。时间轴改变时长后要重新 `read_timeline` 取最新帧号。\n\
        5. 【用户友好汇报】：用简洁中文说明做了哪些修改（删改的口播内容、画面效果）、时长变化，以及自查结果（查了什么、发现并修好了什么、还有哪些需要用户确认），不要向用户展示 `[s3]`、`clip_xxx` 等内部 ID 或问题码。\n";

/// 本轮上下文：已加载的技能、本工程最近对话与用户需求
pub(crate) fn agent_turn_context(state: &McpServerState, req: &ExternalAgentTurnRequest) -> String {
    let mut out = String::new();
    if let Some(ref skill) = req.skill_content {
        if !skill.trim().is_empty() {
            out.push_str("\n当前已加载剪辑技能参考：\n");
            out.push_str(skill);
            out.push('\n');
        }
    }
    out.push_str(&format_agent_history(&load_agent_history(&state.store, &req.project_id)));
    let pacing = crate::pacing::load(&state.store);
    out.push_str(&format!("\n用户的停顿松紧偏好：{}（{}）。\n", pacing.label, pacing.rule));
    out.push_str("\n用户剪辑需求：\n");
    out.push_str(&req.prompt);
    out
}

/// 每个工程保留的最近对话轮数（外部 CLI 以 --ephemeral 冷启动，由 OpenCut 负责跨轮上下文）
const AGENT_HISTORY_TURNS: usize = 6;
const AGENT_HISTORY_REPLY_CHARS: usize = 1200;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AgentTurnRecord {
    pub prompt: String,
    pub reply: String,
}

fn agent_history_key(project_id: &str) -> String {
    format!("agent_history:v1:{project_id}")
}

pub fn load_agent_history(store: &opencut_storage::ProjectStore, project_id: &str) -> Vec<AgentTurnRecord> {
    store
        .get_kv(&agent_history_key(project_id))
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn record_agent_turn(store: &opencut_storage::ProjectStore, project_id: &str, prompt: &str, reply: &str) {
    let mut history = load_agent_history(store, project_id);
    history.push(AgentTurnRecord {
        prompt: prompt.chars().take(AGENT_HISTORY_REPLY_CHARS).collect(),
        reply: reply.chars().take(AGENT_HISTORY_REPLY_CHARS).collect(),
    });
    if history.len() > AGENT_HISTORY_TURNS {
        history.drain(..history.len() - AGENT_HISTORY_TURNS);
    }
    if let Ok(raw) = serde_json::to_string(&history) {
        let _ = store.set_kv(&agent_history_key(project_id), &raw);
    }
}

pub fn clear_agent_history(store: &opencut_storage::ProjectStore, project_id: &str) {
    let _ = store.delete_kv(&agent_history_key(project_id));
}

fn format_agent_history(history: &[AgentTurnRecord]) -> String {
    if history.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n【本工程最近对话】（用于理解「刚才」「再紧一点」「撤回上一步那种改法」等指代；时间轴当前状态一律以实时 MCP 读取为准）\n",
    );
    for (i, turn) in history.iter().enumerate() {
        out.push_str(&format!("第{}轮 用户：{}\n第{}轮 你的汇报：{}\n", i + 1, turn.prompt, i + 1, turn.reply));
    }
    out
}

/// 在 OpenCut 对话框内直接调用用户选中的外部 Agent CLI 执行一轮真实剪辑（通过本地 MCP 操控时间轴）
pub async fn run_external_agent_turn(
    state: &McpServerState,
    req: ExternalAgentTurnRequest,
    running_pid: std::sync::Arc<std::sync::Mutex<Option<u32>>>,
) -> Result<ExternalAgentTurnResponse, String> {
    run_external_agent_turn_with_progress(state, req, running_pid, std::sync::Arc::new(|_: &str| {})).await
}

/// 同上，并通过 `progress` 回报进度（内置 Agent 会回报「调用工具 xxx」等步骤）
pub async fn run_external_agent_turn_with_progress(
    state: &McpServerState,
    req: ExternalAgentTurnRequest,
    running_pid: std::sync::Arc<std::sync::Mutex<Option<u32>>>,
    progress: std::sync::Arc<crate::builtin_agent::ProgressFn>,
) -> Result<ExternalAgentTurnResponse, String> {
    let project_id = req.project_id.clone();
    let prompt = req.prompt.clone();
    // 本轮全部工具调用固定操作这个工程，与界面和其他 MCP 客户端互不影响；本函数返回时凭证失效。
    // Antigravity 不支持按次传请求头，按「本轮期间新建的会话」识别
    let turn = state.begin_turn(&project_id, req.agent_id != "antigravity");
    let state = &turn.state;
    // 上一轮留下的草稿由本轮接手继续；其他客户端的草稿要用户先处理
    crate::edit_session::adopt(&project_id, &turn.id)?;
    // 需要用户确认的审批模式：本轮修改全部进入草稿，跑完后由用户在界面应用 / 放弃
    let manual = crate::edit_session::needs_approval(&turn.id);
    if manual {
        crate::edit_session::begin(&state.store, &project_id, "manual", &turn.id)?;
    }
    let res = if req.agent_id == "builtin" {
        let st = state.clone();
        tokio::task::spawn_blocking(move || {
            crate::builtin_agent::run_builtin_agent_turn(&st, &req, running_pid, &*progress)
        })
        .await
        .map_err(|e| format!("内置 Agent 任务异常: {e}"))?
    } else {
        run_external_agent_turn_inner(state, req, running_pid, &turn.id).await
    };
    // 先停掉本轮的写入再清点草稿：没退干净的进程不会在清点之后又改
    crate::edit_session::stop_turn(&turn.id);
    let res = if manual {
        let pending = crate::edit_session::settle(&state.store, &turn.id);
        let rejected = crate::edit_session::was_rejected(&project_id, &turn.id);
        for id in pending.iter().chain(std::iter::once(&project_id)) {
            let _ = state.change_tx.send(format!("draft:{id}"));
        }
        let elsewhere: Vec<String> = pending
            .iter()
            .filter(|id| **id != project_id)
            .filter_map(|id| state.store.load_project(id).ok().flatten().map(|p| format!("「{}」", p.name)))
            .collect();
        res.map(|mut r| {
            if pending.contains(&project_id) {
                r.reply.push_str("\n\n（以上修改已放入草稿，请在下方审阅后点击「批准应用」或「丢弃」）");
            } else if rejected {
                r.reply.push_str("\n\n（本轮草稿已被你丢弃，工程保持不变）");
            }
            if !elsewhere.is_empty() {
                r.reply.push_str(&format!("\n\n（工程{}的修改也在草稿里，还没有生效；打开该工程后审阅）", elsewhere.join("、")));
            }
            r
        })
    } else {
        res
    };
    if let Ok(ref r) = res {
        record_agent_turn(&state.store, &project_id, &prompt, &r.reply);
    }
    res
}

async fn agy_supports_settings(bin: &Path) -> bool {
    let out = Command::from(opencut_pal::cli_command(bin)).env("PATH", build_augmented_path(bin)).arg("--help").output().await;
    out.is_ok_and(|o| [o.stdout, o.stderr].iter().any(|b| String::from_utf8_lossy(b).contains("--settings")))
}

/// Antigravity 本轮权限：放行 opencut，禁止执行命令、写文件和其他 MCP 服务。
/// 没有写明的工具在非交互模式下会让整轮直接中止，所以其他服务要逐个列进禁止名单（被禁止时它会换个做法继续）
fn agy_turn_settings(home: &Path) -> Value {
    let mut others: std::collections::BTreeSet<String> = Default::default();
    if let Ok(dir) = std::fs::read_dir(home.join(".gemini/antigravity-cli/mcp")) {
        others.extend(dir.flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().into_owned()));
    }
    for cfg in [".gemini/config/mcp_config.json", ".gemini/antigravity/mcp_config.json"] {
        let servers = std::fs::read_to_string(home.join(cfg)).ok().and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
        if let Some(map) = servers.as_ref().and_then(|v| v["mcpServers"].as_object()) {
            others.extend(map.keys().cloned());
        }
    }
    others.remove("opencut");
    let mut deny = vec!["command(*)".to_string(), "write_file(*)".to_string()];
    deny.extend(others.iter().map(|s| format!("mcp({s}/*)")));
    json!({ "permissions": { "allow": ["mcp(opencut/*)"], "deny": deny } })
}

async fn run_external_agent_turn_inner(
    state: &McpServerState,
    req: ExternalAgentTurnRequest,
    running_pid: std::sync::Arc<std::sync::Mutex<Option<u32>>>,
    turn_id: &str,
) -> Result<ExternalAgentTurnResponse, String> {
    // 新一轮对话：改动记录从零开始（改完看图验收只看本轮改动）
    crate::inspect::clear_changes(&req.project_id);

    let info = state.connection_info();
    let workdir = home_dir().join(".opencut/agent-workdir");
    let _ = std::fs::create_dir_all(&workdir);

    // 仅在首次未连接时写入配置（Codex 每次调用通过 --ignore-user-config + -c 精准直连，跳过全部无关 MCP）
    let connect_res = if req.agent_id == "codex" {
        let cfg = home_dir().join(".codex/config.toml");
        if check_codex_mcp_connected(&cfg, &info.endpoint) {
            AutoConnectResult {
                agent_id: req.agent_id.clone(),
                connected: true,
                config_path: Some(cfg.to_string_lossy().to_string()),
                message: "Codex MCP 已直连".into(),
            }
        } else {
            auto_connect_agent(state, &req.agent_id)?
        }
    } else {
        auto_connect_agent(state, &req.agent_id)?
    };

    let mut full_prompt = format!(
        "你正在通过名为 `opencut` 的 MCP Server 直接协助用户剪辑视频工程（projectId={}，当前播放头在第 {} 帧）。\n\
        只操作 `opencut` MCP 工具，不要扫描本地代码或运行无关命令。\n",
        req.project_id, req.playhead_frame
    );
    full_prompt.push_str(AGENT_RULES);
    full_prompt.push_str(&agent_turn_context(state, &req));

    match req.agent_id.as_str() {
        "antigravity" => {
            full_prompt = format!("开始前先调用 `target_project`（projectId={}）确认目标工程。\n{full_prompt}", req.project_id);
            let bin = resolve_cli_binary("agy")
                .ok_or_else(|| "未检测到本机 Antigravity (`agy`) CLI".to_string())?;
            let agy_models = load_agy_models_dynamic(Some(&bin), &home_dir(), false).await;
            let resolved_slug = agy_models
                .iter()
                .find(|m| m.id == req.model || m.label == req.model)
                .and_then(|m| {
                    m.effort_slugs
                        .get(&req.effort)
                        .or_else(|| m.effort_slugs.values().next())
                        .cloned()
                })
                .unwrap_or_else(|| req.model.clone());

            let mut cmd = Command::from(opencut_pal::cli_command(&bin));
            cmd.current_dir(&workdir)
                .env("PATH", build_augmented_path(&bin))
                .args(["-p", &full_prompt, "--model", &resolved_slug, "--output-format", "text"]);
            // 只对本次运行生效的权限：只能用 opencut 的剪辑工具；旧版 agy 没有该参数时才整体放行
            if agy_supports_settings(&bin).await {
                cmd.args(["--settings", &agy_turn_settings(&home_dir()).to_string()]);
            } else {
                cmd.arg("--dangerously-skip-permissions");
            }
            let output = run_cancellable_command(cmd, &running_pid).await?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let stdout = String::from_utf8_lossy(&output.stdout);
                return Err(format!(
                    "Antigravity 执行中断或失败: {}",
                    if stderr.trim().is_empty() { stdout.trim() } else { stderr.trim() }
                ));
            }
            let reply = String::from_utf8_lossy(&output.stdout).trim().to_string();
            Ok(ExternalAgentTurnResponse {
                agent_id: req.agent_id,
                model: req.model,
                reply: if reply.is_empty() {
                    "Antigravity 已完成 MCP 剪辑操作。".into()
                } else {
                    reply
                },
                auto_connected: connect_res.connected,
            })
        }

        "codex" => {
            let bin = resolve_cli_binary("codex")
                .ok_or_else(|| "未检测到本机 Codex (`codex`) CLI".to_string())?;
            let codex_effort = req.effort.trim().to_ascii_lowercase();
            let last_msg_path = std::env::temp_dir().join(format!(
                "opencut_codex_reply_{}.txt",
                uuid::Uuid::new_v4().simple()
            ));
            let mut cmd = Command::from(opencut_pal::cli_command(&bin));
            cmd.current_dir(&workdir)
                .env("PATH", build_augmented_path(&bin))
                .args([
                    "exec",
                    "--json",
                    "--ignore-user-config",
                    "--ignore-rules",
                    "--ephemeral",
                    "--skip-git-repo-check",
                    // 不再跳过沙箱与审批：命令只读沙箱（不能改本地文件），只自动批准 opencut MCP 工具
                    "--sandbox",
                    "read-only",
                    "-c",
                    "approval_policy=\"never\"",
                    "-c",
                    "mcp_servers.opencut.default_tools_approval_mode=\"approve\"",
                    "-C",
                    &workdir.to_string_lossy(),
                    "-m",
                    &req.model,
                    "-c",
                    &format!("model_reasoning_effort=\"{codex_effort}\""),
                    "-c",
                    &format!("mcp_servers.opencut.url=\"{}\"", info.endpoint),
                    "-c",
                    &format!(
                        "mcp_servers.opencut.http_headers.Authorization=\"Bearer {}\"",
                        info.token
                    ),
                    "-c",
                    // 本轮专属凭证：工具调用只作用于本轮的工程，本轮结束即失效
                    &format!("mcp_servers.opencut.http_headers.{}=\"{turn_id}\"", crate::caller::TURN_HEADER),
                    "-c",
                    "mcp_servers.opencut.enabled=true",
                    "-c",
                    "mcp_servers.opencut.startup_timeout_sec=8",
                    "-o",
                    &last_msg_path.to_string_lossy(),
                    &full_prompt,
                ]);
            // --json 事件流：Codex 每段阶段说明实时显示在 AI 面板，工具调用由 MCP 端上报
            let mut streamed_final: Option<String> = None;
            let output = run_streaming_command(cmd, &running_pid, |line| {
                if let Some(t) = handle_codex_event(line) {
                    streamed_final = Some(t);
                }
            })
            .await?;
            let last_msg = std::fs::read_to_string(&last_msg_path)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or(streamed_final.filter(|s| !s.trim().is_empty()));
            let _ = std::fs::remove_file(&last_msg_path);

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let stdout = String::from_utf8_lossy(&output.stdout);
                return Err(format!(
                    "Codex 执行中断或失败: {}",
                    if stderr.trim().is_empty() { stdout.trim() } else { stderr.trim() }
                ));
            }
            // 没有最终回复时不要把 JSON 事件流原样展示给用户
            let reply = last_msg.unwrap_or_default();
            Ok(ExternalAgentTurnResponse {
                agent_id: req.agent_id,
                model: req.model,
                reply: if reply.is_empty() {
                    "Codex 已完成 MCP 剪辑操作。".into()
                } else {
                    reply
                },
                auto_connected: connect_res.connected,
            })
        }

        other => Err(format!("不支持通过外部 CLI 调度该 Agent: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_and_codex_toml_upsert_preserve_existing_entries() {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let tmp_dir = std::env::temp_dir().join(format!("opencut_agent_bridge_{id}"));
        std::fs::create_dir_all(&tmp_dir).expect("mkdir");

        // 1. JSON 合并保留原有其他 MCP Server
        let json_cfg = tmp_dir.join("mcp_config.json");
        std::fs::write(
            &json_cfg,
            r#"{"mcpServers":{"other":{"url":"http://localhost:9999"}}}"#,
        )
        .expect("write initial json");
        upsert_json_mcp_config(&json_cfg, "http://127.0.0.1:5199/api/external-mcp/mcp", "tok_123", true)
            .expect("upsert json");
        let parsed: Value =
            serde_json::from_str(&std::fs::read_to_string(&json_cfg).unwrap()).unwrap();
        assert_eq!(parsed["mcpServers"]["other"]["url"], "http://localhost:9999");
        assert_eq!(
            parsed["mcpServers"]["opencut"]["serverUrl"],
            "http://127.0.0.1:5199/api/external-mcp/mcp"
        );
        assert!(check_json_mcp_connected(
            &json_cfg,
            "http://127.0.0.1:5199/api/external-mcp/mcp"
        ));

        // 2. Codex TOML 幂等合并与二次更新不重复
        let toml_cfg = tmp_dir.join("config.toml");
        std::fs::write(&toml_cfg, "model = \"gpt-5.4\"\n").expect("write toml");
        upsert_codex_toml_mcp(&toml_cfg, "http://127.0.0.1:5199/api/external-mcp/mcp", "tok_a")
            .expect("upsert toml 1");
        upsert_codex_toml_mcp(&toml_cfg, "http://127.0.0.1:5200/api/external-mcp/mcp", "tok_b")
            .expect("upsert toml 2");
        let content = std::fs::read_to_string(&toml_cfg).unwrap();
        assert!(content.contains("model = \"gpt-5.4\""));
        assert_eq!(content.matches("[mcp_servers.opencut]").count(), 1);
        assert!(content.contains("5200"));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn antigravity_turn_only_allows_opencut_tools() {
        let home = std::env::temp_dir().join(format!("oc_agy_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(home.join(".gemini/antigravity-cli/mcp/plugin_x")).unwrap();
        std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
        std::fs::write(home.join(".gemini/config/mcp_config.json"), r#"{"mcpServers":{"opencut":{},"desktop":{}}}"#).unwrap();
        let s = agy_turn_settings(&home);
        std::fs::remove_dir_all(&home).unwrap();
        assert_eq!(s["permissions"]["allow"], json!(["mcp(opencut/*)"]));
        assert_eq!(s["permissions"]["deny"], json!(["command(*)", "write_file(*)", "mcp(desktop/*)", "mcp(plugin_x/*)"]));
    }

    #[test]
    fn parses_codex_models_cache_and_agy_models_output() {
        let codex_json = r#"{
            "models": [
                {
                    "slug": "gpt-6.3-astra",
                    "display_name": "GPT-6.3-Astra",
                    "visibility": "list",
                    "priority": 1,
                    "default_reasoning_level": "low",
                    "supported_reasoning_levels": [{"effort":"low"},{"effort":"high"},{"effort":"xhigh"}]
                },
                {
                    "slug": "hidden-internal",
                    "display_name": "Hidden",
                    "visibility": "hide",
                    "priority": 0
                }
            ]
        }"#;
        let codex = parse_codex_models_cache(codex_json);
        assert_eq!(codex.len(), 1);
        assert_eq!(codex[0].id, "gpt-6.3-astra");
        assert_eq!(codex[0].efforts, vec!["Low", "High", "XHigh"]);

        let agy_txt = "gemini-4-neon-high\tGemini 4 Neon (High)\ngemini-4-neon-low\tGemini 4 Neon (Low)\n";
        let agy = parse_agy_models_output(agy_txt);
        assert_eq!(agy.len(), 1);
        assert_eq!(agy[0].id, "Gemini 4 Neon");
        assert_eq!(agy[0].efforts, vec!["Low", "High"]);
        assert_eq!(
            agy[0].effort_slugs.get("High").map(String::as_str),
            Some("gemini-4-neon-high")
        );
    }

    #[test]
    fn agent_history_is_capped_per_project_and_injected() {
        let store = opencut_storage::ProjectStore::open_in_memory().expect("mem db");
        for i in 0..8 {
            record_agent_turn(&store, "p1", &format!("需求{i}"), &format!("汇报{i}"));
        }
        record_agent_turn(&store, "p2", "别的工程", "无关");
        let h = load_agent_history(&store, "p1");
        assert_eq!(h.len(), AGENT_HISTORY_TURNS);
        assert_eq!(h.first().unwrap().prompt, "需求2");
        let block = format_agent_history(&h);
        assert!(block.contains("需求7") && !block.contains("别的工程"));
        clear_agent_history(&store, "p1");
        assert!(load_agent_history(&store, "p1").is_empty());
    }

    #[test]
    fn codex_json_events_map_to_messages_and_final_reply() {
        assert_eq!(handle_codex_event(r#"{"type":"turn.started"}"#), None);
        assert_eq!(
            handle_codex_event(r#"{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":"我先读取逐字稿","phase":"commentary"}}"#),
            None
        );
        assert_eq!(
            handle_codex_event(r#"{"type":"item.completed","item":{"id":"i2","type":"agent_message","text":"完成","phase":"final_answer"}}"#).as_deref(),
            Some("完成")
        );
        assert_eq!(handle_codex_event("not json"), None);
    }

    #[test]
    fn agent_rules_text_is_clean() {
        assert!(AGENT_RULES.starts_with("【核心 AI 剪辑规范"));
        assert!(AGENT_RULES.contains("\n1. 口播粗剪"), "续行后不应残留缩进空格");
        assert!(AGENT_RULES.contains("view_timeline_frames({\"cuts\": true})"));
        assert!(!AGENT_RULES.contains("{{"));
        assert!(AGENT_RULES.ends_with("内部 ID 或问题码。\n"));
        assert!(AGENT_RULES.contains("fix_timeline_issues") && AGENT_RULES.contains("\"changes\": true"));
    }
}
