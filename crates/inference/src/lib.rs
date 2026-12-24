//! 本地模型推理调度器与 `ModelRuntime` Trait
//!
//! - macOS：采用 Apple 原生 `SpeechAnalyzer` / `SpeechTranscriber`（ANE 硬件加速，系统内置零下载）；
//! - Windows / 其他平台：沿用 `WhisperAsrRuntime`（Sidecar + Silero VAD + GGML 模型下载）。

#[cfg(target_os = "macos")]
pub mod apple_speech;
pub mod asr_types;
pub mod cloud_asr;
pub mod diarize;
#[cfg(not(target_os = "macos"))]
pub mod model_download;
#[cfg(not(target_os = "macos"))]
pub mod whisper;
pub mod word_segments;

#[cfg(target_os = "macos")]
pub use apple_speech::AppleSpeechRuntime;
pub use asr_types::{LocalAsrStatus, LocalTranscribeRequest, LocalTranscribeResponse};
pub use cloud_asr::{
    parse_cloud_asr_json, transcribe_with_settings, AsrSettings, CloudAsrRuntime,
};
#[cfg(not(target_os = "macos"))]
pub use whisper::WhisperAsrRuntime;
pub use word_segments::{
    whisper_json_to_words, words_to_segments_and_cues, TranscriptSegment, TranscriptWord,
};

/// 查询当前平台的本地离线 ASR 就绪状态（macOS: Apple SpeechAnalyzer；Windows/Linux: Whisper）
pub fn local_asr_status() -> LocalAsrStatus {
    #[cfg(target_os = "macos")]
    {
        AppleSpeechRuntime::status()
    }
    #[cfg(not(target_os = "macos"))]
    {
        WhisperAsrRuntime::status()
    }
}

/// 用本平台的离线引擎转写（macOS: Apple SpeechAnalyzer；Windows / Linux: Whisper）
pub fn transcribe_local(req: &LocalTranscribeRequest) -> InferenceResult<LocalTranscribeResponse> {
    #[cfg(target_os = "macos")]
    {
        AppleSpeechRuntime::transcribe_blocking(req)
    }
    #[cfg(not(target_os = "macos"))]
    {
        WhisperAsrRuntime::transcribe_blocking(req)
    }
}

use async_trait::async_trait;
use opencut_pal::HardwareProfile;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use thiserror::Error;
use tokio::sync::Semaphore;

pub const MIN_RESIDENCY_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB
pub const MAX_RESIDENCY_BYTES: u64 = 4 * 1024 * 1024 * 1024; // 4 GiB

#[derive(Debug, Error)]
pub enum InferenceError {
    #[error("本地模型未安装或不可用: {0}")]
    Unavailable(String),
    #[error("推理任务已取消")]
    Cancelled,
    #[error("推理执行失败: {0}")]
    Execution(String),
}

pub type InferenceResult<T> = Result<T, InferenceError>;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum InferenceKind {
    Asr,
    Matting,
    Denoise,
    Translate,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InferenceBudget {
    pub max_concurrency: usize,
    pub max_resident_bytes: u64,
}

impl InferenceBudget {
    /// 参考 OpenChatCut 生产策略：限制为物理内存 25%，钳制在 [1 GiB, 4 GiB]
    pub fn from_hardware(hw: &HardwareProfile) -> Self {
        let quarter = hw.total_memory_bytes / 4;
        Self {
            max_concurrency: 4,
            max_resident_bytes: quarter.clamp(MIN_RESIDENCY_BYTES, MAX_RESIDENCY_BYTES),
        }
    }
}

#[async_trait]
pub trait ModelRuntime: Send + Sync {
    fn kind(&self) -> InferenceKind;
    fn estimate_resident_bytes(&self, model_file_bytes: u64) -> u64;
    async fn execute(&self, payload: serde_json::Value) -> InferenceResult<serde_json::Value>;
    async fn evict(&self) -> InferenceResult<()>;
}

/// 统一推理并发与内存预算调度器
pub struct InferenceScheduler {
    budget: InferenceBudget,
    permits: Arc<Semaphore>,
}

impl InferenceScheduler {
    pub fn from_hardware(hw: &HardwareProfile) -> Self {
        let budget = InferenceBudget::from_hardware(hw);
        let permits = Arc::new(Semaphore::new(budget.max_concurrency.max(1)));
        Self { budget, permits }
    }

    pub fn budget(&self) -> &InferenceBudget {
        &self.budget
    }

    pub async fn run_runtime<R: ModelRuntime>(
        &self,
        runtime: &R,
        payload: serde_json::Value,
    ) -> InferenceResult<serde_json::Value> {
        let _permit = self
            .permits
            .acquire()
            .await
            .map_err(|_| InferenceError::Cancelled)?;
        runtime.execute(payload).await
    }
}
