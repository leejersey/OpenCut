//! 媒体 I/O 层（FFmpeg 探针、帧解码、PCM 提取、波形与缩略图 LRU 衍生缓存）

pub mod cache;
pub mod color;
pub mod decode;
pub mod face_detect;
pub mod photo;
pub mod proxy;
pub mod relink;
pub mod reverse;
pub mod stream_decoder;

pub use cache::DerivativeCache;
pub use face_detect::{detect_faces_at, detect_faces_in_frames, face_track, FaceBox, FaceSample};
pub use photo::register_import;
pub use proxy::{needs_proxy, ProxyEvent, ProxyQueue, ProxyStatus, ProxyStore};
pub use relink::{check_paths_exist, file_fingerprint, find_relink_candidates, RelinkMatch, RelinkReport, RelinkTarget};
pub use stream_decoder::VideoStreamDecoder;
pub use decode::{
    aligned_audio_filter, compute_energy_envelope, compute_waveform_peaks, decode_frame_rgba, detect_audio_silences, encode_rgba_to_png,
    extract_pcm_f32, extract_pcm_f32_range, extract_pcm_f32_range_to_file, read_pcm_f32_file, measure_integrated_loudness, parse_ebur128_integrated,
    parse_silencedetect_output, read_conformed_pcm, RgbaFrame, SilenceDetectionReport, TimeRangeSec,
};

use opencut_core::{MediaAsset, MediaKind};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use opencut_pal::command;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum MediaIoError {
    #[error("FFmpeg / FFprobe 执行失败: {0}")]
    Process(String),
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("解析媒体元数据失败: {0}")]
    Parse(String),
}

pub type MediaIoResult<T> = Result<T, MediaIoError>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaProbeInfo {
    pub duration_sec: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub has_video: bool,
    pub has_audio: bool,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    /// 画面流 / 声音流各自的时长（两者可以不同，例如声音只录了前一段）；容器没写时为 None
    #[serde(default)]
    pub video_duration_sec: Option<f64>,
    #[serde(default)]
    pub audio_duration_sec: Option<f64>,
    /// 声音流相对文件开头的起止时间（声音可以比画面晚开始）
    #[serde(default)]
    pub audio_start_sec: Option<f64>,
    #[serde(default)]
    pub audio_end_sec: Option<f64>,
}

/// 流时长：优先 stream.duration，MKV 等写在 tags.DURATION（"00:28:51.229000000"）
fn stream_duration(s: &serde_json::Value) -> Option<f64> {
    if let Some(d) = s["duration"].as_str().and_then(|v| v.parse::<f64>().ok()) {
        return Some(d);
    }
    let tag = s["tags"]["DURATION"].as_str().or(s["tags"]["duration"].as_str())?;
    let mut parts = tag.split(':').rev();
    let sec: f64 = parts.next()?.parse().ok()?;
    let min: f64 = parts.next().and_then(|m| m.parse().ok()).unwrap_or(0.0);
    let hour: f64 = parts.next().and_then(|h| h.parse().ok()).unwrap_or(0.0);
    Some(hour * 3600.0 + min * 60.0 + sec)
}

/// 解析 ffmpeg / ffprobe 路径：环境变量指定 → 随应用打包的版本 → 本机安装的版本（.app 的 PATH 受限，直接查常见目录）
pub fn resolve_media_binary(name: &str, env_var: &str) -> PathBuf {
    if let Ok(explicit) = std::env::var(env_var) {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return p;
        }
    }
    let common: &[&str] = if cfg!(windows) { &[] } else { &["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] };
    bundled_binary(name)
        .or_else(|| opencut_pal::process::find_executable(name, common.iter().map(PathBuf::from)))
        .unwrap_or_else(|| PathBuf::from(name))
}

/// 随应用打包、与主程序放在一起的可执行文件
pub fn bundled_binary(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    opencut_pal::process::find_executable(name, [exe.parent()?.to_path_buf()])
}

/// 交付生成好的缓存文件。同一份内容可能被同时生成，别处已交付并正在使用时（Windows 不能覆盖）直接用已有的
pub(crate) fn deliver(tmp: &Path, file: &Path) -> std::io::Result<()> {
    match std::fs::rename(tmp, file) {
        Err(_) if file.is_file() => std::fs::remove_file(tmp).or(Ok(())),
        Err(_) => opencut_pal::replace_file(tmp, file),
        ok => ok,
    }
}

/// 定位原生小助手：环境变量指定 → 与主程序同目录（打包后在 `OpenCut.app/Contents/MacOS/`）
/// → 仅开发构建使用的编译缓存 `compiled`（发布版不依赖构建机上的路径，缺文件会直接暴露）
pub fn find_native_helper(name: &str, env_name: &str, compiled: Option<&str>) -> Option<PathBuf> {
    let from_env = std::env::var_os(env_name).map(PathBuf::from);
    let beside_exe = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join(name)));
    let from_cache = compiled.filter(|_| cfg!(debug_assertions)).map(PathBuf::from);
    [from_env, beside_exe, from_cache].into_iter().flatten().find(|p| p.is_file())
}

