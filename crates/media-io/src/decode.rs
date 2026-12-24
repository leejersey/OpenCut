//! FFmpeg 帧解码、音频 PCM 提取、波形 Peaks 与 PNG 编码

use crate::{probe_media_file, resolve_ffmpeg_bin, MediaIoError, MediaIoResult};
use serde::{Deserialize, Serialize};
use std::io::Cursor;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl RgbaFrame {
    pub fn solid(width: u32, height: u32, rgba: [u8; 4]) -> Self {
        let count = (width as usize) * (height as usize);
        let mut data = Vec::with_capacity(count * 4);
        for _ in 0..count {
            data.extend_from_slice(&rgba);
        }
        Self {
            width,
            height,
            data,
        }
    }
}

/// 解码本地视频或图片在指定时间点的 RGBA 帧（等比缩放并居中透明填充至 target_w x target_h）
pub fn decode_frame_rgba(
    path: &Path,
    time_sec: f64,
    target_w: u32,
    target_h: u32,
) -> MediaIoResult<RgbaFrame> {
    let w = target_w.max(2);
    let h = target_h.max(2);
    let clamped_time = time_sec.max(0.0);
    let mut vf = crate::color::rgba_fit_filter(path, w, h)?;
    let file_url = format!("file:{}", path.display());

    let mut cmd = Command::new(resolve_ffmpeg_bin());
    cmd.args(["-v", "error", "-nostdin"]);
    if clamped_time > 0.001 {
        // 取此刻正显示着的画面，而不是此刻之后的第一帧（可变帧率素材可能差好几秒）
        vf = format!("fps=1000:start_time=0,trim=end_frame=1,{vf}");
        cmd.args(["-noaccurate_seek", "-ss", &format!("{clamped_time:.4}")]);
    }
    let output = cmd
        .args([
            "-protocol_whitelist",
            "file",
            "-i",
            &file_url,
            "-frames:v",
            "1",
            "-vf",
            &vf,
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "pipe:1",
        ])
        .output()?;

    if !output.status.success() {
        return Err(MediaIoError::Process(
            String::from_utf8_lossy(&output.stderr).to_string(),
        ));
    }

    let expected_len = (w as usize) * (h as usize) * 4;
    if output.stdout.len() < expected_len {
        return Err(MediaIoError::Parse(format!(
            "解码 RGBA 帧字节不足（期望 {expected_len}，实际 {}）",
            output.stdout.len()
        )));
    }
    let mut data = output.stdout;
    data.truncate(expected_len);
    Ok(RgbaFrame {
        width: w,
        height: h,
        data,
    })
}

/// 用 ffmpeg 的 EBU R128 扫描器测量音频整体（integrated）响度，单位 LUFS
/// 单声道按左右同时播放计算（与混音时的实际音量一致）
pub fn measure_integrated_loudness(path: &Path) -> MediaIoResult<f64> {
    let file_url = format!("file:{}", path.display());
    let output = Command::new(resolve_ffmpeg_bin())
        .args([
            "-hide_banner", "-nostats", "-nostdin", "-protocol_whitelist", "file", "-i", &file_url,
            "-map", "0:a:0", "-af", "ebur128=framelog=quiet:dualmono=true", "-f", "null", "-",
        ])
        .output()?;
    let text = String::from_utf8_lossy(&output.stderr);
    parse_ebur128_integrated(&text).ok_or_else(|| {
        MediaIoError::Parse(format!(
            "未能从 ebur128 输出解析整体响度（{}）",
            text.lines().last().unwrap_or("")
        ))
    })
}

/// 从 ebur128 summary 中取 `Integrated loudness` 段的 `I: -19.5 LUFS`
pub fn parse_ebur128_integrated(text: &str) -> Option<f64> {
    let idx = text.rfind("Integrated loudness")?;
    text[idx..]
        .lines()
        .find_map(|l| l.trim().strip_prefix("I:"))
        .and_then(|v| v.trim().trim_end_matches("LUFS").trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > -70.0)
}

