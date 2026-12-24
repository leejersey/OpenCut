//! 本地语音模型一键下载：推荐模型清单、Hugging Face / 国内镜像下载（断点续传）、大小 + SHA256 校验。
//!
//! 用系统自带的 `curl` 下载（`-C -` 续传），不引入额外网络 / TLS 依赖；下载前读取 Hugging Face 返回的
//! `x-linked-size` / `x-linked-etag`（LFS 文件的 SHA256）作为校验依据，先写 `.part` 文件，校验通过后改名。

use serde::Serialize;
use std::path::{Path, PathBuf};
use opencut_pal::command;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSpec {
    pub id: &'static str,
    /// Hugging Face 仓库
    pub repo: &'static str,
    pub file: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    /// 大致大小（MB），实际以服务器返回为准
    pub size_mb: u32,
    /// asr = 语音识别模型；vad = 语音活动检测（过滤静音，减少胡乱识别）
    pub kind: &'static str,
    pub recommended: bool,
}

pub const CATALOG: &[ModelSpec] = &[
    ModelSpec {
        id: "large-v3-turbo-q5_0",
        repo: "ggerganov/whisper.cpp",
        file: "ggml-large-v3-turbo-q5_0.bin",
        label: "Large v3 Turbo（量化）",
        description: "中文准确度高、速度快，口播推荐",
        size_mb: 547,
        kind: "asr",
        recommended: true,
    },
    ModelSpec {
        id: "large-v3-turbo",
        repo: "ggerganov/whisper.cpp",
        file: "ggml-large-v3-turbo.bin",
        label: "Large v3 Turbo（完整精度）",
        description: "精度略高于量化版，占用更大",
        size_mb: 1549,
        kind: "asr",
        recommended: false,
    },
    ModelSpec {
        id: "small",
        repo: "ggerganov/whisper.cpp",
        file: "ggml-small.bin",
        label: "Small",
        description: "体积与速度折中，准确度一般",
        size_mb: 465,
        kind: "asr",
        recommended: false,
    },
    ModelSpec {
        id: "base",
        repo: "ggerganov/whisper.cpp",
        file: "ggml-base.bin",
        label: "Base",
        description: "最快，适合先试用，中文错字较多",
        size_mb: 141,
        kind: "asr",
        recommended: false,
    },
    ModelSpec {
        id: "silero-vad",
        repo: "ggml-org/whisper-vad",
        file: "ggml-silero-v5.1.2.bin",
        label: "Silero VAD",
        description: "语音活动检测：跳过静音段，减少静音处的胡乱识别（建议一起下载）",
        size_mb: 1,
        kind: "vad",
        recommended: true,
    },
];

pub fn find_spec(id: &str) -> Option<&'static ModelSpec> {
    CATALOG.iter().find(|m| m.id == id)
}

/// 下载源：`hf` = Hugging Face 官方；`mirror` = hf-mirror.com 国内镜像
pub fn model_url(spec: &ModelSpec, source: &str) -> String {
    let host = if source == "mirror" { "hf-mirror.com" } else { "huggingface.co" };
    format!("https://{host}/{}/resolve/main/{}", spec.repo, spec.file)
}

