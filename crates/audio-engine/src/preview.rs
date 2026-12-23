//! 实时预览混音：按时间轴窗口（几百毫秒到数秒）混出与导出完全一致的 48kHz 立体声 PCM，
//! 交给前端 Web Audio 无缝排队播放。声音不再依赖 `<video>` / `<audio>` 元素的 seek，
//! 跳剪点是采样级连续的（含切点去爆音），并作为预览的主时钟。
//!
//! 源音频读取顺序：规整 PCM 缓存（任意位置零解码、采样精确）→ 尚未就绪时按区间即时解码兜底，
//! 同时在后台线程生成规整 PCM。

use crate::{mix_timeline_window, AudioEngineSpec, DecodedAudioSource, PcmSpan, INTERNAL_SAMPLE_RATE};
use opencut_core::ProjectDoc;
use opencut_media_io::{extract_pcm_f32_range, read_conformed_pcm, DerivativeCache};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub struct PreviewAudioMixer {
    cache: Arc<DerivativeCache>,
    building: Arc<Mutex<HashSet<PathBuf>>>,
    failed: Arc<Mutex<HashSet<PathBuf>>>,
}

impl PreviewAudioMixer {
    pub fn new(cache: Arc<DerivativeCache>) -> Self {
        Self {
            cache,
            building: Arc::new(Mutex::new(HashSet::new())),
            failed: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// 混音活跃时间轴 `[start_frame, start_frame + frame_count)`，返回交错立体声 f32
    pub fn mix_window(&self, doc: &ProjectDoc, start_frame: i64, frame_count: i64) -> Vec<f32> {
        // 复合片段展开成虚拟片段后再混音
        let flat = opencut_core::compound::flatten_active(doc);
        let doc = flat.as_ref().unwrap_or(doc);
        let spec = AudioEngineSpec::default();
        let Some(tl) = doc
            .timelines
            .iter()
            .find(|t| t.id == doc.active_timeline_id)
            .or_else(|| doc.timelines.first())
        else {
            let samples = (frame_count.max(0) as f64 * spec.sample_rate as f64 / 30.0).round() as usize;
            return vec![0.0; samples * 2];
        };
        let needed = crate::window_source_ranges(tl, start_frame, frame_count);

        let asset_paths: HashMap<&str, &str> = doc
            .assets
            .iter()
            .map(|a| (a.id.as_str(), a.original_file_path.as_deref().unwrap_or(a.src.as_str())))
            .collect();

        let mut sources: HashMap<String, DecodedAudioSource> = HashMap::new();
        for (asset_id, ranges) in needed {
            let Some(path) = asset_paths.get(asset_id.as_str()) else {
                continue;
            };
            let path = Path::new(path);
            let spans = ranges.into_iter().filter_map(|(s, e)| self.read_span(path, s, e)).collect();
            if let Some(source) = crate::source_from_spans(spans) {
                sources.insert(asset_id, source);
            }
        }

        mix_timeline_window(tl, &sources, start_frame, frame_count, &spec)
    }

    fn read_span(&self, path: &Path, start_sec: f64, end_sec: f64) -> Option<PcmSpan> {
        let sr = INTERNAL_SAMPLE_RATE as f64;
        let start_frame = (start_sec * sr).floor().max(0.0) as u64;
        let frames = ((end_sec - start_sec) * sr).ceil().max(1.0) as u64;
        if let Some(pcm_path) = self.cache.conformed_pcm_if_ready(path) {
            if let Ok(interleaved) = read_conformed_pcm(&pcm_path, start_frame, frames) {
                return Some(PcmSpan {
                    src_offset_frames: start_frame as usize,
                    interleaved,
                });
            }
        }
        self.ensure_conformed_in_background(path);
        if self.failed.lock().map(|f| f.contains(path)).unwrap_or(false) {
            return None;
        }
        let start = start_frame as f64 / sr;
        extract_pcm_f32_range(path, INTERNAL_SAMPLE_RATE, 2, start, Some(frames as f64 / sr))
            .ok()
            .map(|interleaved| PcmSpan {
                src_offset_frames: start_frame as usize,
                interleaved,
            })
    }

    /// 后台为素材生成规整 PCM；无音轨等失败会记入 failed，之后不再反复尝试
    pub fn ensure_conformed_in_background(&self, path: &Path) {
        let path = path.to_path_buf();
        if self.cache.conformed_pcm_if_ready(&path).is_some() {
            return;
        }
        {
            let Ok(mut building) = self.building.lock() else {
                return;
            };
            if building.contains(&path) || self.failed.lock().map(|f| f.contains(&path)).unwrap_or(true) {
                return;
            }
            building.insert(path.clone());
        }
        let cache = Arc::clone(&self.cache);
        let building = Arc::clone(&self.building);
        let failed = Arc::clone(&self.failed);
        let _ = std::thread::Builder::new()
            .name("opencut-conform-pcm".into())
            .spawn(move || {
                if cache.build_conformed_pcm(&path).is_err() {
                    if let Ok(mut f) = failed.lock() {
                        f.insert(path.clone());
                    }
                }
                if let Ok(mut b) = building.lock() {
                    b.remove(&path);
                }
            });
    }

    /// 提前为工程内全部音视频素材生成规整 PCM（导入素材 / 打开工程后调用）
    pub fn prewarm(&self, doc: &ProjectDoc) {
        let flat = opencut_core::compound::flatten_active(doc);
        let doc = flat.as_ref().unwrap_or(doc);
        for asset in &doc.assets {
            if matches!(asset.kind, opencut_core::MediaKind::Video | opencut_core::MediaKind::Audio) {
                let path = asset.original_file_path.as_deref().unwrap_or(asset.src.as_str());
                self.ensure_conformed_in_background(Path::new(path));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencut_core::{ClipFilters, ClipKind, ClipTransform, MediaAsset, MediaKind, TimelineItem};
    use opencut_media_io::extract_pcm_f32;
    use std::process::Command;

    fn clip(id: &str, start: i64, dur: i64, src_in: i64) -> TimelineItem {
        TimelineItem {
            id: id.into(),
            kind: ClipKind::Video,
            track_id: "V1".into(),
            start_frame: start,
            duration_in_frames: dur,
            src_in_frame: src_in,
            playback_rate: 1.0,
            source_asset_id: Some("a".into()),
            text: None,
            transform: ClipTransform::default(),
            filters: ClipFilters::default(),
            volume: 1.0,
            fade_in_frames: 0,
            fade_out_frames: 0,
            disabled: false,
            label: None,
            link_group: None,
            audio_detached: false,
            preserve_pitch: true,
            reversed_from: None,
            caption_source: None,
        }
    }

    #[test]
    fn windowed_preview_mix_matches_full_mix_across_jump_cuts() {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let tmp = std::env::temp_dir().join(format!("opencut_preview_mix_{id}"));
        std::fs::create_dir_all(&tmp).unwrap();
        let src = tmp.join("speech.wav");
        // 频率随时间变化的扫频音：不同源位置的采样各不相同，错位会被立刻发现
        let ok = Command::new(opencut_media_io::resolve_ffmpeg_bin())
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "aevalsrc=0.5*sin(2*PI*(200+100*t)*t):s=48000:d=12", "-ac", "2"])
            .arg(&src)
            .status()
            .unwrap();
        assert!(ok.success());

        let mut doc = ProjectDoc::new("preview mix");
        doc.assets.push(MediaAsset {
            id: "a".into(),
            kind: MediaKind::Audio,
            name: "speech.wav".into(),
            src: src.to_string_lossy().to_string(),
            original_file_path: Some(src.to_string_lossy().to_string()),
            duration_sec: Some(12.0),
            width: None,
            height: None,
            fps: None,
            source_content_hash: None,
        });
        // 三段跳剪 + 一段调换语序（后面的内容提到前面），模拟 AI 粗剪结果
        let tl = &mut doc.timelines[0];
        tl.fps = 30;
        tl.items.push(clip("c1", 0, 45, 240));
        tl.items.push(clip("c2", 45, 30, 15));
        tl.items.push(clip("c3", 75, 40, 120));
        tl.items.push(clip("c4", 115, 20, 160));

        let cache = Arc::new(DerivativeCache::new(tmp.join("cache")).unwrap());
        cache.build_conformed_pcm(&src).unwrap();
        let mixer = PreviewAudioMixer::new(Arc::clone(&cache));

        // 以不对齐切点的窗口（7 帧）逐段混音再拼接
        let mut windowed = Vec::new();
        let mut f = 0;
        while f < 135 {
            let n = 7.min(135 - f);
            windowed.extend(mixer.mix_window(&doc, f, n));
            f += n;
        }

        let full_src = extract_pcm_f32(&src, 48_000, 2).unwrap();
        let mut map = HashMap::new();
        map.insert(
            "a".to_string(),
            DecodedAudioSource {
                sample_rate: 48_000,
                channels: 2,
                interleaved: full_src,
                kept_segments: None,
                src_offset_frames: 0,
                extra_spans: Vec::new(),
            },
        );
        let full = mix_timeline_window(&doc.timelines[0], &map, 0, 135, &AudioEngineSpec::default());

        assert_eq!(windowed.len(), full.len(), "分窗拼接后的采样数必须与整段一致（无缝）");

        // 窗口分界恰好落在每个切点上（交叉淡化的 handle 跨窗口）也必须一致
        let mut aligned = Vec::new();
        for (s, e) in [(0, 45), (45, 75), (75, 115), (115, 135)] {
            aligned.extend(mixer.mix_window(&doc, s, e - s));
        }
        let aligned_diff = aligned
            .iter()
            .zip(&full)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(aligned_diff < 2e-3, "切点对齐窗口分界时最大偏差 {aligned_diff}");
        let max_diff = windowed
            .iter()
            .zip(&full)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(max_diff < 2e-3, "分窗混音与整段混音最大偏差 {max_diff}");
        assert!(windowed.iter().any(|s| s.abs() > 0.3), "应有实际声音");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 变速 + 闪避 + 过载同时存在时，按小窗口预览也应与整段混音一致
    #[test]
    fn windowed_preview_matches_full_mix_with_speed_ducking_and_overload() {
        let tmp = std::env::temp_dir().join(format!("opencut_preview_mix2_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let src = tmp.join("s.wav");
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "aevalsrc=0.6*sin(2*PI*(200+60*t)*t)*lt(mod(t\\,3)\\,2):s=48000:d=20", "-ac", "2"])
            .arg(&src)
            .status()
            .unwrap();
        assert!(ok.success());
        let mut doc = ProjectDoc::new("mix");
        doc.assets.push(opencut_media_io::register_local_media(&src).unwrap());
        doc.assets[0].id = "a".into();
        let tl = &mut doc.timelines[0];
        tl.fps = 30;
        let mut fast = clip("c1", 0, 120, 30);
        fast.playback_rate = 1.5;
        fast.volume = 1.9;
        let mut music = clip("c2", 0, 150, 300);
        music.track_id = "A2".into();
        tl.items.push(fast);
        tl.items.push(music);
        tl.tracks.get_mut("A2").unwrap().ducking = true;

        let cache = Arc::new(DerivativeCache::new(tmp.join("cache")).unwrap());
        cache.build_conformed_pcm(&src).unwrap();
        let mixer = PreviewAudioMixer::new(Arc::clone(&cache));
        let full = mixer.mix_window(&doc, 0, 150);
        let mut windowed = Vec::new();
        for f in (0..150).step_by(10) {
            windowed.extend(mixer.mix_window(&doc, f, 10));
        }
        assert_eq!(windowed.len(), full.len());
        let diff = windowed.iter().zip(&full).map(|(a, b)| (a - b).abs()).fold(0.0_f32, f32::max);
        assert!(diff < 2e-3, "最大偏差 {diff}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mono_source_plays_at_its_original_level_on_both_sides() {
        let tmp = std::env::temp_dir().join(format!("opencut_mono_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        for (name, layout) in [("mono.wav", "1"), ("stereo.wav", "2")] {
            let src = tmp.join(name);
            let expr = if layout == "1" { "aevalsrc=0.7*sin(2*PI*440*t):s=48000:d=2" } else { "aevalsrc=0.7*sin(2*PI*440*t)|0.7*sin(2*PI*440*t):s=48000:d=2" };
            assert!(Command::new("ffmpeg").args(["-v", "error", "-y", "-f", "lavfi", "-i", expr]).arg(&src).status().unwrap().success());
            let cache = DerivativeCache::new(tmp.join("cache")).unwrap();
            let conformed = read_conformed_pcm(&cache.build_conformed_pcm(&src).unwrap(), 24_000, 4_800).unwrap();
            let direct = extract_pcm_f32_range(&src, 48_000, 2, 0.5, Some(0.1)).unwrap();
            for pcm in [conformed, direct] {
                for ch in 0..2 {
                    let peak = pcm.iter().skip(ch).step_by(2).fold(0.0_f32, |m, v| m.max(v.abs()));
                    assert!((peak - 0.7).abs() < 0.01, "{name} 声道 {ch}: {peak}");
                }
            }
        }
        // 同样的声音，单声道与双声道测得的响度一致（响度标准化后音量相同）
        let l = |n: &str| opencut_media_io::measure_integrated_loudness(&tmp.join(n)).unwrap();
        assert!((l("mono.wav") - l("stereo.wav")).abs() < 0.2, "{} / {}", l("mono.wav"), l("stereo.wav"));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