pub fn resolve_ffmpeg_bin() -> PathBuf {
    resolve_media_binary("ffmpeg", "OPENCUT_FFMPEG_BIN")
}

pub fn resolve_ffprobe_bin() -> PathBuf {
    resolve_media_binary("ffprobe", "OPENCUT_FFPROBE_BIN")
}

/// 苹果自带的 H.264 软件编码器（不受硬件编码器的尺寸和并发限制）
const APPLE_SOFTWARE_H264: &str = "h264_videotoolbox_sw";

/// Windows 自带的 H.264 软件编码器；`h264_mf` 本身表示交给显卡
const WINDOWS_SOFTWARE_H264: &str = "h264_mf_sw";

/// 本机可用的 H.264 硬件编码器。Windows 上取决于显卡和驱动，首次使用时逐个试编码几帧再选定；
/// 都不可用时返回软件编码器
pub fn hardware_h264_encoder() -> &'static str {
    static CHOSEN: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    CHOSEN.get_or_init(|| match opencut_pal::current_hw_codec().h264_encoder_candidates() {
        [only] => only,
        many => many.iter().copied().find(|e| encoder_works(e)).unwrap_or_else(software_h264_encoder),
    })
}

fn encoder_works(encoder: &str) -> bool {
    command(resolve_ffmpeg_bin())
        .args(["-v", "error", "-nostdin", "-f", "lavfi", "-i", "color=c=gray:s=640x360:r=30:d=0.2", "-pix_fmt", "yuv420p"])
        .args(h264_encoder_args(encoder, "2M", &[]))
        .args(["-f", "null", "-"])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// 硬件编码不可用时的 H.264 软件编码器：有 x264 就用 x264；随应用打包的 ffmpeg 不含 x264，用系统自带的
pub fn software_h264_encoder() -> &'static str {
    static HAS_X264: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let has_x264 = *HAS_X264.get_or_init(|| {
        command(resolve_ffmpeg_bin())
            .args(["-v", "error", "-hide_banner", "-encoders"])
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(" libx264 "))
    });
    if has_x264 {
        "libx264"
    } else if cfg!(target_os = "macos") {
        APPLE_SOFTWARE_H264
    } else if cfg!(windows) {
        WINDOWS_SOFTWARE_H264
    } else {
        "libx264"
    }
}

/// 视频编码参数：x264 用 `x264_args` 控制质量，其余编码器按码率（如 `8000k`）
pub fn h264_encoder_args(encoder: &str, bitrate: &str, x264_args: &[&str]) -> Vec<String> {
    let mut args: Vec<&str> = vec!["-c:v"];
    match encoder {
        "libx264" => {
            args.push(encoder);
            args.extend(x264_args);
        }
        APPLE_SOFTWARE_H264 => args.extend(["h264_videotoolbox", "-allow_sw", "1", "-require_sw", "1", "-b:v", bitrate]),
        WINDOWS_SOFTWARE_H264 => args.extend(["h264_mf", "-hw_encoding", "0", "-b:v", bitrate]),
        "h264_mf" => args.extend([encoder, "-hw_encoding", "1", "-b:v", bitrate]),
        // QSV 只收 nv12（后写的 -pix_fmt 覆盖前面的）
        "h264_qsv" => args.extend([encoder, "-pix_fmt", "nv12", "-b:v", bitrate]),
        _ => args.extend([encoder, "-b:v", bitrate]),
    }
    args.into_iter().map(String::from).collect()
}

