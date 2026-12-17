//! Windows 平台入口预留（二期 Epic F 完整实现）
//!
//! 保持与 macOS 完全一致的 Trait 契约与编译期检查，
//! 后续仅需补齐 DX12 / NVENC-MediaFoundation / WGC / DirectML 细节。

use crate::{AppPaths, CaptureBackend, CaptureSourceInfo, HardwareProfile, HwCodecProvider, OsPlatform, PalError, PalResult};
use async_trait::async_trait;
use std::path::{Path, PathBuf};

pub struct WindowsPlatform;
pub struct WindowsHwCodec;
pub struct WindowsCaptureStub;

impl WindowsPlatform {
    fn base_dir() -> PathBuf {
        if let Ok(custom) = std::env::var("OPENCUT_DATA_DIR") {
            return PathBuf::from(custom);
        }
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("OpenCut")
    }
}

impl OsPlatform for WindowsPlatform {
    fn app_paths(&self) -> PalResult<AppPaths> {
        let base = Self::base_dir();
        Ok(AppPaths {
            projects_dir: base.join("projects"),
            cache_dir: base.join("cache"),
            models_dir: base.join("models"),
            skills_dir: base.join("skills"),
            mcp_token_file: base.join("mcp-token"),
            mcp_port_file: base.join("mcp-port"),
            data_dir: base,
        })
    }

    fn hardware_profile(&self) -> HardwareProfile {
        let cpu_cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        HardwareProfile {
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            cpu_cores,
            total_memory_bytes: 16 * 1024 * 1024 * 1024, // TODO(windows): GlobalMemoryStatusEx
            preferred_gpu_backend: "dx12".to_string(),
            preferred_hw_encoder: "h264_nvenc".to_string(),
            preferred_inference_backend: "directml-or-cpu".to_string(),
        }
    }

    fn reveal_in_file_manager(&self, _path: &Path) -> PalResult<()> {
        // TODO(windows): explorer.exe /select,<path>
        Err(PalError::Unsupported("Windows Explorer 定位将在二期 Epic F 补齐"))
    }
}

impl HwCodecProvider for WindowsHwCodec {
    fn preferred_h264_encoder(&self) -> &'static str {
        // TODO(windows): 运行时按 GPU 厂商探测 h264_nvenc / h264_qsv / h264_amf / h264_mf
        "h264_mf"
    }

    fn preferred_hevc_encoder(&self) -> &'static str {
        "hevc_mf"
    }

    fn preferred_hwaccel_decoder(&self) -> &'static str {
        "d3d11va"
    }
}

#[async_trait]
impl CaptureBackend for WindowsCaptureStub {
    async fn list_sources(&self) -> PalResult<Vec<CaptureSourceInfo>> {
        // TODO(windows, epic-e): 接入 Windows Graphics Capture + WASAPI
        Err(PalError::Unsupported("Windows WGC 编录一体将在二期 Epic E/F 实现"))
    }
}
