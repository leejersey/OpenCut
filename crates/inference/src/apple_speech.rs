//! macOS 原生离线语音转写运行时（参考 robbietilton/Editroom 方案：Apple `SpeechAnalyzer` + `SpeechTranscriber` + ANE）
//!
//! 优势：
//! - 零外部模型管理、零安装包体积增加（系统级 `AssetInventory` 按语种共享）；
//! - 走 Apple Neural Engine（ANE），速度约 20x 实时速，不抢 GPU；
//! - 原生输出毫秒级单字/词级时间戳，并结合 FFmpeg PCM 解码（完整兼容 `.mkv` / `.webm` 等容器）
//!   与 16kHz PCM 能量收紧，杜绝静音吞噬与时间戳漂移。

use crate::asr_types::{LocalAsrStatus, LocalTranscribeRequest, LocalTranscribeResponse};
use crate::word_segments::{
    split_cjk_words_evenly, tighten_words_with_pcm_energy, words_to_segments_and_cues,
    TranscriptWord,
};
use crate::{InferenceError, InferenceKind, InferenceResult, ModelRuntime};
use async_trait::async_trait;
use opencut_audio_engine::write_wav_i16;
use opencut_media_io::extract_pcm_f32;
use serde::Deserialize;
use std::path::PathBuf;
use std::process::Command;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HelperStatusJson {
    available: bool,
    default_locale: String,
    #[serde(default)]
    supported_locales: Vec<String>,
    #[serde(default)]
    installed_locales: Vec<String>,
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HelperTranscribeJson {
    locale: String,
    #[serde(default)]
    words: Vec<TranscriptWord>,
}

pub struct AppleSpeechRuntime;

impl AppleSpeechRuntime {
    /// 定位编译期或打包随附的原生 Swift 助手 `opencut-apple-asr`
    pub fn find_helper_binary() -> Option<PathBuf> {
        if let Ok(env_bin) = std::env::var("OPENCUT_APPLE_ASR_BIN") {
            let p = PathBuf::from(env_bin);
            if p.is_file() {
                return Some(p);
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let sibling = dir.join("opencut-apple-asr");
                if sibling.is_file() {
                    return Some(sibling);
                }
                // .app/Contents/MacOS/../Resources/opencut-apple-asr
                let res = dir.join("../Resources/opencut-apple-asr");
                if res.is_file() {
                    return Some(res);
                }
            }
        }
        if let Some(compiled) = option_env!("OPENCUT_APPLE_ASR_BIN") {
            let p = PathBuf::from(compiled);
            if p.is_file() {
                return Some(p);
            }
        }
        None
    }

    pub fn status() -> LocalAsrStatus {
        let Some(bin) = Self::find_helper_binary() else {
            return LocalAsrStatus {
                engine: "apple-speech".into(),
                ready: false,
                whisper_bin: None,
                model_path: None,
                vad_model_path: None,
                models_dir: String::new(),
                available_models: Vec::new(),
                supported_locales: Vec::new(),
                installed_locales: Vec::new(),
                backend_hint: "apple-neural-engine".into(),
                setup_hint: Some("未找到 opencut-apple-asr 原生语音助手，请重新构建应用".into()),
            };
        };

        let out = Command::new(&bin).arg("status").output();
        match out {
            Ok(res) if res.status.success() => {
                if let Ok(parsed) = serde_json::from_slice::<HelperStatusJson>(&res.stdout) {
                    return LocalAsrStatus {
                        engine: "apple-speech".into(),
                        ready: parsed.available,
                        whisper_bin: None,
                        model_path: Some(format!("Apple SpeechAnalyzer ({})", parsed.default_locale)),
                        vad_model_path: None,
                        models_dir: "macOS 系统内置语音资产（AssetInventory）".into(),
                        available_models: parsed.installed_locales.clone(),
                        supported_locales: parsed.supported_locales,
                        installed_locales: parsed.installed_locales,
                        backend_hint: "apple-neural-engine (macOS 26)".into(),
                        setup_hint: if parsed.available {
                            None
                        } else {
                            parsed.reason.or_else(|| {
                                Some("Apple 原生离线语音识别需要 macOS 26 或更高版本".into())
                            })
                        },
                    };
                }
            }
            _ => {}
        }

        LocalAsrStatus {
            engine: "apple-speech".into(),
            ready: false,
            whisper_bin: None,
            model_path: None,
            vad_model_path: None,
            models_dir: "macOS 系统内置语音资产（AssetInventory）".into(),
            available_models: Vec::new(),
            supported_locales: Vec::new(),
            installed_locales: Vec::new(),
            backend_hint: "apple-neural-engine (macOS 26)".into(),
            setup_hint: Some(
                "无法检测 Apple SpeechAnalyzer 状态（需要 macOS 26+），可在设置中切换云端 ASR".into(),
            ),
        }
    }

    pub fn transcribe_blocking(req: &LocalTranscribeRequest) -> InferenceResult<LocalTranscribeResponse> {
        let bin = Self::find_helper_binary().ok_or_else(|| {
            InferenceError::Unavailable("未找到 opencut-apple-asr 原生语音助手".into())
        })?;

        let media_path = PathBuf::from(&req.media_path);
        if !media_path.exists() {
            return Err(InferenceError::Execution(format!(
                "媒体文件不存在: {}",
                media_path.display()
            )));
        }

        // 1. 先用 FFmpeg 解码为标准 16kHz mono WAV（彻底突破 AVFoundation 不支持 .mkv/.webm 的限制）
        let pcm = extract_pcm_f32(&media_path, 16_000, 1)
            .map_err(|e| InferenceError::Execution(format!("提取 16kHz 音频失败: {e}")))?;

        let run_id = uuid::Uuid::new_v4().simple().to_string();
        let tmp_dir = std::env::temp_dir().join(format!("opencut_apple_asr_{run_id}"));
        std::fs::create_dir_all(&tmp_dir)
            .map_err(|e| InferenceError::Execution(e.to_string()))?;
        let wav_path = tmp_dir.join("input_16k.wav");
        write_wav_i16(&wav_path, &pcm, 16_000, 1)
            .map_err(|e| InferenceError::Execution(format!("写入临时 WAV 失败: {e}")))?;

        let lang = req
            .language
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("auto");

        // 2. 调用 Apple SpeechAnalyzer 原生助手在 ANE 上离线转写
        let output = Command::new(&bin)
            .args(["transcribe", &wav_path.to_string_lossy(), lang])
            .output()
            .map_err(|e| {
                let _ = std::fs::remove_dir_all(&tmp_dir);
                InferenceError::Execution(format!("启动 Apple 语音助手失败: {e}"))
            })?;

        let _ = std::fs::remove_dir_all(&tmp_dir);

        if !output.status.success() {
            let err_text = String::from_utf8_lossy(&output.stderr).trim().to_string();
            if err_text.contains("macOS 26") || err_text.contains("不支持语言") {
                return Err(InferenceError::Unavailable(err_text));
            }
            return Err(InferenceError::Execution(if err_text.is_empty() {
                format!("Apple SpeechAnalyzer 转写失败（exit={:?}）", output.status.code())
            } else {
                err_text
            }));
        }

        let parsed: HelperTranscribeJson = serde_json::from_slice(&output.stdout).map_err(|e| {
            InferenceError::Execution(format!("解析 Apple SpeechAnalyzer 转写输出失败: {e}"))
        })?;

        // 3. CJK 词团均匀拆分 + 16kHz PCM 能量收紧（消除单字拖尾静音）+ 标点/停顿分段
        let mut words = split_cjk_words_evenly(parsed.words);
        tighten_words_with_pcm_energy(&mut words, &pcm, 16_000);
        let (segments, cues) =
            words_to_segments_and_cues(&words, req.max_chars_per_cue.unwrap_or(24));

        Ok(LocalTranscribeResponse {
            used_backend: "apple-neural-engine".into(),
            model_path: format!("Apple SpeechAnalyzer ({})", parsed.locale),
            segments,
            cues,
        })
    }
}

#[async_trait]
impl ModelRuntime for AppleSpeechRuntime {
    fn kind(&self) -> InferenceKind {
        InferenceKind::Asr
    }

    fn estimate_resident_bytes(&self, _model_file_bytes: u64) -> u64 {
        // 系统级 ANE 服务管理内存，宿主侧常驻开销极小
        128 * 1024 * 1024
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
