//! 跨平台本地 ASR 共用请求、响应与状态定义
//!
//! - macOS：由 `AppleSpeechRuntime`（Apple SpeechAnalyzer / ANE）实现
//! - Windows / 其他平台：由 `WhisperAsrRuntime`（whisper.cpp + GGML）实现

use crate::word_segments::TranscriptSegment;
use opencut_core::CaptionCue;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalAsrStatus {
    /// 当前平台的本地引擎标识：`"apple-speech"`（macOS）或 `"whisper"`（Windows/Linux）
    pub engine: String,
    pub ready: bool,
    pub whisper_bin: Option<String>,
    pub model_path: Option<String>,
    pub vad_model_path: Option<String>,
    pub models_dir: String,
    pub available_models: Vec<String>,
    /// macOS Apple SpeechAnalyzer 支持的离线语种列表（如 `zh_CN`, `en_US`）
    #[serde(default)]
    pub supported_locales: Vec<String>,
    /// macOS 本机已预装/已下载的离线语种列表
    #[serde(default)]
    pub installed_locales: Vec<String>,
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