/// 计算音频能量包络：每 `bin_ms` 毫秒一个 RMS 值（dBFS），用于把剪辑切点吸附到真实静音处
pub fn compute_energy_envelope(path: &Path, bin_ms: u32) -> MediaIoResult<Vec<f32>> {
    // s / sh / x / q 这类声母的能量大多在 4kHz 以上：采样率再低就会被当成静音
    const SR: u32 = 16_000;
    let samples = extract_pcm_f32(path, SR, 1)?;
    let per_bin = ((SR as u64 * bin_ms.max(1) as u64) / 1000).max(1) as usize;
    Ok(samples
        .chunks(per_bin)
        .map(|c| {
            let rms = (c.iter().map(|x| x * x).sum::<f32>() / c.len().max(1) as f32).sqrt();
            20.0 * rms.max(1e-6).log10()
        })
        .collect())
}

/// 从规整 PCM（48kHz 立体声 s16le）文件读取 `[start_frame, start_frame + frames)`，返回交错 f32；越界部分截断
pub fn read_conformed_pcm(path: &Path, start_frame: u64, frames: u64) -> MediaIoResult<Vec<f32>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let total_frames = file.metadata()?.len() / 4;
    if start_frame >= total_frames {
        return Ok(Vec::new());
    }
    let frames = frames.min(total_frames - start_frame);
    file.seek(SeekFrom::Start(start_frame * 4))?;
    let mut bytes = vec![0u8; (frames * 4) as usize];
    file.read_exact(&mut bytes)?;
    Ok(bytes
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
        .collect())
}

/// 直接以 file: 协议读取本地音视频并解码为交错 f32le PCM（禁止 stdin 管道防 moov 尾部失帧）
pub fn extract_pcm_f32(path: &Path, sample_rate: u32, channels: u16) -> MediaIoResult<Vec<f32>> {
    extract_pcm_f32_range(path, sample_rate, channels, 0.0, None)
}

/// 区间解码的提前量（秒）
const SEEK_PREROLL_SEC: f64 = 2.0;

/// 让声音按文件时间轴对齐的滤镜：声音比画面晚开始、或中途有缺口时补静音。
/// 不加的话 ffmpeg 输出裸 PCM 会直接丢掉起始偏移，声音整体提前。
pub fn aligned_audio_filter(sample_rate: u32) -> String {
    format!("aresample={sample_rate}:async=1:first_pts=0")
}

/// 转成立体声混音用的滤镜：对齐时间轴；单声道素材左右声道都按原音量输出
/// （ffmpeg 默认会各降 3 dB，听起来比原文件小声）
pub fn stereo_audio_filter(path: &Path, sample_rate: u32) -> String {
    let aligned = aligned_audio_filter(sample_rate);
    if is_mono_audio(path) {
        format!("{aligned},pan=stereo|c0=c0|c1=c0")
    } else {
        aligned
    }
}

/// 素材的声音是否为单声道（按路径 + 大小 + 修改时间缓存）
pub fn is_mono_audio(path: &Path) -> bool {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    type Key = (std::path::PathBuf, u64, Option<std::time::SystemTime>);
    static CACHE: OnceLock<Mutex<HashMap<Key, bool>>> = OnceLock::new();
    let Ok(meta) = std::fs::metadata(path) else { return false };
    let key = (path.to_path_buf(), meta.len(), meta.modified().ok());
    let cache = CACHE.get_or_init(Default::default);
    if let Some(v) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return *v;
    }
    let out = Command::new(crate::resolve_ffprobe_bin())
        .args(["-v", "error", "-select_streams", "a:0", "-show_entries", "stream=channels", "-of", "default=nw=1:nk=1"])
        .arg(path)
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let mono = String::from_utf8_lossy(&o.stdout).trim() == "1";
            cache.lock().unwrap_or_else(|e| e.into_inner()).insert(key, mono);
            mono
        }
        _ => false,
    }
}

