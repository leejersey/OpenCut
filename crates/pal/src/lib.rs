//! 跨平台抽象层（Platform Abstraction Layer, PAL）
//!
//! 所有操作系统相关能力（路径规范、硬件编解码探测、屏幕与音视频采集、
//! 本地推理设备画像、文件管理器定位等）均收口于此 crate。
//! 一期优先实现 macOS（Apple Silicon），Windows 保留完整 Trait 与编译入口。

pub mod macos;
pub mod windows;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PalError {
    #[error("当前平台尚未实现该能力: {0}")]
    Unsupported(&'static str),
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("平台调用失败: {0}")]
    Platform(String),
}

pub type PalResult<T> = Result<T, PalError>;

/// 应用标准本地目录布局
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub projects_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub models_dir: PathBuf,
    pub skills_dir: PathBuf,
    pub mcp_token_file: PathBuf,
    pub mcp_port_file: PathBuf,
}

/// 硬件与平台画像（供渲染引擎、硬编解码与本地模型推理预算调度使用）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareProfile {
    pub os: String,
    pub arch: String,
    pub cpu_cores: usize,
    pub total_memory_bytes: u64,
    pub preferred_gpu_backend: String,
    pub preferred_hw_encoder: String,
    pub preferred_inference_backend: String,
}

/// 硬件编解码提供者（一期 macOS VideoToolbox，二期 Windows NVENC/QSV/MediaFoundation）
pub trait HwCodecProvider: Send + Sync {
    fn preferred_h264_encoder(&self) -> &'static str;
    fn preferred_hevc_encoder(&self) -> &'static str;
    fn preferred_hwaccel_decoder(&self) -> &'static str;
    fn max_hardware_width(&self) -> u32 {
        4096
    }
}

/// 操作系统基础能力抽象
pub trait OsPlatform: Send + Sync {
    fn app_paths(&self) -> PalResult<AppPaths>;
    fn hardware_profile(&self) -> HardwareProfile;
    fn reveal_in_file_manager(&self, path: &Path) -> PalResult<()>;
    fn ensure_app_dirs(&self) -> PalResult<AppPaths> {
        let paths = self.app_paths()?;
        for dir in [
            &paths.data_dir,
            &paths.projects_dir,
            &paths.cache_dir,
            &paths.models_dir,
            &paths.skills_dir,
        ] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(paths)
    }
}

/// 屏幕/摄像头/麦克风多轨采集后端（二期 Epic E 编录一体实现）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureSourceInfo {
    pub id: String,
    pub kind: String,
    pub name: String,
}

#[async_trait]
pub trait CaptureBackend: Send + Sync {
    async fn list_sources(&self) -> PalResult<Vec<CaptureSourceInfo>>;
}

/// 获取当前运行平台的默认实现
pub fn current_platform() -> Box<dyn OsPlatform> {
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacOsPlatform)
    }
    #[cfg(target_os = "windows")]
    {
        Box::new(windows::WindowsPlatform)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Box::new(macos::MacOsPlatform)
    }
}

/// 获取当前运行平台的硬件编解码策略
pub fn current_hw_codec() -> Box<dyn HwCodecProvider> {
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacOsHwCodec)
    }
    #[cfg(target_os = "windows")]
    {
        Box::new(windows::WindowsHwCodec)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Box::new(macos::MacOsHwCodec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_profile_and_paths_resolve() {
        let platform = current_platform();
        let profile = platform.hardware_profile();
        assert!(!profile.os.is_empty());
        assert!(profile.cpu_cores >= 1);

        let paths = platform.app_paths().expect("app paths should resolve");
        assert!(paths.projects_dir.ends_with("projects"));
        assert!(paths.mcp_token_file.ends_with("mcp-token"));
    }
}