/// 检查本机 ffmpeg 可用性与版本首行
pub fn detect_ffmpeg_version() -> MediaIoResult<String> {
    let output = command(resolve_ffmpeg_bin()).arg("-version").output()?;
    if !output.status.success() {
        return Err(MediaIoError::Process("ffmpeg 返回非零退出码".into()));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.lines().next().unwrap_or("ffmpeg").to_string())
}

/// 第一帧画面在文件时间轴上的时间（秒）；没有画面或读不到时为 0
pub fn video_first_frame_sec(path: &Path) -> MediaIoResult<f64> {
    let out = command(resolve_ffprobe_bin())
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=start_time", "-of", "csv=p=0"])
        .arg(path)
        .stdin(std::process::Stdio::null())
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text.trim().trim_end_matches(',').parse::<f64>().unwrap_or(0.0).max(0.0))
}

/// 探测媒体文件基础元数据（一期 Phase 2 扩展至完整帧率/时码/流解析）
pub fn probe_media_file(path: &Path) -> MediaIoResult<MediaProbeInfo> {
    let output = command(resolve_ffprobe_bin())
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .output()?;

    if !output.status.success() {
        return Err(MediaIoError::Process(
            String::from_utf8_lossy(&output.stderr).to_string(),
        ));
    }

    let v: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|e| MediaIoError::Parse(e.to_string()))?;

    let duration_sec = v["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok());

    let mut info = MediaProbeInfo {
        duration_sec,
        width: None,
        height: None,
        fps: None,
        has_video: false,
        has_audio: false,
        video_codec: None,
        audio_codec: None,
        video_duration_sec: None,
        audio_duration_sec: None,
        audio_start_sec: None,
        audio_end_sec: None,
    };
    let secs = |v: &serde_json::Value| v.as_str().and_then(|s| s.parse::<f64>().ok());
    let file_start = secs(&v["format"]["start_time"]).unwrap_or(0.0);

    if let Some(streams) = v["streams"].as_array() {
        for s in streams {
            match s["codec_type"].as_str() {
                Some("video") if !info.has_video => {
                    info.has_video = true;
                    info.width = s["width"].as_u64().map(|n| n as u32);
                    info.height = s["height"].as_u64().map(|n| n as u32);
                    // 手机竖拍的视频按横向存储、另写旋转角度；图片的 EXIF 方向只在帧信息里
                    let rotation = display_rotation(s)
                        .or_else(|| (infer_media_kind(path) == Some(MediaKind::Image)).then(|| image_rotation(path)).flatten());
                    if rotation.is_some_and(is_sideways) {
                        std::mem::swap(&mut info.width, &mut info.height);
                    }
                    info.video_codec = s["codec_name"].as_str().map(str::to_string);
                    info.fps = parse_rational_fps(s["avg_frame_rate"].as_str());
                    info.video_duration_sec = stream_duration(s);
                }
                Some("audio") if !info.has_audio => {
                    info.has_audio = true;
                    info.audio_codec = s["codec_name"].as_str().map(str::to_string);
                    info.audio_duration_sec = stream_duration(s);
                    let start = (secs(&s["start_time"]).unwrap_or(file_start) - file_start).max(0.0);
                    info.audio_start_sec = Some(start);
                    // MKV 的 DURATION 标签本身就是结束时间，不再叠加起始偏移
                    let offset = if s["duration"].is_string() { start } else { 0.0 };
                    info.audio_end_sec = info.audio_duration_sec.map(|d| d + offset);
                }
                _ => {}
            }
        }
    }

    Ok(info)
}

/// 流 / 帧附带的显示旋转角度
fn display_rotation(v: &serde_json::Value) -> Option<f64> {
    v["side_data_list"].as_array()?.iter().find_map(|d| d["rotation"].as_f64())
}

/// 旋转后宽高互换（90° / 270°）
fn is_sideways(degrees: f64) -> bool {
    let d = degrees.rem_euclid(180.0);
    (45.0..135.0).contains(&d)
}

