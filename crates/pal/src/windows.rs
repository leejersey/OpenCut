//! Windows 10 / 11 (x64) 平台实现

use crate::{command, AppPaths, CaptureBackend, CaptureSourceInfo, HardwareProfile, HwCodecProvider, OsPlatform, PalError, PalResult};
use async_trait::async_trait;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

pub struct WindowsPlatform;
pub struct WindowsHwCodec;
pub struct WindowsCaptureStub;

impl WindowsPlatform {
    /// 与 macOS 一致放在用户目录下；`%LOCALAPPDATA%\OpenCut` 是安装程序的默认安装位置，不能当数据目录
    fn base_dir() -> PathBuf {
        if let Ok(custom) = std::env::var("OPENCUT_DATA_DIR") {
            return PathBuf::from(custom);
        }
        dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")).join(".opencut")
    }

    fn total_memory_bytes() -> u64 {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: MEMORYSTATUSEX 全零是合法初值，调用前按要求填好 dwLength
        unsafe {
            let mut status: MEMORYSTATUSEX = std::mem::zeroed();
            status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            if GlobalMemoryStatusEx(&mut status) != 0 {
                return status.ullTotalPhys;
            }
        }
        16 * 1024 * 1024 * 1024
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
        HardwareProfile {
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            cpu_cores: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4),
            total_memory_bytes: Self::total_memory_bytes(),
            preferred_gpu_backend: "dx12 / vulkan".to_string(),
            preferred_inference_backend: "cpu".to_string(),
        }
    }

    fn reveal_in_file_manager(&self, path: &Path) -> PalResult<()> {
        if !path.exists() {
            return Err(PalError::Platform(format!("文件不存在: {}", path.display())));
        }
        // 资源管理器只认反斜杠，且引号必须只包住路径；它总是返回非零退出码，不能据此判断失败
        let target = path.to_string_lossy().replace('/', "\\");
        command("explorer.exe").raw_arg(format!("/select,\"{target}\"")).spawn()?;
        Ok(())
    }
}

impl HwCodecProvider for WindowsHwCodec {
    /// 独立显卡优先；`h264_mf` 由系统转交显卡驱动，兜底其余型号
    fn h264_encoder_candidates(&self) -> &'static [&'static str] {
        &["h264_nvenc", "h264_amf", "h264_qsv", "h264_mf"]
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
        Err(PalError::Unsupported("Windows 屏幕录制"))
    }
}
