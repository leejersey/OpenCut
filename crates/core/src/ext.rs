//! 二期 6 大 Epic 稳定扩展契约（一期定义接口，二期零破坏接入）

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::project::{ProjectDoc, TimelineTransaction};

#[derive(Debug, Error)]
pub enum ExtError {
    #[error("该扩展能力属于二期规划，尚未启用: {0}")]
    NotImplemented(&'static str),
    #[error("冲突或校验失败: {0}")]
    Conflict(String),
    #[error("内部错误: {0}")]
    Internal(String),
}

pub type ExtResult<T> = Result<T, ExtError>;

/// Epic A: 多 Agent 并发剪辑轨道锁与分支合并契约
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackLease {
    pub lease_id: String,
    pub agent_id: String,
    pub track_ids: Vec<String>,
    pub expires_at_ms: i64,
}

#[async_trait]
pub trait TimelineLockManager: Send + Sync {
    async fn acquire_tracks(&self, agent_id: &str, track_ids: &[String]) -> ExtResult<TrackLease>;
    async fn release_lease(&self, lease_id: &str) -> ExtResult<()>;
    async fn merge_transaction(
        &self,
        doc: &ProjectDoc,
        tx: &TimelineTransaction,
    ) -> ExtResult<ProjectDoc>;
}

/// Epic A: Agent 改完自查再汇报（规则校验 + VLM 抽帧验收）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectionIssue {
    pub severity: String,
    pub code: String,
    pub message: String,
    pub frame: Option<i64>,
}

#[async_trait]
pub trait EditInspector: Send + Sync {
    async fn inspect(&self, doc: &ProjectDoc) -> ExtResult<Vec<InspectionIssue>>;
}

/// Epic A: 双向 MCP（内置 Agent 挂载外部 MCP 工具）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalMcpServerConfig {
    pub id: String,
    pub name: String,
    pub transport: String,
    pub endpoint: String,
    pub enabled: bool,
}

#[async_trait]
pub trait McpClientRegistry: Send + Sync {
    async fn list_servers(&self) -> ExtResult<Vec<ExternalMcpServerConfig>>;
    async fn register_server(&self, cfg: ExternalMcpServerConfig) -> ExtResult<()>;
}

/// Epic B: 云端素材异步任务提供者（生图/生视频/语音/配乐）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudJobHandle {
    pub job_id: String,
    pub provider: String,
    pub status: String,
    pub progress: f32,
}

#[async_trait]
pub trait CloudJobProvider: Send + Sync {
    async fn poll_job(&self, job_id: &str) -> ExtResult<CloudJobHandle>;
}

/// Epic C: 剪辑工作流（剪法存一次、素材随便换）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowTemplateSpec {
    pub id: String,
    pub name: String,
    pub version: u32,
    pub slot_names: Vec<String>,
    pub payload: serde_json::Value,
}

#[async_trait]
pub trait WorkflowExecutor: Send + Sync {
    async fn apply_template(
        &self,
        template: &WorkflowTemplateSpec,
        slot_asset_map: &serde_json::Value,
    ) -> ExtResult<TimelineTransaction>;
}

/// Epic D: 插件中心宿主（声音克隆 / 数字分身 / AI 配乐 / 短剧画布）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub capabilities: Vec<String>,
    pub enabled: bool,
}

#[async_trait]
pub trait PluginHost: Send + Sync {
    async fn list_plugins(&self) -> ExtResult<Vec<PluginManifest>>;
}
