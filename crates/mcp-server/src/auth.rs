//! MCP 鉴权 Token 与端口亲和持久化（对齐 OpenChatCut `~/.opencut/mcp-{token,port}` 规范）

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use std::net::SocketAddr;
use std::path::Path;
use tokio::net::TcpListener;

pub const DEFAULT_MCP_PORT: u16 = 5199;

/// 常量时间字节比对，避免 Bearer Token 时序侧信道泄漏
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// 读取或原子创建 43 字符随机 MCP Bearer Token（Unix 0600 权限）
pub fn load_or_create_mcp_token(token_file: &Path) -> std::io::Result<String> {
    if let Ok(env_token) = std::env::var("OPENCUT_MCP_TOKEN") {
        let trimmed = env_token.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }

    if let Ok(existing) = std::fs::read_to_string(token_file) {
        let trimmed = existing.trim();
        if trimmed.len() >= 16 {
            return Ok(trimmed.to_string());
        }
    }

    if let Some(parent) = token_file.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let mut raw = [0_u8; 32];
    raw[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    raw[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    let token = URL_SAFE_NO_PAD.encode(raw);

    std::fs::write(token_file, format!("{token}\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(token_file, std::fs::Permissions::from_mode(0o600));
    }
    Ok(token)
}

/// 端口亲和监听：优先上次记忆端口 -> 经典 5199 -> 随机可用环回端口，并写回端口文件
pub async fn bind_affinity_listener(port_file: &Path) -> std::io::Result<(TcpListener, u16)> {
    let mut candidates = Vec::new();
    if let Ok(raw) = std::fs::read_to_string(port_file) {
        if let Ok(port) = raw.trim().parse::<u16>() {
            if port >= 1024 {
                candidates.push(port);
            }
        }
    }
    if !candidates.contains(&DEFAULT_MCP_PORT) {
        candidates.push(DEFAULT_MCP_PORT);
    }
    candidates.push(0);

    for port in candidates {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        if let Ok(listener) = TcpListener::bind(addr).await {
            let actual_port = listener.local_addr()?.port();
            if let Some(parent) = port_file.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(port_file, format!("{actual_port}\n"));
            return Ok((listener, actual_port));
        }
    }

    Err(std::io::Error::new(
        std::io::ErrorKind::AddrInUse,
        "无法在 127.0.0.1 上绑定任何可用 MCP 端口",
    ))
}