fn image_rotation(path: &Path) -> Option<f64> {
    let out = command(resolve_ffprobe_bin())
        .args(["-v", "error", "-select_streams", "v:0", "-read_intervals", "%+#1", "-show_entries", "frame_side_data=rotation", "-of", "json"])
        .arg(path)
        .output()
        .ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v["frames"].as_array()?.first().and_then(display_rotation)
}

fn parse_rational_fps(raw: Option<&str>) -> Option<f64> {
    let raw = raw?;
    let (num, den) = raw.split_once('/')?;
    let n: f64 = num.parse().ok()?;
    let d: f64 = den.parse().ok()?;
    if d > 0.0 && n > 0.0 {
        Some(n / d)
    } else {
        None
    }
}

/// 根据文件扩展名推断基础媒体类型
pub fn infer_media_kind(path: &Path) -> Option<MediaKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "mov" | "mkv" | "webm" | "m4v" | "avi" => Some(MediaKind::Video),
        "mp3" | "wav" | "aac" | "m4a" | "flac" | "ogg" => Some(MediaKind::Audio),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "heic" | "heif" => Some(MediaKind::Image),
        "srt" | "vtt" | "ass" => Some(MediaKind::Subtitle),
        _ => None,
    }
}

/// 零拷贝注册本地媒体文件：仅探针读取元数据，不复制原始大文件
pub fn register_local_media(path: &Path) -> MediaIoResult<MediaAsset> {
    if !path.exists() {
        return Err(MediaIoError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("媒体文件不存在: {}", path.display()),
        )));
    }
    let canonical = opencut_pal::canonical_path(path).unwrap_or_else(|_| path.to_path_buf());
    let name = canonical
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("未命名素材")
        .to_string();

    let inferred = infer_media_kind(&canonical);
    let probe = probe_media_file(&canonical).ok();

    let kind = inferred.unwrap_or_else(|| {
        if let Some(ref p) = probe {
            if p.has_video {
                MediaKind::Video
            } else if p.has_audio {
                MediaKind::Audio
            } else {
                MediaKind::Image
            }
        } else {
            MediaKind::Video
        }
    });

    let abs_str = canonical.to_string_lossy().to_string();
    Ok(MediaAsset {
        id: format!("asset_{}", uuid::Uuid::new_v4().simple()),
        kind,
        name,
        src: abs_str.clone(),
        original_file_path: Some(abs_str),
        duration_sec: match kind {
            MediaKind::Image => Some(5.0),
            _ => probe.as_ref().and_then(|p| p.duration_sec),
        },
        width: probe.as_ref().and_then(|p| p.width),
        height: probe.as_ref().and_then(|p| p.height),
        fps: match kind {
            MediaKind::Video => probe.as_ref().and_then(|p| p.fps),
            _ => None,
        },
        // 内容指纹：文件被移动 / 改名后可据此找回（素材重新链接）
        source_content_hash: relink::file_fingerprint(&canonical),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn parses_ebur128_integrated_summary() {
        let out = "[Parsed_ebur128_0 @ 0x1] Summary:\n\n  Integrated loudness:\n    I:         -19.4 LUFS\n    Threshold: -29.6 LUFS\n";
        assert_eq!(parse_ebur128_integrated(out), Some(-19.4));
        assert_eq!(parse_ebur128_integrated("Integrated loudness:\n I: -70.0 LUFS"), None);
    }

    #[test]
    fn rotated_media_reports_displayed_size() {
        let dir = std::env::temp_dir().join(format!("opencut_rot_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let ff = |args: &[&str], out: &Path| {
            assert!(Command::new("ffmpeg").args(["-v", "error", "-y"]).args(args).arg(out).status().unwrap().success());
        };
        let (base, jpg) = (dir.join("base.mp4"), dir.join("base.jpg"));
        ff(&["-f", "lavfi", "-i", "testsrc2=s=640x360:r=30:d=0.5", "-c:v", "libx264", "-pix_fmt", "yuv420p"], &base);
        ff(&["-i", base.to_str().unwrap(), "-frames:v", "1"], &jpg);
        let size = |p: &Path| {
            let a = register_local_media(p).unwrap();
            (a.width.unwrap(), a.height.unwrap())
        };
        assert_eq!((size(&base), size(&jpg)), ((640, 360), (640, 360)));
        for (deg, want) in [("90", (360, 640)), ("-90", (360, 640)), ("180", (640, 360))] {
            let p = dir.join(format!("r{deg}.mp4"));
            ff(&["-display_rotation", deg, "-i", base.to_str().unwrap(), "-c", "copy"], &p);
            assert_eq!(size(&p), want, "旋转 {deg}°");
        }
        // 写入 EXIF 方向 6（顺时针 90°）
        let d = std::fs::read(&jpg).unwrap();
        let exif = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
        let mut out = d[..2].to_vec();
        out.extend([0xff, 0xe1]);
        out.extend(((exif.len() + 2) as u16).to_be_bytes());
        out.extend(exif);
        out.extend(&d[2..]);
        let ex = dir.join("exif.jpg");
        std::fs::write(&ex, out).unwrap();
        assert_eq!(size(&ex), (360, 640), "EXIF 方向");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn register_local_media_probes_generated_mp4() {
        let tmp = std::env::temp_dir().join(format!(
            "opencut_probe_test_{}.mp4",
            uuid::Uuid::new_v4().simple()
        ));
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=320x180:d=1.5:r=30",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1.5",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&tmp)
            .output()
            .expect("spawn ffmpeg");
        assert!(status.status.success(), "ffmpeg failed to synthesize sample mp4");

        let asset = register_local_media(&tmp).expect("register local media");
        let frame = decode_frame_rgba(&tmp, 0.2, 160, 90).expect("decode rgba frame");
        let png_bytes = encode_rgba_to_png(&frame).expect("encode png");
        let peaks = compute_waveform_peaks(&tmp, 32).expect("waveform peaks");

        let cache_dir = std::env::temp_dir().join(format!(
            "opencut_cache_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let cache = DerivativeCache::new(cache_dir.clone()).expect("init cache");
        let thumb_path = cache
            .get_or_build_thumbnail(&tmp, 0.2, 160, 90)
            .expect("thumbnail cache");
        assert!(thumb_path.exists());
        let cached_peaks = cache.get_or_build_waveform(&tmp, 32).expect("waveform cache");
        assert_eq!(cached_peaks.len(), 32);

        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_dir_all(&cache_dir);

        assert_eq!(asset.kind, MediaKind::Video);
        assert_eq!(asset.width, Some(320));
        assert_eq!(asset.height, Some(180));
        assert_eq!(frame.data.len(), 160 * 90 * 4);
        assert!(png_bytes.starts_with(&[137, 80, 78, 71]));
        assert_eq!(peaks.len(), 32);
        assert!(peaks.iter().any(|&p| p > 0.5));
        assert!(asset.duration_sec.unwrap_or(0.0) >= 1.3);
        assert!(asset.fps.unwrap_or(0.0) >= 29.0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn apple_software_encoder_handles_sizes_beyond_the_hardware_limit() {
        let out = std::env::temp_dir().join(format!("opencut-sw-{}.mp4", uuid::Uuid::new_v4().simple()));
        let status = Command::new(resolve_ffmpeg_bin())
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=5120x2880:r=30:d=0.2", "-pix_fmt", "yuv420p"])
            .args(h264_encoder_args(APPLE_SOFTWARE_H264, "20000k", &[]))
            .arg(&out)
            .status()
            .unwrap();
        assert!(status.success());
        let probe = probe_media_file(&out).unwrap();
        let _ = std::fs::remove_file(&out);
        assert_eq!((probe.width, probe.height), (Some(5120), Some(2880)));
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::path::Path;
    use std::process::Command;

    /// 可变帧率录屏：帧 n 的亮度为 n * 4；第 0–29 帧在头 1 秒，第 29 帧静止到 4 秒，之后每秒 30 帧到 5 秒
    pub(crate) fn synth_vfr(path: &Path) {
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("color=c=black:s=64x36:r=30:d=2,format=gray,geq=lum='N*4':cb=128:cr=128")
            .args(["-vf", "settb=1/90000,setpts='if(lt(N,30),N/30,4+(N-30)/30)/TB'", "-fps_mode", "passthrough"])
            .args(["-enc_time_base", "1:90000", "-c:v", "libx264", "-g", "15", "-pix_fmt", "yuv420p", "-qp", "0"])
            .arg(path)
            .status()
            .expect("spawn ffmpeg")
            .success();
        assert!(ok);
    }
}