/// 模型挑选优先级：文件名越靠前越好（多个模型并存时默认用最好的）
pub fn model_rank(file_name: &str) -> usize {
    const ORDER: &[&str] = &["large-v3-turbo", "large-v3", "large", "medium", "small", "base", "tiny"];
    ORDER.iter().position(|k| file_name.contains(k)).unwrap_or(ORDER.len())
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RemoteInfo {
    pub size: Option<u64>,
    pub sha256: Option<String>,
}

/// 从 `curl -sIL` 的多段响应头中取文件大小与 SHA256（优先 Hugging Face 的 x-linked-*，否则取最终 content-length）
pub fn parse_remote_headers(raw: &str) -> RemoteInfo {
    let mut info = RemoteInfo::default();
    let mut last_len: Option<u64> = None;
    for line in raw.lines() {
        let Some((k, v)) = line.split_once(':') else { continue };
        let k = k.trim().to_ascii_lowercase();
        let v = v.trim().trim_matches('"');
        match k.as_str() {
            "x-linked-size" => info.size = v.parse().ok(),
            "x-linked-etag" if v.len() == 64 && v.chars().all(|c| c.is_ascii_hexdigit()) => {
                info.sha256 = Some(v.to_ascii_lowercase())
            }
            "content-length" => last_len = v.parse().ok(),
            _ => {}
        }
    }
    if info.size.is_none() {
        info.size = last_len.filter(|n| *n > 4096);
    }
    info
}

pub fn probe_remote(url: &str) -> Result<RemoteInfo, String> {
    let out = command("curl")
        .args(["-sIL", "--max-time", "20", url])
        .output()
        .map_err(|e| format!("无法运行 curl: {e}"))?;
    if !out.status.success() {
        return Err("连接下载服务器失败，请检查网络或换一个下载源".into());
    }
    Ok(parse_remote_headers(&String::from_utf8_lossy(&out.stdout)))
}

fn sha256_file(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = vec![0; 1 << 20];
    loop {
        match std::io::Read::read(&mut file, &mut buf).ok()? {
            0 => break,
            n => hasher.update(&buf[..n]),
        }
    }
    Some(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgress {
    pub id: String,
    /// probing | downloading | verifying | done | error | cancelled
    pub phase: String,
    pub received: u64,
    pub total: Option<u64>,
    pub message: Option<String>,
}

/// 下载模型到 `dir`（已存在且校验通过则直接返回）。`cancel` 置位时中止（保留 .part 以便续传）。
pub fn download_model<F>(spec: &ModelSpec, source: &str, dir: &Path, cancel: &AtomicBool, mut on_progress: F) -> Result<PathBuf, String>
where
    F: FnMut(DownloadProgress),
{
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let dest = dir.join(spec.file);
    let part = dir.join(format!("{}.part", spec.file));
    let report = |phase: &str, received: u64, total: Option<u64>, message: Option<String>| DownloadProgress {
        id: spec.id.to_string(),
        phase: phase.to_string(),
        received,
        total,
        message,
    };
    on_progress(report("probing", 0, None, None));
    let url = model_url(spec, source);
    let remote = probe_remote(&url)?;
    if dest.is_file() && remote.size.is_some_and(|s| std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0) == s) {
        on_progress(report("done", remote.size.unwrap_or(0), remote.size, None));
        return Ok(dest);
    }
    // 服务器上的文件变了（大小不同）时旧的 .part 不能续传
    if let (Some(total), Ok(meta)) = (remote.size, std::fs::metadata(&part)) {
        if meta.len() > total {
            let _ = std::fs::remove_file(&part);
        }
    }
    let mut child = command("curl")
        .args(["-L", "--fail", "-sS", "-C", "-", "--retry", "3", "--connect-timeout", "20", "-o"])
        .arg(&part)
        .arg(&url)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("无法运行 curl: {e}"))?;
    let status = loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            let got = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            on_progress(report("cancelled", got, remote.size, Some("已取消（再次下载会从断点继续）".into())));
            return Err("已取消".into());
        }
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st;
        }
        let got = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        on_progress(report("downloading", got, remote.size, None));
        std::thread::sleep(Duration::from_millis(400));
    };
    let got = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    // curl 22 = 416：.part 已完整（续传时服务器无更多内容）
    let complete = remote.size.is_some_and(|s| got == s);
    if !status.success() && !complete {
        let mut err = String::new();
        if let Some(mut e) = child.stderr.take() {
            use std::io::Read;
            let _ = e.read_to_string(&mut err);
        }
        let msg = format!("下载中断：{}（再次下载会从断点继续）", err.trim().lines().last().unwrap_or("网络错误"));
        on_progress(report("error", got, remote.size, Some(msg.clone())));
        return Err(msg);
    }
    if let Some(total) = remote.size {
        if got != total {
            let msg = format!("文件大小不对（{got} / {total} 字节），请重新下载");
            on_progress(report("error", got, remote.size, Some(msg.clone())));
            return Err(msg);
        }
    }
    if let Some(want) = &remote.sha256 {
        on_progress(report("verifying", got, remote.size, None));
        if sha256_file(&part).as_deref() != Some(want.as_str()) {
            let _ = std::fs::remove_file(&part);
            let msg = "文件校验失败（内容损坏），已删除，请重新下载".to_string();
            on_progress(report("error", 0, remote.size, Some(msg.clone())));
            return Err(msg);
        }
    }
    opencut_pal::replace_file(&part, &dest).map_err(|e| e.to_string())?;
    on_progress(report("done", got, remote.size, None));
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hugging_face_redirect_headers() {
        let raw = "HTTP/2 302 \r\ncontent-length: 1211\r\nx-linked-size: 574041195\r\nx-linked-etag: \"394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2\"\r\n\r\nHTTP/2 200 \r\ncontent-length: 574041195\r\n";
        let info = parse_remote_headers(raw);
        assert_eq!(info.size, Some(574041195));
        assert_eq!(info.sha256.as_deref(), Some("394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2"));
        // 没有 x-linked-* 时取最终 content-length，普通 etag 不当作 SHA256
        let plain = parse_remote_headers("HTTP/2 200\r\netag: \"abc\"\r\ncontent-length: 885098\r\n");
        assert_eq!(plain, RemoteInfo { size: Some(885098), sha256: None });
    }

    #[test]
    fn urls_and_ranking() {
        let spec = find_spec("large-v3-turbo-q5_0").unwrap();
        assert_eq!(model_url(spec, "mirror"), "https://hf-mirror.com/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin");
        assert!(model_rank("ggml-large-v3-turbo-q5_0.bin") < model_rank("ggml-base.bin"));
        assert!(model_rank("ggml-small.bin") < model_rank("ggml-tiny.bin"));
    }

    /// 联网测试（手动运行：cargo test -p opencut-inference -- --ignored real_download）
    #[test]
    #[ignore]
    fn real_download_resumes_and_verifies() {
        let dir = std::env::temp_dir().join(format!("oc_model_dl_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let spec = find_spec("silero-vad").unwrap();
        let cancel = AtomicBool::new(false);
        let path = download_model(spec, "hf", &dir, &cancel, |_| {}).expect("首次下载");
        let full = std::fs::read(&path).unwrap();
        // 模拟中断：只留前一半作为 .part，再次下载应续传并通过 SHA256 校验
        std::fs::remove_file(&path).unwrap();
        std::fs::write(dir.join(format!("{}.part", spec.file)), &full[..full.len() / 2]).unwrap();
        let mut phases = Vec::new();
        let again = download_model(spec, "mirror", &dir, &cancel, |p| phases.push(p.phase)).expect("续传");
        assert_eq!(std::fs::read(&again).unwrap(), full);
        assert!(phases.contains(&"verifying".to_string()) && phases.last().map(String::as_str) == Some("done"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
