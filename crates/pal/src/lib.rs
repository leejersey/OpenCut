//! 跨平台抽象层（Platform Abstraction Layer, PAL）
//!
//! 所有操作系统相关能力（路径规范、硬件编解码探测、屏幕与音视频采集、
//! 本地推理设备画像、文件管理器定位等）均收口于此 crate。
//! 实现了 macOS（Apple Silicon）与 Windows 10 / 11 (x64)。

pub mod macos;
pub mod process;
pub mod secrets;
#[cfg(windows)]
pub mod windows;

pub use process::{cli_command, command};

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
    pub preferred_inference_backend: String,
}

/// 硬件编解码提供者（macOS VideoToolbox，Windows NVENC / QSV / AMF / MediaFoundation）
pub trait HwCodecProvider: Send + Sync {
    /// H.264 硬件编码器，按优先级排列；只有一个时直接使用，多个时由 media-io 逐个试编码后选定
    fn h264_encoder_candidates(&self) -> &'static [&'static str];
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

/// 规范化路径（解析符号链接与 `..`）。Windows 的标准实现会返回 `\\?\C:\…`，网页和部分程序不认，这里还原成普通写法
pub fn canonical_path(path: &Path) -> std::io::Result<PathBuf> {
    #[cfg(windows)]
    {
        dunce::canonicalize(path)
    }
    #[cfg(not(windows))]
    {
        path.canonicalize()
    }
}

/// 改名并覆盖目标文件。Windows 上文件刚写完常被杀毒软件短暂占用，稍等重试
pub fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut result = std::fs::rename(from, to);
    for _ in 0..if cfg!(windows) { 10 } else { 0 } {
        match &result {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                std::thread::sleep(std::time::Duration::from_millis(100));
                result = std::fs::rename(from, to);
            }
            _ => break,
        }
    }
    result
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
