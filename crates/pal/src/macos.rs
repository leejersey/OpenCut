//! macOS 平台实现（一期主目标平台，Apple Silicon 优先）

use crate::{AppPaths, CaptureBackend, CaptureSourceInfo, HardwareProfile, HwCodecProvider, OsPlatform, PalError, PalResult};
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct MacOsPlatform;
pub struct MacOsHwCodec;
pub struct MacOsCaptureStub;

impl MacOsPlatform {
    fn base_dir() -> PathBuf {
        if let Ok(custom) = std::env::var("OPENCUT_DATA_DIR") {
            return PathBuf::from(custom);
        }
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".opencut")
    }

    fn detect_memory_bytes() -> u64 {
        #[cfg(target_os = "macos")]
        {
            if let Ok(output) = Command::new("sysctl").args(["-n", "hw.memsize"]).output() {
                if output.status.success() {
                    if let Ok(s) = String::from_utf8(output.stdout) {
                        if let Ok(val) = s.trim().parse::<u64>() {
                            return val;
                        }
                    }
                }
            }
        }
        16 * 1024 * 1024 * 1024
    }
}

impl OsPlatform for MacOsPlatform {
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
            total_memory_bytes: Self::detect_memory_bytes(),
            preferred_gpu_backend: "metal".to_string(),
            preferred_hw_encoder: "h264_videotoolbox".to_string(),
            preferred_inference_backend: "native-metal".to_string(),
        }
    }

    fn reveal_in_file_manager(&self, path: &Path) -> PalResult<()> {
        let status = Command::new("open")
            .arg("-R")
            .arg(path)
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(PalError::Platform(format!("Finder 定位失败: {}", path.display())))
        }
    }
}

impl HwCodecProvider for MacOsHwCodec {
    fn preferred_h264_encoder(&self) -> &'static str {
        "h264_videotoolbox"
    }

    fn preferred_hevc_encoder(&self) -> &'static str {
        "hevc_videotoolbox"
    }

    fn preferred_hwaccel_decoder(&self) -> &'static str {
        "videotoolbox"
    }
}

#[async_trait]
impl CaptureBackend for MacOsCaptureStub {
    async fn list_sources(&self) -> PalResult<Vec<CaptureSourceInfo>> {
        // TODO(epic-e): 接入 macOS ScreenCaptureKit + AVFoundation 多路源枚举
        Err(PalError::Unsupported("macOS ScreenCaptureKit 编录一体将在二期 Epic E 实现"))
    }
}
