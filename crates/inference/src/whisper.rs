//! 一期 `whisper.cpp` 本地离线转写运行时（Sidecar 独立进程模式 + Silero VAD + `-nlp` + Metal/CPU 回退）

use crate::asr_types::{LocalAsrStatus, LocalTranscribeRequest, LocalTranscribeResponse};
use crate::word_segments::{
    parse_vad_time_map_from_stderr, remap_vad_token_offsets, tighten_words_with_pcm_energy,
    whisper_json_to_words, words_to_segments_and_cues, WhisperJsonOutput,
};
use crate::{InferenceError, InferenceKind, InferenceResult, ModelRuntime};
use async_trait::async_trait;
use opencut_audio_engine::write_wav_i16;
use opencut_media_io::extract_pcm_f32;
use opencut_pal::current_platform;
use opencut_pal::process::{find_executable, path_dirs};
use std::path::{Path, PathBuf};
use opencut_pal::command;

pub struct WhisperAsrRuntime;

impl WhisperAsrRuntime {
    pub fn find_whisper_binary() -> Option<PathBuf> {
        if let Ok(env_bin) = std::env::var("OPENCUT_WHISPER_BIN") {
            let p = PathBuf::from(env_bin);
            if p.exists() {
                return Some(p);
            }
        }
        // 用户自己装的（可能是显卡加速版）优先于随应用打包的
        let user_dir = current_platform().app_paths().ok().map(|p| p.data_dir.join("bin"));
        user_dir
            .and_then(|dir| find_executable("whisper-cli", [dir]))
            .or_else(|| opencut_media_io::bundled_binary("whisper-cli"))
            .or_else(|| ["whisper-cli", "whisper-cpp"].iter().find_map(|name| find_executable(name, path_dirs())))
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
            Some("缺少语音识别程序 whisper-cli，请重新安装应用".into())
        } else {
            Some("还没有语音识别模型：在下方一键下载（推荐 Large v3 Turbo 量化版 + Silero VAD）".into())
        };

        LocalAsrStatus {
            engine: "whisper".into(),
            ready,
            whisper_bin: whisper_bin.map(|p| p.to_string_lossy().to_string()),
            model_path: models.first().map(|p| p.to_string_lossy().to_string()),
            vad_model_path: vad_model.map(|p| p.to_string_lossy().to_string()),
            models_dir: models_dir.to_string_lossy().to_string(),
            available_models: models
                .into_iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect(),
            supported_locales: Vec::new(),
            installed_locales: Vec::new(),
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
        let json_path = tmp_dir.join("transcript.json");

        write_wav_i16(&wav_path, &pcm, 16_000, 1)
            .map_err(|e| InferenceError::Execution(format!("写入临时 WAV 失败: {e}")))?;

        // whisper 只认两位语言代码：zh_CN / zh-Hans → zh
        let lang = req.language.as_deref().unwrap_or("").split(['-', '_']).next().unwrap_or("").trim().to_ascii_lowercase();
        let lang = if lang.is_empty() { "auto".to_string() } else { lang };
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8).to_string();

        let run_cli = |use_cpu_fallback: bool, use_vad: bool, suppress_nst: bool| -> std::io::Result<std::process::Output> {
            let mut cmd = command(&bin);
            cmd.args([
                "-m",
                &model_path.to_string_lossy(),
                "-f",
                "input_16k.wav",
                "-t",
                &threads,
                "-l",
                &lang,
                "-ml",
                "20",
                "-sow",
                "-ojf",
                "-of",
                "transcript",
            ]);
            // 输入输出用相对文件名：Windows 用户名含中文时，whisper-cli 打不开完整路径
            cmd.current_dir(&tmp_dir);
            if suppress_nst {
                cmd.arg("-sns");
            }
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
        let mut output = run_cli(false, has_vad, true)
            .map_err(|e| InferenceError::Execution(format!("启动 whisper-cli 失败: {e}")))?;

        // 注意：部分版本 whisper-cli（如 1.9.4）在遇到未知参数时会打印 usage 并返回 exit 0 且不生成 JSON，
        // 因此必须同时校验退出码与输出文件存在性。
        if !(output.status.success() && json_path.exists()) {
            // 兼容旧版 CLI（不支持 --vad 或 -sns），逐级降级重试
            output = run_cli(false, false, false)
                .map_err(|e| InferenceError::Execution(e.to_string()))?;
            // 若 GPU 初始化失败或异常退出，自动加 -ng 回退 CPU
            if !(output.status.success() && json_path.exists()) {
                used_backend = "native-cpu-fallback".into();
                output = run_cli(true, false, false)
                    .map_err(|e| InferenceError::Execution(e.to_string()))?;
            }
        }

        if !(output.status.success() && json_path.exists()) {
            let err_text = String::from_utf8_lossy(&output.stderr);
            let err_brief: String = err_text
                .lines()
                .filter(|l| !l.trim().is_empty())
                .take(8)
                .collect::<Vec<_>>()
                .join(" | ");
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err(InferenceError::Execution(format!(
                "whisper-cli 转写失败（exit={:?}）: {}",
                output.status.code(),
                if err_brief.is_empty() { "未生成转写 JSON 文件".to_string() } else { err_brief }
            )));
        }

        let raw_stderr = String::from_utf8_lossy(&output.stderr);
        let vad_map = parse_vad_time_map_from_stderr(&raw_stderr);

        let raw_json = std::fs::read_to_string(&json_path)
            .map_err(|e| InferenceError::Execution(format!("读取转写 JSON 失败: {e}")))?;
        let _ = std::fs::remove_dir_all(&tmp_dir);

        let mut parsed: WhisperJsonOutput = serde_json::from_str(&raw_json)
            .map_err(|e| InferenceError::Execution(format!("解析转写 JSON 失败: {e}")))?;
        // 修复 whisper.cpp --vad -ojf 上游 Bug：把停留在 VAD 压缩坐标系的 tokens[].offsets 精确还原回原片时间轴
        remap_vad_token_offsets(&mut parsed, &vad_map);
        let mut words = whisper_json_to_words(&parsed);
        // 用真实 16kHz PCM 能量包络收紧被 Whisper 吞入长静音的异常词时间戳，
        // 避免无 VAD 时出现单个字占数秒、整段空白被隐藏的现象
        tighten_words_with_pcm_energy(&mut words, &pcm, 16_000);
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 真跑一次识别：装好 whisper-cli 与模型后，用 `OPENCUT_WHISPER_TEST_AUDIO` 指定一段中文录音
    #[test]
    fn transcribes_real_speech() {
        let Ok(audio) = std::env::var("OPENCUT_WHISPER_TEST_AUDIO") else { return };
        let got = WhisperAsrRuntime::transcribe_blocking(&LocalTranscribeRequest {
            media_path: audio,
            language: Some("zh_CN".into()),
            model_path: None,
            max_chars_per_cue: None,
        })
        .unwrap();
        let text: String = got.segments.iter().map(|s| s.text.as_str()).collect();
        println!("{} | {text}", got.used_backend);
        assert!(text.contains("今天"), "{text}");
        let words: Vec<_> = got.segments.iter().flat_map(|s| &s.words).collect();
        assert!(words.len() > 5 && words.windows(2).all(|w| w[0].start_ms <= w[1].start_ms));
    }
}
