//! OpenCut CLI (`occ`) — `occ mcp` stdio <-> Streamable HTTP 桥接、`occ mcp-config` 与 `occ doctor`

use clap::{Parser, Subcommand};
use opencut_mcp_server::{load_or_create_mcp_token, DEFAULT_MCP_PORT};
use opencut_pal::current_platform;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Debug, Parser)]
#[command(name = "occ", version, about = "OpenCut CLI & MCP stdio bridge")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// 启动标准 stdio <-> Streamable HTTP MCP 桥接（对接 Claude Code / Codex / Cursor）
    Mcp {
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        token: Option<String>,
    },
    /// 打印可直接粘贴到 Claude Code / Cursor 的 MCP 配置片段
    McpConfig,
    /// 打印本机平台、GPU 与目录画像
    Doctor,
}

fn resolve_endpoint_and_token(
    url_override: Option<String>,
    port_override: Option<u16>,
    token_override: Option<String>,
) -> anyhow::Result<(String, String)> {
    let paths = current_platform().app_paths()?;
    let port = port_override
        .or_else(|| {
            std::fs::read_to_string(&paths.mcp_port_file)
                .ok()
                .and_then(|s| s.trim().parse::<u16>().ok())
        })
        .unwrap_or(DEFAULT_MCP_PORT);
    let endpoint = url_override.unwrap_or_else(|| format!("http://127.0.0.1:{port}/api/external-mcp/mcp"));
    let token = match token_override {
        Some(t) => t,
        None => load_or_create_mcp_token(&paths.mcp_token_file)?,
    };
    Ok((endpoint, token))
}

async fn run_stdio_bridge(endpoint: String, token: String) -> anyhow::Result<()> {
    let client = reqwest::Client::new();
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    let mut session_id: Option<String> = None;

    eprintln!("[occ mcp] stdio bridge ready -> {endpoint}");

    while let Some(line) = stdin.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut req = client
            .post(&endpoint)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .body(trimmed.to_string());
        if let Some(ref sid) = session_id {
            req = req.header("mcp-session-id", sid);
        }

        match req.send().await {
            Ok(resp) => {
                if let Some(sid) = resp
                    .headers()
                    .get("mcp-session-id")
                    .and_then(|v| v.to_str().ok())
                {
                    session_id = Some(sid.to_string());
                }
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                if status.as_u16() == 202 || body.trim().is_empty() {
                    continue;
                }
                stdout.write_all(body.trim().as_bytes()).await?;
                stdout.write_all(b"\n").await?;
                stdout.flush().await?;
            }
            Err(err) => {
                eprintln!("[occ mcp] 请求 OpenCut 桌面端失败（请确认 OpenCut 已运行）: {err}");
                let fallback = json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32000, "message": format!("无法连接 OpenCut 本地 MCP 服务: {err}") }
                });
                stdout.write_all(fallback.to_string().as_bytes()).await?;
                stdout.write_all(b"\n").await?;
                stdout.flush().await?;
            }
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Mcp { url, port, token } => {
            let (endpoint, tok) = resolve_endpoint_and_token(url, port, token)?;
            run_stdio_bridge(endpoint, tok).await?;
        }
        Commands::McpConfig => {
            let (endpoint, token) = resolve_endpoint_and_token(None, None, None)?;
            let cfg = json!({
                "mcpServers": {
                    "opencut": {
                        "type": "http",
                        "url": endpoint,
                        "headers": {
                            "Authorization": format!("Bearer {token}")
                        }
                    }
                }
            });
            println!("{}", serde_json::to_string_pretty(&cfg)?);
        }
        Commands::Doctor => {
            let platform = current_platform();
            let profile = platform.hardware_profile();
            let paths = platform.app_paths()?;
            println!("OS/Arch: {}/{}", profile.os, profile.arch);
            println!("CPU Cores: {}", profile.cpu_cores);
            println!("GPU Backend: {}", profile.preferred_gpu_backend);
            println!("Data Dir: {}", paths.data_dir.display());
            println!("MCP Port File: {}", paths.mcp_port_file.display());
            println!("MCP Token File: {}", paths.mcp_token_file.display());
        }
    }
    Ok(())
}