/// 解码 `[start_sec, start_sec + duration_sec)` 的 ffmpeg 命令（交错 f32le，输出目标由调用方追加）
fn pcm_range_command(path: &Path, sample_rate: u32, channels: u16, start_sec: f64, duration_sec: Option<f64>) -> Command {
    let start_sec = start_sec.max(0.0);
    // 提前一点开始解码再精确裁掉：画面比声音晚开始的文件，直接 seek 会落到首个画面关键帧而丢掉之前的声音
    let seek = (start_sec - SEEK_PREROLL_SEC).max(0.0);
    let from = ((start_sec - seek) * sample_rate as f64).round() as u64;
    let base = if channels == 2 { stereo_audio_filter(path, sample_rate) } else { aligned_audio_filter(sample_rate) };
    let mut filter = format!("{base},atrim=start_sample={from}");
    let mut cmd = Command::new(resolve_ffmpeg_bin());
    cmd.args(["-v", "error", "-nostdin", "-y"]);
    if seek > 0.0 {
        cmd.args(["-ss", &format!("{seek:.6}")]);
    }
    if let Some(d) = duration_sec.filter(|d| *d > 0.0) {
        cmd.args(["-t", &format!("{:.6}", start_sec - seek + d + 0.1)]);
        filter.push_str(&format!(":end_sample={}", from + (d * sample_rate as f64).round() as u64));
    }
    cmd.args(["-protocol_whitelist", "file,pipe", "-i", &format!("file:{}", path.display())])
        .args(["-vn", "-af", &filter, "-acodec", "pcm_f32le", "-ar", &sample_rate.to_string()])
        .args(["-ac", &channels.to_string(), "-f", "f32le"]);
    cmd
}

/// 仅解码源素材 `[start_sec, start_sec + duration_sec)` 区间的 PCM
pub fn extract_pcm_f32_range(
    path: &Path,
    sample_rate: u32,
    channels: u16,
    start_sec: f64,
    duration_sec: Option<f64>,
) -> MediaIoResult<Vec<f32>> {
    let output = pcm_range_command(path, sample_rate, channels, start_sec, duration_sec).arg("pipe:1").output()?;
    if !output.status.success() {
        return Err(MediaIoError::Process(String::from_utf8_lossy(&output.stderr).to_string()));
    }
    Ok(f32_from_le(&output.stdout))
}

/// 同 [`extract_pcm_f32_range`]，但直接写入文件（长素材不占内存），返回写入的采样帧数
pub fn extract_pcm_f32_range_to_file(
    path: &Path,
    sample_rate: u32,
    channels: u16,
    start_sec: f64,
    duration_sec: f64,
    out: &Path,
) -> MediaIoResult<u64> {
    let output = pcm_range_command(path, sample_rate, channels, start_sec, Some(duration_sec)).arg(out).output()?;
    if !output.status.success() {
        return Err(MediaIoError::Process(String::from_utf8_lossy(&output.stderr).to_string()));
    }
    Ok(std::fs::metadata(out)?.len() / (4 * channels.max(1) as u64))
}

/// 从 f32le 裸数据文件读取 `[start_frame, start_frame + frames)`；越界部分截断
pub fn read_pcm_f32_file(path: &Path, channels: u16, start_frame: u64, frames: u64) -> MediaIoResult<Vec<f32>> {
    use std::io::{Read, Seek, SeekFrom};
    let frame_bytes = 4 * channels.max(1) as u64;
    let mut file = std::fs::File::open(path)?;
    let total = file.metadata()?.len() / frame_bytes;
    if start_frame >= total {
        return Ok(Vec::new());
    }
    file.seek(SeekFrom::Start(start_frame * frame_bytes))?;
    let mut bytes = vec![0u8; (frames.min(total - start_frame) * frame_bytes) as usize];
    file.read_exact(&mut bytes)?;
    Ok(f32_from_le(&bytes))
}

