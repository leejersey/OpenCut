//! 衍生缓存管理（缩略图、波形 JSON 与代理文件 + LRU 容量清理）

use crate::decode::{compute_waveform_peaks, decode_frame_rgba, encode_rgba_to_png};
use crate::{probe_media_file, resolve_ffmpeg_bin, MediaIoError, MediaIoResult};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use opencut_pal::command;
use std::time::UNIX_EPOCH;

pub const DEFAULT_CACHE_BUDGET_BYTES: u64 = 512 * 1024 * 1024; // 512 MiB

#[derive(Debug, Clone)]
pub struct DerivativeCache {
    root_dir: PathBuf,
    budget_bytes: u64,
}

impl DerivativeCache {
    pub fn new(root_dir: PathBuf) -> MediaIoResult<Self> {
        std::fs::create_dir_all(&root_dir)?;
        Ok(Self {
            root_dir,
            budget_bytes: DEFAULT_CACHE_BUDGET_BYTES,
        })
    }

    /// 生成中的临时文件：每次独立命名。同一素材被同时请求时，若共用一个文件名，
    /// 后来的 ffmpeg 会清空重写前一个刚改名交付、正在播放的文件
    fn temp_path(&self, key: &str, suffix: &str) -> PathBuf {
        self.root_dir.join(format!("{key}_{}.{suffix}", uuid::Uuid::new_v4().simple()))
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn with_budget(mut self, budget_bytes: u64) -> Self {
        self.budget_bytes = budget_bytes;
        self
    }

    fn cache_key(&self, path: &Path, salt: &str) -> String {
        let mut hasher = DefaultHasher::new();
        path.to_string_lossy().hash(&mut hasher);
        salt.hash(&mut hasher);
        if let Ok(meta) = std::fs::metadata(path) {
            meta.len().hash(&mut hasher);
            if let Ok(mtime) = meta.modified() {
                if let Ok(dur) = mtime.duration_since(UNIX_EPOCH) {
                    dur.as_secs().hash(&mut hasher);
                }
            }
        }
        format!("{:016x}", hasher.finish())
    }

    /// 获取或生成缓存的音频波形 Peaks
    pub fn get_or_build_waveform(&self, path: &Path, buckets: usize) -> MediaIoResult<Vec<f32>> {
        let key = self.cache_key(path, &format!("waveform_v2_{buckets}"));
        let file = self.root_dir.join(format!("{key}.json"));
        if let Ok(raw) = std::fs::read_to_string(&file) {
            if let Ok(peaks) = serde_json::from_str::<Vec<f32>>(&raw) {
                return Ok(peaks);
            }
        }
        let peaks = compute_waveform_peaks(path, buckets)?;
        if let Ok(json) = serde_json::to_string(&peaks) {
            let tmp = self.temp_path(&key, "json.tmp");
            let _ = std::fs::write(&tmp, json);
            let _ = crate::deliver(&tmp, &file);
        }
        let _ = self.enforce_lru_budget();
        Ok(peaks)
    }

    /// 判断解码帧是否近乎纯黑（用于跳过视频片头黑场）
    fn is_frame_mostly_black(frame: &crate::RgbaFrame) -> bool {
        let mut luma_sum: u64 = 0;
        let mut opaque_count: u64 = 0;
        // 抽样步进 4 像素，320x180 仅遍历 ~1.4 万像素，耗时 < 0.1ms
        for px in frame.data.chunks_exact(4).step_by(4) {
            if px[3] < 16 {
                continue;
            }
            let luma = (px[0] as u64 * 299 + px[1] as u64 * 587 + px[2] as u64 * 114) / 1000;
            luma_sum += luma;
            opaque_count += 1;
        }
        opaque_count > 0 && (luma_sum / opaque_count) < 14
    }

    /// 获取或生成缓存的缩略图 PNG 路径（自动兼容短视频并跳过片头纯黑帧）
    pub fn get_or_build_thumbnail(
        &self,
        path: &Path,
        time_sec: f64,
        width: u32,
        height: u32,
    ) -> MediaIoResult<PathBuf> {
        let key = self.cache_key(path, &format!("thumb_v3_{width}x{height}_{:.1}", time_sec));
        let file = self.root_dir.join(format!("{key}.png"));
        if file.exists() {
            return Ok(file);
        }
        let mut frame = match decode_frame_rgba(path, time_sec, width, height) {
            Ok(f) => f,
            Err(_) if time_sec > 0.0 => decode_frame_rgba(path, 0.0, width, height)?,
            Err(e) => return Err(e),
        };
        if Self::is_frame_mostly_black(&frame) {
            for probe_t in [1.5_f64, 5.0_f64] {
                if (probe_t - time_sec).abs() < 0.2 {
                    continue;
                }
                if let Ok(candidate) = decode_frame_rgba(path, probe_t, width, height) {
                    if !Self::is_frame_mostly_black(&candidate) {
                        frame = candidate;
                        break;
                    }
                }
            }
        }
        let png_bytes = encode_rgba_to_png(&frame)?;
        let tmp = self.temp_path(&key, "png.tmp");
        std::fs::write(&tmp, png_bytes)?;
        crate::deliver(&tmp, &file)?;
        let _ = self.enforce_lru_budget();
        Ok(file)
    }

    /// 预览混音用的「规整 PCM」缓存路径：48kHz / 立体声 / s16le 裸数据，可按采样精确随机读取
    pub fn conformed_pcm_path(&self, path: &Path) -> PathBuf {
        // 单声道素材的混音音量改过，单独换 key；其余素材继续用已有缓存
        let mono = if crate::decode::is_mono_audio(path) { "_mono" } else { "" };
        let key = self.cache_key(path, &format!("conformed_pcm_s16le_48k_stereo_v2{mono}"));
        self.root_dir.join(format!("{key}_audio.pcm"))
    }

    pub fn conformed_pcm_if_ready(&self, path: &Path) -> Option<PathBuf> {
        let file = self.conformed_pcm_path(path);
        file.exists().then_some(file)
    }

    /// 生成规整 PCM（一次性全量解码，之后任意位置读取都是零解码、采样精确）
    pub fn build_conformed_pcm(&self, path: &Path) -> MediaIoResult<PathBuf> {
        let file = self.conformed_pcm_path(path);
        if file.exists() {
            return Ok(file);
        }
        // 临时文件名每次唯一：同一素材被并发请求时各自写入，最后原子 rename，互不破坏
        let tmp = file.with_extension(format!("tmp-{}.pcm", uuid::Uuid::new_v4().simple()));
        let file_url = format!("file:{}", path.display());
        let output = command(resolve_ffmpeg_bin())
            .args([
                "-v", "error", "-nostdin", "-protocol_whitelist", "file", "-i", &file_url,
                "-map", "0:a:0", "-vn", "-af", &crate::decode::stereo_audio_filter(path, 48_000),
                "-ac", "2", "-ar", "48000", "-c:a", "pcm_s16le", "-f", "s16le", "-y",
            ])
            .arg(&tmp)
            .output()?;
        if !output.status.success() {
            let _ = std::fs::remove_file(&tmp);
            return Err(MediaIoError::Process(
                String::from_utf8_lossy(&output.stderr).to_string(),
            ));
        }
        crate::deliver(&tmp, &file)?;
        // 旧版缓存（没有对齐声音起始时间）不会再被读取，体积较大，顺手清掉
        let old = self.cache_key(path, "conformed_pcm_s16le_48k_stereo");
        let _ = std::fs::remove_file(self.root_dir.join(format!("{old}_audio.pcm")));
        Ok(file)
    }

    /// 获取或生成供 WebView 实时多轨回放的轻量 48kHz AAC 音频代理文件（.m4a, faststart）
    pub fn get_or_build_playable_audio(&self, path: &Path) -> MediaIoResult<PathBuf> {
        let key = self.cache_key(path, "playable_audio_aac_48k");
        let file = self.root_dir.join(format!("{key}_audio.m4a"));
        if file.exists() {
            return Ok(file);
        }
        let tmp = self.temp_path(&key, "audio.tmp.m4a");
        let file_url = format!("file:{}", path.display());
        let output = command(resolve_ffmpeg_bin())
            .args([
                "-v",
                "error",
                "-nostdin",
                "-protocol_whitelist",
                "file",
                "-i",
                &file_url,
                "-map",
                "0:a:0",
                "-vn",
                "-ac",
                "2",
                "-ar",
                "48000",
                "-c:a",
                "aac",
                "-b:a",
                "192k",
                "-movflags",
                "+faststart",
                "-f",
                "mp4",
                "-y",
            ])
            .arg(&tmp)
            .output()?;

        if !output.status.success() {
            let _ = std::fs::remove_file(&tmp);
            return Err(MediaIoError::Process(
                String::from_utf8_lossy(&output.stderr).to_string(),
            ));
        }

        crate::deliver(&tmp, &file)?;
        let _ = self.enforce_lru_budget();
        Ok(file)
    }

    /// 获取或生成预览窗口能直接播放的 faststart MP4 播放代理（保留完整音轨）
    ///
    /// 优先执行 0.2s 级无损重封装（H.264 直接 copy，HEVC 补 hvc1 标签，AAC 直接 copy 否则转 AAC 192k），
    /// 若编码不被原生硬解支持（如 VP9/AV1）则重新编码为 H.264（先硬件，再软件）。
    /// Windows 的网页组件不一定能播 HEVC（取决于显卡和系统扩展），一律重新编码。
    pub fn get_or_build_playable_video(&self, path: &Path) -> MediaIoResult<PathBuf> {
        let key = self.cache_key(path, "playable_video_av_faststart_v2");
        let file = self.root_dir.join(format!("{key}_video.mp4"));
        if file.exists() {
            return Ok(file);
        }
        let tmp = self.temp_path(&key, "video.tmp.mp4");
        let file_url = format!("file:{}", path.display());
        let ffmpeg = resolve_ffmpeg_bin();

        let probe = probe_media_file(path).ok();
        let video_codec = probe
            .as_ref()
            .and_then(|p| p.video_codec.as_deref())
            .unwrap_or("")
            .to_ascii_lowercase();
        let audio_codec = probe
            .as_ref()
            .and_then(|p| p.audio_codec.as_deref())
            .unwrap_or("")
            .to_ascii_lowercase();
        let has_audio = probe.as_ref().map(|p| p.has_audio).unwrap_or(false);

        // 1. 若原视频已是 H.264 或 HEVC，优先无损重封装 + faststart（保留完整音轨）
        if video_codec == "h264" || (video_codec == "hevc" && !cfg!(windows)) {
            let mut remux = command(&ffmpeg);
            remux.args([
                "-v",
                "error",
                "-nostdin",
                "-protocol_whitelist",
                "file",
                "-i",
                &file_url,
                "-map",
                "0:v:0",
                "-c:v",
                "copy",
            ]);
            if video_codec == "hevc" {
                remux.args(["-tag:v", "hvc1"]);
            }
            if has_audio {
                remux.args(["-map", "0:a:0?"]);
                if audio_codec == "aac" {
                    remux.args(["-c:a", "copy"]);
                } else {
                    remux.args(["-c:a", "aac", "-b:a", "192k", "-ac", "2", "-ar", "48000"]);
                }
            } else {
                remux.arg("-an");
            }
            remux
                .args(["-movflags", "+faststart", "-f", "mp4", "-y"])
                .arg(&tmp);
            if let Ok(out) = remux.output() {
                if out.status.success() && tmp.is_file() {
                    crate::deliver(&tmp, &file)?;
                    let _ = self.enforce_lru_budget();
                    return Ok(file);
                }
            }
            let _ = std::fs::remove_file(&tmp);
        }

        // 2. 硬件编码兜底（Apple VideoToolbox 极速硬编，保留原帧率、最高 1080p 与完整音轨）
        let run_transcode = |encoder: &str| -> std::io::Result<std::process::Output> {
            let mut cmd = command(&ffmpeg);
            cmd.args([
                "-v",
                "error",
                "-nostdin",
                "-protocol_whitelist",
                "file",
                "-i",
                &file_url,
                "-map",
                "0:v:0",
                "-vf",
                "scale='min(1920,iw)':'min(1080,ih)':force_original_aspect_ratio=decrease:force_divisible_by=2",
                "-pix_fmt",
                "yuv420p",
            ])
            .args(crate::h264_encoder_args(encoder, "8000k", &["-preset", "ultrafast", "-crf", "22"]));
            if has_audio {
                cmd.args([
                    "-map", "0:a:0?", "-c:a", "aac", "-b:a", "192k", "-ac", "2", "-ar", "48000",
                ]);
            } else {
                cmd.arg("-an");
            }
            cmd.args(["-movflags", "+faststart", "-f", "mp4", "-y"])
                .arg(&tmp)
                .output()
        };

        let mut output = run_transcode(crate::hardware_h264_encoder())?;
        if !output.status.success() {
            let _ = std::fs::remove_file(&tmp);
            output = run_transcode(crate::software_h264_encoder())?;
        }
        if !output.status.success() {
            let _ = std::fs::remove_file(&tmp);
            return Err(MediaIoError::Process(
                String::from_utf8_lossy(&output.stderr).to_string(),
            ));
        }

        crate::deliver(&tmp, &file)?;
        let _ = self.enforce_lru_budget();
        Ok(file)
    }

    /// 按最近修改时间执行 LRU 容量驱逐
    pub fn enforce_lru_budget(&self) -> MediaIoResult<u64> {
        let mut entries: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
        let mut total = 0_u64;
        for entry in std::fs::read_dir(&self.root_dir)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            if !meta.is_file() {
                continue;
            }
            let len = meta.len();
            let modified = meta.modified().unwrap_or(UNIX_EPOCH);
            total += len;
            entries.push((entry.path(), len, modified));
        }
        if total <= self.budget_bytes {
            return Ok(0);
        }
        entries.sort_by_key(|(_, _, modified)| *modified);
        let mut evicted = 0_u64;
        for (path, len, _) in entries {
            if total <= self.budget_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
                evicted += len;
            }
        }
        Ok(evicted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn concurrent_requests_never_rewrite_a_delivered_video() {
        let dir = std::env::temp_dir().join(format!("oc_cache_race_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("in.mkv");
        let made = Command::new(resolve_ffmpeg_bin())
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=640x360:r=30:d=8"])
            .args(crate::h264_encoder_args(crate::software_h264_encoder(), "20M", &["-preset", "ultrafast"]))
            .arg(&src)
            .status()
            .is_ok_and(|s| s.success());
        if made {
            let cache = DerivativeCache::new(dir.join("cache")).unwrap();
            std::thread::scope(|s| {
                for i in 0..6 {
                    let (cache, src) = (&cache, &src);
                    s.spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(i * 8));
                        let out = cache.get_or_build_playable_video(src).unwrap();
                        // 交付之后就必须一直是完整文件
                        for _ in 0..3 {
                            let info = probe_media_file(&out).unwrap();
                            assert!((info.duration_sec.unwrap() - 8.0).abs() < 0.1);
                        }
                    });
                }
            });
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
