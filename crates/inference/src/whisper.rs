//! 一期 `whisper.cpp` 本地离线转写运行时（Sidecar 独立进程模式 + Silero VAD + `-nlp` + Metal/CPU 回退）

use crate::word_segments::{
    whisper_json_to_words, words_to_segments_and_cues, TranscriptSegment, WhisperJsonOutput,
};
use crate::{InferenceError, InferenceKind, InferenceResult, ModelRuntime};
use async_trait::async_trait;
use opencut_audio_engine::write_wav_i16;
use opencut_core::CaptionCue;
use opencut_media_io::extract_pcm_f32;
use opencut_pal::current_platform;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalAsrStatus {
    pub ready: bool,
    pub whisper_bin: Option<String>,
    pub model_path: Option<String>,
    pub vad_model_path: Option<String>,
    pub models_dir: String,
    pub available_models: Vec<String>,
    pub backend_hint: String,
    pub setup_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalTranscribeRequest {
    pub media_path: String,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub model_path: Option<String>,
    #[serde(default)]
    pub max_chars_per_cue: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalTranscribeResponse {
    pub used_backend: String,
    pub model_path: String,
    pub segments: Vec<TranscriptSegment>,
    pub cues: Vec<CaptionCue>,
}

pub struct WhisperAsrRuntime;

impl WhisperAsrRuntime {
    pub fn find_whisper_binary() -> Option<PathBuf> {
        if let Ok(env_bin) = std::env::var("OPENCUT_WHISPER_BIN") {
            let p = PathBuf::from(env_bin);
            if p.exists() {
                return Some(p);
            }
        }
        if let Ok(paths) = current_platform().app_paths() {
            let local = paths.data_dir.join("bin").join("whisper-cli");
            if local.exists() {
                return Some(local);
            }
        }
        for name in ["whisper-cli", "whisper-cpp", "main"] {
            if let Ok(out) = Command::new("which").arg(name).output() {
                if out.status.success() {
                    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if !s.is_empty() && name != "main" {
                        return Some(PathBuf::from(s));
                    }
                }
            }
        }
        None
    }

    pub fn list_ggml_models(models_dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(models_dir) else {
            return out;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name.ends_with(".bin") && !name.contains("silero") && p.is_file() {
                out.push(p);
            }
        }
        // 最好的模型排在前面（未指定模型时默认使用第一个）
        out.sort_by_key(|p| {
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
            (crate::model_download::model_rank(&name), name)
        });
        out
    }

    pub fn find_silero_vad_model(models_dir: &Path) -> Option<PathBuf> {
        let Ok(rd) = std::fs::read_dir(models_dir) else {
            return None;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                if name.contains("silero") && name.ends_with(".bin") && p.is_file() {
                    return Some(p);
                }
            }
        }
        None
    }

    pub fn status() -> LocalAsrStatus {
        let platform = current_platform();
        let hw = platform.hardware_profile();
        let paths = platform.app_paths().ok();
        let models_dir = paths
            .as_ref()
            .map(|p| p.models_dir.clone())
            .unwrap_or_else(|| PathBuf::from("~/.opencut/models"));

        let whisper_bin = Self::find_whisper_binary();
        let models = Self::list_ggml_models(&models_dir);
        let vad_model = Self::find_silero_vad_model(&models_dir);
        let ready = whisper_bin.is_some() && !models.is_empty();

        let setup_hint = if ready {
            None
        } else if whisper_bin.is_none() {
            Some("未检测到 whisper-cli，可运行 `node scripts/sync-whisper-cli.mjs` 一键构建 macOS Metal 版".into())
        } else {
            Some("还没有语音识别模型：在下方一键下载（推荐 Large v3 Turbo 量化版 + Silero VAD）".into())
        };

        LocalAsrStatus {
            ready,
            whisper_bin: whisper_bin.map(|p| p.to_string_lossy().to_string()),
            model_path: models.first().map(|p| p.to_string_lossy().to_string()),
            vad_model_path: vad_model.map(|p| p.to_string_lossy().to_string()),
            models_dir: models_dir.to_string_lossy().to_string(),
            available_models: models
                .into_iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect(),
            backend_hint: hw.preferred_inference_backend,
            setup_hint,
        }
    }

    pub fn transcribe_blocking(req: &LocalTranscribeRequest) -> InferenceResult<LocalTranscribeResponse> {
        let status = Self::status();
        let bin = status
            .whisper_bin
            .map(PathBuf::from)
            .ok_or_else(|| InferenceError::Unavailable(status.setup_hint.clone().unwrap_or_default()))?;

        let model_path = req
            .model_path
            .as_ref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| status.model_path.map(PathBuf::from))
            .ok_or_else(|| {
                InferenceError::Unavailable(format!(
                    "未找到 GGML 语音模型，请将模型放入 {}",
                    status.models_dir
                ))
            })?;

        if !model_path.exists() {
            return Err(InferenceError::Unavailable(format!(
                "模型文件不存在: {}",
                model_path.display()
            )));
        }

        let media_path = PathBuf::from(&req.media_path);
        if !media_path.exists() {
            return Err(InferenceError::Execution(format!(
                "媒体文件不存在: {}",
                media_path.display()
            )));
        }

        // 1. 强制使用 file: 协议提取 16kHz mono PCM 并落盘 16-bit WAV（规避 MP4 moov 尾部失帧）
        let pcm = extract_pcm_f32(&media_path, 16_000, 1)
            .map_err(|e| InferenceError::Execution(format!("提取 16kHz 音频失败: {e}")))?;

        let run_id = uuid::Uuid::new_v4().simple().to_string();
        let tmp_dir = std::env::temp_dir().join(format!("opencut_asr_{run_id}"));
        std::fs::create_dir_all(&tmp_dir)
            .map_err(|e| InferenceError::Execution(e.to_string()))?;
        let wav_path = tmp_dir.join("input_16k.wav");
        let out_prefix = tmp_dir.join("transcript");
        let json_path = tmp_dir.join("transcript.json");

        write_wav_i16(&wav_path, &pcm, 16_000, 1)
            .map_err(|e| InferenceError::Execution(format!("写入临时 WAV 失败: {e}")))?;

        let lang = req
            .language
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("auto");

        let run_cli = |use_cpu_fallback: bool, use_vad: bool| -> std::io::Result<std::process::Output> {
            let mut cmd = Command::new(&bin);
            cmd.args([
                "-m",
                &model_path.to_string_lossy(),
                "-f",
                &wav_path.to_string_lossy(),
                "-t",
                "8",
                "-l",
                lang,
                "-ml",
                "20",
                "-sow",
                "-ojf",
                "-nt",
                "-nlp", // 规避 whisper.cpp v1.9.2 全静音段 segfault
                "-of",
                &out_prefix.to_string_lossy(),
            ]);
            if use_cpu_fallback {
                cmd.arg("-ng");
            }
            if use_vad {
                if let Some(ref vad) = status.vad_model_path {
                    cmd.args(["--vad", "-vm", vad]);
                }
            }
            cmd.output()
        };

        let mut used_backend = status.backend_hint.clone();
        let has_vad = status.vad_model_path.is_some();
        let mut output = run_cli(false, has_vad)
            .map_err(|e| InferenceError::Execution(format!("启动 whisper-cli 失败: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            // 若旧版 CLI 不认 --vad，降级无 VAD 重试
            if has_vad && stderr.contains("unknown argument") {
                output = run_cli(false, false)
                    .map_err(|e| InferenceError::Execution(e.to_string()))?;
            }
            // 若 Metal GPU 初始化失败，自动加 -ng 回退 CPU
            if !output.status.success() {
                used_backend = "native-cpu-fallback".into();
                output = run_cli(true, false)
                    .map_err(|e| InferenceError::Execution(e.to_string()))?;
            }
        }

        if !output.status.success() {
            let err_text = String::from_utf8_lossy(&output.stderr).to_string();
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err(InferenceError::Execution(format!(
                "whisper-cli 转写失败: {err_text}"
            )));
        }

        let raw_json = std::fs::read_to_string(&json_path)
            .map_err(|e| InferenceError::Execution(format!("读取转写 JSON 失败: {e}")))?;
        let _ = std::fs::remove_dir_all(&tmp_dir);

        let parsed: WhisperJsonOutput = serde_json::from_str(&raw_json)
            .map_err(|e| InferenceError::Execution(format!("解析转写 JSON 失败: {e}")))?;
        let words = whisper_json_to_words(&parsed);
        let (segments, cues) =
            words_to_segments_and_cues(&words, req.max_chars_per_cue.unwrap_or(24));

        Ok(LocalTranscribeResponse {
            used_backend,
            model_path: model_path.to_string_lossy().to_string(),
            segments,
            cues,
        })
    }
}

#[async_trait]
impl ModelRuntime for WhisperAsrRuntime {
    fn kind(&self) -> InferenceKind {
        InferenceKind::Asr
    }

    /// 参考 OpenChatCut 生产估算公式：max(512 MiB, ggml_bytes * 3 + 256 MiB)
    fn estimate_resident_bytes(&self, model_file_bytes: u64) -> u64 {
        let min_bytes = 512 * 1024 * 1024;
        let est = model_file_bytes
            .saturating_mul(3)
            .saturating_add(256 * 1024 * 1024);
        est.max(min_bytes)
    }

    async fn execute(&self, payload: serde_json::Value) -> InferenceResult<serde_json::Value> {
        let req: LocalTranscribeRequest = serde_json::from_value(payload)
            .map_err(|e| InferenceError::Execution(format!("非法转写请求参数: {e}")))?;
        let resp = tokio::task::spawn_blocking(move || Self::transcribe_blocking(&req))
            .await
            .map_err(|e| InferenceError::Execution(e.to_string()))??;
        serde_json::to_value(resp).map_err(|e| InferenceError::Execution(e.to_string()))
    }

    async fn evict(&self) -> InferenceResult<()> {
        Ok(())
    }
}
