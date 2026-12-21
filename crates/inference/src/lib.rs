//! 本地模型推理调度器与 `ModelRuntime` Trait
//!
//! 一期 Phase 3 落地 `WhisperAsrRuntime`（Sidecar + Silero VAD + `-nlp` + Metal/CPU 回退）；
//! 二期 Epic B 沿同一 Trait 扩展抠像（RMBG/SAM2）、降噪（DeepFilterNet/Demucs）与离线翻译。

pub mod diarize;
pub mod model_download;
pub mod cloud_asr;
pub mod whisper;
pub mod word_segments;

pub use cloud_asr::{
    parse_cloud_asr_json, transcribe_with_settings, AsrSettings, CloudAsrRuntime,
};
pub use whisper::{
    LocalAsrStatus, LocalTranscribeRequest, LocalTranscribeResponse, WhisperAsrRuntime,
};
pub use word_segments::{
    whisper_json_to_words, words_to_segments_and_cues, TranscriptSegment, TranscriptWord,
};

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