fn f32_from_le(bytes: &[u8]) -> Vec<f32> {
    bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

/// 计算归一化波形峰值数组（0.0..=1.0），用于时间轴音频块可视化。
///
/// 流式读取 ffmpeg 输出的 8kHz 单声道 PCM 边读边算峰值，内存只占峰值数组本身
/// （此前整段解码进内存，1 小时素材约 115MB）。
pub fn compute_waveform_peaks(path: &Path, buckets: usize) -> MediaIoResult<Vec<f32>> {
    use std::io::Read;
    const RATE: f64 = 8_000.0;
    let buckets = buckets.clamp(16, 200_000);
    let duration = crate::probe_media_file(path).ok().and_then(|p| p.duration_sec).filter(|d| *d > 0.0);
    let Some(duration) = duration else {
        // 时长未知：退回整段解码
        let samples = extract_pcm_f32(path, RATE as u32, 1)?;
        return Ok(peaks_from_samples(&samples, buckets));
    };
    let samples_per_bucket = (duration * RATE / buckets as f64).max(1.0);
    let file_url = format!("file:{}", path.display());
    let mut child = Command::new(resolve_ffmpeg_bin())
        .args(["-v", "error", "-nostdin", "-protocol_whitelist", "file", "-i", &file_url])
        .args(["-vn", "-af", &aligned_audio_filter(8_000), "-acodec", "pcm_f32le", "-ar", "8000", "-ac", "1", "-f", "f32le", "pipe:1"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let mut stdout = child.stdout.take().expect("stdout piped");
    let mut peaks = vec![0.0_f32; buckets];
    let mut buf = vec![0u8; 64 * 1024];
    let mut carry: Vec<u8> = Vec::with_capacity(4);
    let mut index: u64 = 0;
    loop {
        let n = stdout.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let mut chunk: &[u8] = &buf[..n];
        // 上一块末尾不足 4 字节的残留与本块拼起来
        if !carry.is_empty() {
            let need = 4 - carry.len();
            if chunk.len() < need {
                carry.extend_from_slice(chunk);
                continue;
            }
            carry.extend_from_slice(&chunk[..need]);
            chunk = &chunk[need..];
            let v = f32::from_le_bytes([carry[0], carry[1], carry[2], carry[3]]).abs();
            let b = ((index as f64 / samples_per_bucket) as usize).min(buckets - 1);
            peaks[b] = peaks[b].max(v);
            index += 1;
            carry.clear();
        }
        let whole = chunk.len() / 4 * 4;
        for c in chunk[..whole].chunks_exact(4) {
            let v = f32::from_le_bytes([c[0], c[1], c[2], c[3]]).abs();
            let b = ((index as f64 / samples_per_bucket) as usize).min(buckets - 1);
            if v > peaks[b] {
                peaks[b] = v;
            }
            index += 1;
        }
        carry.extend_from_slice(&chunk[whole..]);
    }
    let _ = child.wait();
    if index == 0 {
        return Ok(vec![0.0; buckets]);
    }
    let max = peaks.iter().cloned().fold(0.0001_f32, f32::max);
    for p in &mut peaks {
        *p = (*p / max).clamp(0.0, 1.0);
    }
    Ok(peaks)
}

fn peaks_from_samples(samples: &[f32], buckets: usize) -> Vec<f32> {
    if samples.is_empty() {
        return vec![0.0; buckets];
    }
    let step = samples.len() as f64 / buckets as f64;
    let mut peaks: Vec<f32> = (0..buckets)
        .map(|i| {
            let start = (i as f64 * step).floor() as usize;
            let end = (((i + 1) as f64 * step).ceil() as usize).min(samples.len()).max(start + 1).min(samples.len());
            samples[start.min(samples.len() - 1)..end].iter().fold(0.0_f32, |m, s| m.max(s.abs()))
        })
        .collect();
    let max = peaks.iter().cloned().fold(0.0001_f32, f32::max);
    for p in &mut peaks {
        *p = (*p / max).clamp(0.0, 1.0);
    }
    peaks
}

/// 将 RGBA 帧编码为 PNG 字节流
pub fn encode_rgba_to_png(frame: &RgbaFrame) -> MediaIoResult<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(Cursor::new(&mut out), frame.width, frame.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder
            .write_header()
            .map_err(|e| MediaIoError::Parse(e.to_string()))?;
        writer
            .write_image_data(&frame.data)
            .map_err(|e| MediaIoError::Parse(e.to_string()))?;
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TimeRangeSec {
    pub start_sec: f64,
    pub end_sec: f64,
    pub duration_sec: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SilenceDetectionReport {
    pub total_duration_sec: f64,
    pub noise_db: f64,
    pub min_duration_sec: f64,
    pub silences: Vec<TimeRangeSec>,
    pub speech_segments: Vec<TimeRangeSec>,
    pub removable_silence_sec: f64,
}

/// 解析 FFmpeg `silencedetect` 的 stderr 日志并反推所有有声段
pub fn parse_silencedetect_output(
    stderr: &str,
    total_duration_sec: f64,
    noise_db: f64,
    min_duration_sec: f64,
) -> SilenceDetectionReport {
    let mut silences: Vec<TimeRangeSec> = Vec::new();
    let mut pending_start: Option<f64> = None;

    for line in stderr.lines() {
        if let Some(pos) = line.find("silence_start:") {
            let tail = line[pos + "silence_start:".len()..].trim();
            if let Some(tok) = tail.split_whitespace().next() {
                if let Ok(s) = tok.parse::<f64>() {
                    pending_start = Some(s.max(0.0));
                }
            }
        } else if let Some(pos) = line.find("silence_end:") {
            let tail = line[pos + "silence_end:".len()..].trim();
            if let Some(tok) = tail.split_whitespace().next() {
                if let Ok(end) = tok.parse::<f64>() {
                    let start = pending_start.take().unwrap_or(0.0).max(0.0);
                    let clamped_end = if total_duration_sec > 0.0 {
                        end.min(total_duration_sec)
                    } else {
                        end
                    };
                    if clamped_end > start {
                        silences.push(TimeRangeSec {
                            start_sec: start,
                            end_sec: clamped_end,
                            duration_sec: clamped_end - start,
                        });
                    }
                }
            }
        }
    }

    // 处理一直持续到片尾的未闭合静音段
    if let Some(start) = pending_start {
        if total_duration_sec > start {
            silences.push(TimeRangeSec {
                start_sec: start,
                end_sec: total_duration_sec,
                duration_sec: total_duration_sec - start,
            });
        }
    }

    let mut speech_segments: Vec<TimeRangeSec> = Vec::new();
    let mut cursor = 0.0_f64;
    for s in &silences {
        if s.start_sec > cursor + 0.02 {
            speech_segments.push(TimeRangeSec {
                start_sec: cursor,
                end_sec: s.start_sec,
                duration_sec: s.start_sec - cursor,
            });
        }
        cursor = cursor.max(s.end_sec);
    }
    if total_duration_sec > cursor + 0.02 {
        speech_segments.push(TimeRangeSec {
            start_sec: cursor,
            end_sec: total_duration_sec,
            duration_sec: total_duration_sec - cursor,
        });
    }

    let removable_silence_sec = silences.iter().map(|s| s.duration_sec).sum();

    SilenceDetectionReport {
        total_duration_sec,
        noise_db,
        min_duration_sec,
        silences,
        speech_segments,
        removable_silence_sec,
    }
}

/// 使用 FFmpeg `silencedetect` 滤镜对本地音视频执行毫秒级声学气口/静音检测（无需语音模型）
pub fn detect_audio_silences(
    path: &Path,
    noise_db: f64,
    min_duration_sec: f64,
) -> MediaIoResult<SilenceDetectionReport> {
    let clamped_db = noise_db.clamp(-65.0, -5.0);
    let clamped_dur = min_duration_sec.clamp(0.1, 10.0);
    let total_duration_sec = probe_media_file(path)
        .ok()
        .and_then(|p| p.duration_sec)
        .unwrap_or(0.0);

    let file_url = format!("file:{}", path.display());
    let af = format!("aresample=async=1:first_pts=0,silencedetect=noise={clamped_db:.1}dB:d={clamped_dur:.3}");
    let output = Command::new(resolve_ffmpeg_bin())
        .args([
            "-v",
            "info",
            "-nostdin",
            "-protocol_whitelist",
            "file",
            "-i",
            &file_url,
            "-vn",
            "-af",
            &af,
            "-f",
            "null",
            "-",
        ])
        .output()?;

    if !output.status.success() {
        return Err(MediaIoError::Process(
            String::from_utf8_lossy(&output.stderr).to_string(),
        ));
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    Ok(parse_silencedetect_output(
        &stderr,
        total_duration_sec,
        clamped_db,
        clamped_dur,
    ))
}

#[cfg(test)]
mod silence_tests {
    use super::*;

    #[test]
    fn parses_silencedetect_and_builds_speech_segments() {
        let log = "\
[silencedetect @ 0x1] silence_start: 0.0\n\
[silencedetect @ 0x1] silence_end: 1.2 | silence_duration: 1.2\n\
[silencedetect @ 0x1] silence_start: 4.5\n\
[silencedetect @ 0x1] silence_end: 6.0 | silence_duration: 1.5\n\
[silencedetect @ 0x1] silence_start: 9.2\n";
        let report = parse_silencedetect_output(log, 10.0, -32.0, 0.45);
        assert_eq!(report.silences.len(), 3);
        assert_eq!(report.speech_segments.len(), 2);
        assert!((report.speech_segments[0].start_sec - 1.2).abs() < 1e-6);
        assert!((report.speech_segments[0].end_sec - 4.5).abs() < 1e-6);
        assert!((report.speech_segments[1].start_sec - 6.0).abs() < 1e-6);
        assert!((report.speech_segments[1].end_sec - 9.2).abs() < 1e-6);
        assert!((report.removable_silence_sec - 3.5).abs() < 1e-6);
    }
}

#[cfg(test)]
mod waveform_tests {
    use super::*;

    #[test]
    fn streaming_peaks_match_full_decode() {
        let p = std::env::temp_dir().join(format!("opencut_wave_{}.m4a", uuid::Uuid::new_v4().simple()));
        // 前 1 秒静音、后 1 秒 440Hz 正弦
        let ok = Command::new(resolve_ffmpeg_bin())
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "anullsrc=r=48000:cl=mono", "-f", "lavfi", "-i", "sine=frequency=440:duration=1"])
            .args(["-filter_complex", "[0]atrim=duration=1[s];[s][1]concat=n=2:v=0:a=1"])
            .arg(&p)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let streamed = compute_waveform_peaks(&p, 40).unwrap();
        assert_eq!(streamed.len(), 40);
        assert!(streamed[..18].iter().all(|v| *v < 0.05), "前半段静音: {:?}", &streamed[..20]);
        assert!(streamed[22..].iter().all(|v| *v > 0.8), "后半段有声: {:?}", &streamed[20..]);
        let full = peaks_from_samples(&extract_pcm_f32(&p, 8000, 1).unwrap(), 40);
        let diff: f32 = streamed.iter().zip(&full).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(diff < 0.15, "与整段解码结果一致（最大差 {diff}）");
        let _ = std::fs::remove_file(&p);
    }
}

#[cfg(test)]
mod align_tests {
    use super::*;

    const EXPR: &str = "aevalsrc=0.5*sin(2*PI*(200+100*t)*t):s=48000:d=6";

    /// 扫频信号在任意时刻都可核对；`offset` 为声音在文件中的开始时间
    fn error_at(pcm: &[f32], start: f64, offset: f64) -> f64 {
        let diff: f64 = pcm
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let t = start + i as f64 / 48_000.0 - offset;
                let want = if (0.0..6.0).contains(&t) { 0.5 * (std::f64::consts::TAU * (200.0 + 100.0 * t) * t).sin() } else { 0.0 };
                (*v as f64 - want).powi(2)
            })
            .sum();
        (diff / pcm.len().max(1) as f64).sqrt()
    }

    /// 声音实际错位多少毫秒（在 ±3ms 内找最吻合的位置），以及该位置的残余误差
    fn shift_ms(pcm: &[f32], start: f64, offset: f64) -> (f64, f64) {
        (-60..=60)
            .map(|k| k as f64 * 0.05)
            .map(|ms| (ms, error_at(pcm, start, offset + ms / 1000.0)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap()
    }

    #[test]
    fn audio_keeps_its_offset_when_streams_start_at_different_times() {
        let dir = std::env::temp_dir().join(format!("opencut_align_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let video = "testsrc=s=160x90:r=30:d=6";
        // (文件, 画面晚开始, 声音晚开始)
        for (name, v_off, a_off) in [("alate.mp4", "0", "0.7"), ("alate.mkv", "0", "0.7"), ("vlate.mp4", "0.5", "0"), ("same.mp4", "0", "0")] {
            let p = dir.join(name);
            let ok = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-itsoffset", v_off, "-f", "lavfi", "-i", video, "-itsoffset", a_off, "-f", "lavfi", "-i", EXPR])
                .args(["-map", "0", "-map", "1", "-c:v", "libx264", "-g", "60", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "256k", "-ac", "2"])
                .arg(&p)
                .status()
                .unwrap()
                .success();
            assert!(ok);
            let offset: f64 = a_off.parse().unwrap();
            for start in [0.0, 0.3, 1.0, 2.5, 3.17, 5.0] {
                let pcm = extract_pcm_f32_range(&p, 48_000, 1, start, Some(1.0)).unwrap();
                assert_eq!(pcm.len(), 48_000, "{name}@{start} 长度");
                let (ms, residual) = shift_ms(&pcm, start, offset);
                // MKV 时间戳只有毫秒精度
                assert!(ms.abs() <= if name.ends_with("mkv") { 1.0 } else { 0.1 }, "{name}@{start}: 错位 {ms}ms");
                assert!(residual < 0.05, "{name}@{start}: 残余误差 {residual}（可能丢了一段声音）");
            }
            // 整段都在声音开始之前：没有声音，也不报错
            if offset > 0.0 {
                let pcm = extract_pcm_f32_range(&p, 48_000, 1, 0.0, Some(0.5)).unwrap();
                assert!(pcm.iter().all(|v| v.abs() < 1e-3));
            }
            // 预览用的规整 PCM、波形与区间解码一致
            let cache = crate::DerivativeCache::new(dir.join("cache")).unwrap();
            let pcm = read_conformed_pcm(&cache.build_conformed_pcm(&p).unwrap(), 48_000 * 2, 48_000).unwrap();
            let mono: Vec<f32> = pcm.chunks_exact(2).map(|c| (c[0] + c[1]) * std::f32::consts::FRAC_1_SQRT_2).collect();
            let (ms, residual) = shift_ms(&mono, 2.0, offset);
            assert!(ms.abs() <= 1.0 && residual < 0.05, "{name} 规整 PCM: {ms}ms / {residual}");
            let probe = probe_media_file(&p).unwrap();
            assert!((probe.audio_start_sec.unwrap() - offset).abs() < 0.03, "{name} {probe:?}");
            assert!((probe.audio_end_sec.unwrap() - offset - 6.0).abs() < 0.05, "{name} {probe:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn first_frame_time_reports_late_pictures() {
        let p = std::env::temp_dir().join(format!("oc_first_{}.mp4", std::process::id()));
        for (shift, want) in [("0", 0.0), ("0.2/TB", 0.2)] {
            let ok = std::process::Command::new(crate::resolve_ffmpeg_bin())
                .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=red:s=64x64:r=30:d=1", "-f", "lavfi", "-i", "sine=d=1"])
                .args(["-vf", &format!("setpts=PTS+{shift}"), "-c:v", "mpeg4"])
                .arg(&p)
                .status()
                .unwrap()
                .success();
            assert!(ok);
            let got = crate::video_first_frame_sec(&p).unwrap();
            assert!((got - want).abs() < 0.04, "{got} vs {want}");
        }
        let _ = std::fs::remove_file(&p);
    }
}
