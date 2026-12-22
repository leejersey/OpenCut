//! 统一 ASR 配置（本地 GGML 模型 / 云端 OpenAI 兼容 ASR）与云端转写运行时
//!
//! 云端模式兼容所有 OpenAI `/v1/audio/transcriptions` 协议端点：
//! - Groq (`https://api.groq.com/openai/v1`, `whisper-large-v3-turbo`)
//! - 硅基流动 SiliconFlow (`https://api.siliconflow.cn/v1`, `FunAudioLLM/SenseVoiceSmall`)
//! - OpenAI (`https://api.openai.com/v1`, `whisper-1` / `gpt-4o-transcribe`)
//! - 任意自定义兼容中转服务

use crate::asr_types::{LocalTranscribeRequest, LocalTranscribeResponse};
use crate::word_segments::{words_to_segments_and_cues, TranscriptSegment, TranscriptWord};
use crate::{InferenceError, InferenceResult};
use opencut_core::CaptionCue;
use opencut_media_io::{detect_audio_silences, probe_media_file, resolve_ffmpeg_bin};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AsrSettings {
    /// `"local"` 或 `"cloud"`
    pub provider: String,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub local_model_path: Option<String>,
    /// `"groq"` | `"siliconflow"` | `"openai"` | `"custom"`
    #[serde(default = "default_cloud_preset")]
    pub cloud_preset: String,
    #[serde(default = "default_cloud_base_url")]
    pub cloud_base_url: String,
    #[serde(default)]
    pub cloud_api_key: String,
    #[serde(default = "default_cloud_model")]
    pub cloud_model: String,
}

fn default_cloud_preset() -> String {
    "groq".into()
}

fn default_cloud_base_url() -> String {
    "https://api.groq.com/openai/v1".into()
}

fn default_cloud_model() -> String {
    "whisper-large-v3-turbo".into()
}

impl Default for AsrSettings {
    fn default() -> Self {
        Self {
            provider: "local".into(),
            language: "zh".into(),
            local_model_path: None,
            cloud_preset: default_cloud_preset(),
            cloud_base_url: default_cloud_base_url(),
            cloud_api_key: String::new(),
            cloud_model: default_cloud_model(),
        }
    }
}

/// 将一句文本拆分为词级 token（中文按单字、英文/数字按词、标点归属前词），并按发音权重分配起止毫秒
fn split_text_into_timed_words(text: &str, start_ms: u64, end_ms: u64) -> Vec<TranscriptWord> {
    let mut tokens: Vec<String> = Vec::new();
    let mut ascii_buf = String::new();

    let flush_ascii = |buf: &mut String, out: &mut Vec<String>| {
        if !buf.is_empty() {
            out.push(std::mem::take(buf));
        }
    };

    for ch in text.chars() {
        if ch.is_whitespace() {
            flush_ascii(&mut ascii_buf, &mut tokens);
        } else if ch.is_ascii_alphanumeric() || ch == '\'' || ch == '-' {
            ascii_buf.push(ch);
        } else if matches!(
            ch,
            '，' | '。' | '！' | '？' | '、' | '；' | '：' | ',' | '.' | '!' | '?' | ';' | ':' | '”' | '’' | ')' | '）'
        ) {
            flush_ascii(&mut ascii_buf, &mut tokens);
            if let Some(last) = tokens.last_mut() {
                last.push(ch);
            }
        } else if matches!(ch, '“' | '‘' | '(' | '（') {
            flush_ascii(&mut ascii_buf, &mut tokens);
        } else {
            flush_ascii(&mut ascii_buf, &mut tokens);
            tokens.push(ch.to_string());
        }
    }
    flush_ascii(&mut ascii_buf, &mut tokens);

    if tokens.is_empty() {
        return vec![TranscriptWord {
            text: text.to_string(),
            start_ms,
            end_ms: end_ms.max(start_ms + 80),
        }];
    }

    let total_span = end_ms.saturating_sub(start_ms).max(80);
    let weights: Vec<u64> = tokens
        .iter()
        .map(|t| {
            let clean_len = t
                .chars()
                .filter(|c| c.is_alphanumeric())
                .count()
                .max(1) as u64;
            let is_cjk = t.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
            if is_cjk {
                clean_len * 2
            } else {
                clean_len.clamp(2, 6)
            }
        })
        .collect();
    let total_w: u64 = weights.iter().sum::<u64>().max(1);

    let mut acc = 0_u64;
    let mut out = Vec::with_capacity(tokens.len());
    for (tok, w) in tokens.into_iter().zip(weights.into_iter()) {
        let ws = start_ms + (total_span * acc) / total_w;
        acc += w;
        let we = (start_ms + (total_span * acc) / total_w).max(ws + 40);
        out.push(TranscriptWord {
            text: tok,
            start_ms: ws,
            end_ms: we.min(end_ms.max(ws + 40)),
        });
    }
    out
}

/// 将云端 OpenAI 兼容 `/audio/transcriptions` JSON 响应解析为统一的词级/句级结构
pub fn parse_cloud_asr_json(
    raw_json: &str,
    offset_ms: u64,
    chunk_duration_sec: f64,
    max_chars_per_cue: usize,
) -> InferenceResult<(Vec<TranscriptSegment>, Vec<CaptionCue>)> {
    let val: Value = serde_json::from_str(raw_json)
        .map_err(|e| InferenceError::Execution(format!("解析云端 ASR 返回 JSON 失败: {e} | 原始响应: {}", raw_json.chars().take(200).collect::<String>())))?;

    if let Some(err_obj) = val.get("error") {
        let msg = err_obj
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| err_obj.to_string());
        return Err(InferenceError::Execution(format!("云端 ASR API 返回错误: {msg}")));
    }

    // 1. 优先解析词级 words（最精准，支持逐字/逐词时间戳；保持说话原序并做单调夹紧，防范 Whisper DTW 局部回退）
    if let Some(words_arr) = val.get("words").and_then(Value::as_array) {
        if !words_arr.is_empty() {
            let mut words = Vec::with_capacity(words_arr.len());
            let mut prev_end_ms = offset_ms;
            for w in words_arr {
                let text = w
                    .get("word")
                    .or_else(|| w.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if text.is_empty() {
                    continue;
                }
                let s = w.get("start").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
                let e = w.get("end").and_then(Value::as_f64).unwrap_or(s + 0.08).max(s + 0.04);
                let raw_s = offset_ms + (s * 1000.0).round() as u64;
                let raw_e = offset_ms + (e * 1000.0).round() as u64;
                let mono_s = raw_s.max(prev_end_ms);
                let mono_e = raw_e.max(mono_s + 30);
                prev_end_ms = mono_e;
                words.push(TranscriptWord {
                    text: text.to_string(),
                    start_ms: mono_s,
                    end_ms: mono_e,
                });
            }
            if !words.is_empty() {
                return Ok(words_to_segments_and_cues(&words, max_chars_per_cue));
            }
        }
    }

    // 2. 其次解析句级 segments（Groq / OpenAI verbose_json 必有）
    if let Some(segs_arr) = val.get("segments").and_then(Value::as_array) {
        if !segs_arr.is_empty() {
            let mut segments = Vec::new();
            let mut cues = Vec::new();
            for (idx, seg) in segs_arr.iter().enumerate() {
                let text = seg
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if text.is_empty() {
                    continue;
                }
                let s = seg.get("start").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
                let e = seg
                    .get("end")
                    .and_then(Value::as_f64)
                    .unwrap_or(s + 0.5)
                    .max(s + 0.2);
                let start_ms = offset_ms + (s * 1000.0).round() as u64;
                let end_ms = offset_ms + (e * 1000.0).round() as u64;
                let n = idx + 1;
                segments.push(TranscriptSegment {
                    id: format!("seg_{n}"),
                    start_ms,
                    end_ms,
                    text: text.to_string(),
                    words: split_text_into_timed_words(text, start_ms, end_ms),
                });
                cues.push(CaptionCue {
                    id: format!("cue_{n}"),
                    start_ms,
                    end_ms,
                    text: text.to_string(),
                });
            }
            if !segments.is_empty() {
                return Ok((segments, cues));
            }
        }
    }

    // 3. 兜底解析纯文本响应（如部分不返回时间戳的 SenseVoice 端点：按标点均匀分配时间）
    if let Some(full_text) = val.get("text").and_then(Value::as_str) {
        let trimmed = full_text.trim();
        if !trimmed.is_empty() {
            let sentences: Vec<String> = trimmed
                .split_inclusive(|c| matches!(c, '。' | '！' | '？' | '!' | '?' | '\n'))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let parts = if sentences.is_empty() {
                vec![trimmed.to_string()]
            } else {
                sentences
            };
            let total_chars: usize = parts.iter().map(|p| p.chars().count().max(1)).sum();
            let total_ms = (chunk_duration_sec.max(1.0) * 1000.0).round() as u64;
            let mut segments = Vec::new();
            let mut cues = Vec::new();
            let mut acc_chars = 0_usize;

            for (idx, part) in parts.into_iter().enumerate() {
                let len = part.chars().count().max(1);
                let s_ms = offset_ms + (total_ms * (acc_chars as u64)) / (total_chars.max(1) as u64);
                acc_chars += len;
                let e_ms = (offset_ms + (total_ms * (acc_chars as u64)) / (total_chars.max(1) as u64))
                    .max(s_ms + 300);
                let n = idx + 1;
                segments.push(TranscriptSegment {
                    id: format!("seg_{n}"),
                    start_ms: s_ms,
                    end_ms: e_ms,
                    text: part.clone(),
                    words: split_text_into_timed_words(&part, s_ms, e_ms),
                });
                cues.push(CaptionCue {
                    id: format!("cue_{n}"),
                    start_ms: s_ms,
                    end_ms: e_ms,
                    text: part,
                });
            }
            return Ok((segments, cues));
        }
    }

    Ok((Vec::new(), Vec::new()))
}

/// 检测云端 ASR JSON 是否包含真实的词级/句级时间戳
pub fn cloud_asr_json_has_timestamps(raw_json: &str) -> bool {
    let Ok(val) = serde_json::from_str::<Value>(raw_json) else {
        return false;
    };
    let has_words = val
        .get("words")
        .and_then(Value::as_array)
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    let has_segs = val
        .get("segments")
        .and_then(Value::as_array)
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    has_words || has_segs
}

/// 将单次顺序解码得到的 16kHz mono PCM16 WAV 落盘（杜绝 MP4 `-ss` 跳关键帧引起的时间戳偏移）
fn extract_full_wav_16k(media_path: &Path, out_wav: &Path) -> InferenceResult<()> {
    let file_url = format!("file:{}", media_path.display());
    let output = Command::new(resolve_ffmpeg_bin())
        .args([
            "-v",
            "error",
            "-nostdin",
            "-protocol_whitelist",
            "file",
            "-i",
            &file_url,
            "-vn",
            "-af",
            &opencut_media_io::aligned_audio_filter(16_000),
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "pcm_s16le",
            "-y",
        ])
        .arg(out_wav)
        .output()
        .map_err(|e| InferenceError::Execution(format!("启动 ffmpeg 提取 16kHz WAV 失败: {e}")))?;

    if !output.status.success() {
        return Err(InferenceError::Execution(format!(
            "提取 16kHz WAV 失败: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(())
}

/// 从无压缩 16kHz WAV 上按精准毫秒位置切片并编码为 64kbps MP3（0 关键帧偏移）
fn slice_wav_to_mp3(
    wav_path: &Path,
    out_mp3: &Path,
    start_sec: f64,
    duration_sec: Option<f64>,
) -> InferenceResult<()> {
    let file_url = format!("file:{}", wav_path.display());
    let mut cmd = Command::new(resolve_ffmpeg_bin());
    cmd.args(["-v", "error", "-nostdin"]);
    if start_sec > 0.001 {
        cmd.args(["-ss", &format!("{start_sec:.3}")]);
    }
    cmd.args(["-protocol_whitelist", "file", "-i", &file_url]);
    if let Some(dur) = duration_sec {
        cmd.args(["-t", &format!("{dur:.3}")]);
    }
    let output = cmd
        .args([
            "-vn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "64k",
            "-y",
        ])
        .arg(out_mp3)
        .output()
        .map_err(|e| InferenceError::Execution(format!("切片编码云端 ASR 音频失败: {e}")))?;

    if !output.status.success() {
        return Err(InferenceError::Execution(format!(
            "切片编码云端 ASR 音频失败: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(())
}

/// 调用 OpenAI 兼容 `/audio/transcriptions` 接口上传单个音频切片
fn call_cloud_asr_endpoint(
    endpoint: &str,
    api_key: &str,
    model: &str,
    effective_lang: Option<&str>,
    audio_file: &Path,
) -> InferenceResult<String> {
    let mut curl = Command::new("curl");
    curl.args([
        "-sS",
        "--max-time",
        "180",
        "-X",
        "POST",
        endpoint,
        "-H",
        &format!("Authorization: Bearer {api_key}"),
        "-F",
        &format!("file=@{}", audio_file.to_string_lossy()),
        "-F",
        &format!("model={model}"),
        "-F",
        "response_format=verbose_json",
        "-F",
        "timestamp_granularities[]=word",
        "-F",
        "timestamp_granularities[]=segment",
    ]);
    if let Some(lang) = effective_lang {
        curl.args(["-F", &format!("language={lang}")]);
    }

    let out = curl
        .output()
        .map_err(|e| InferenceError::Execution(format!("调用 curl 请求云端 ASR 失败: {e}")))?;

    if !out.status.success() {
        let err_msg = String::from_utf8_lossy(&out.stderr).to_string();
        return Err(InferenceError::Execution(format!(
            "云端 ASR 网络请求失败: {err_msg}"
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// 将检测到的真实说话段按自然句长（合并极短间隙 <=0.22s，单段最长 15s）规划为对齐窗口
pub fn build_speech_alignment_windows(
    speech_segments: &[(f64, f64)],
    total_dur_sec: f64,
) -> Vec<(f64, f64)> {
    let mut merged: Vec<(f64, f64)> = Vec::new();
    for &(s, e) in speech_segments {
        let cs = (s - 0.06).max(0.0);
        let ce = (e + 0.06).min(total_dur_sec);
        if ce <= cs + 0.12 {
            continue;
        }
        if let Some(last) = merged.last_mut() {
            if cs <= last.1 + 0.22 && (ce - last.0) <= 14.0 {
                last.1 = last.1.max(ce);
                continue;
            }
        }
        merged.push((cs, ce));
    }

    // 超长连续无停顿段按 15s 切开，避免单段无时间戳过粗
    let mut windows = Vec::new();
    for (s, e) in merged {
        let mut cur = s;
        while cur < e - 0.15 {
            let next = (cur + 15.0).min(e);
            windows.push((cur, next));
            cur = next;
        }
    }
    windows
}

/// 针对只返回纯文本无时间戳的云端模型（如硅基流动 SenseVoiceSmall），按真实发声窗口分段识别并绑定精确毫秒起止时间
fn transcribe_plain_text_model_aligned(
    wav_path: &Path,
    tmp_dir: &Path,
    total_dur_sec: f64,
    endpoint: &str,
    api_key: &str,
    model: &str,
    effective_lang: Option<&str>,
    max_chars_per_cue: usize,
) -> InferenceResult<(Vec<TranscriptSegment>, Vec<CaptionCue>)> {
    let raw_speech: Vec<(f64, f64)> = detect_audio_silences(wav_path, -32.0, 0.38)
        .map(|rep| {
            rep.speech_segments
                .into_iter()
                .map(|s| (s.start_sec, s.end_sec))
                .collect()
        })
        .unwrap_or_default();

    let mut windows = build_speech_alignment_windows(&raw_speech, total_dur_sec);
    if windows.is_empty() {
        let mut cur = 0.0;
        while cur < total_dur_sec - 0.1 {
            let next = (cur + 15.0).min(total_dur_sec);
            windows.push((cur, next));
            cur = next;
        }
    }

    let mut all_segments = Vec::new();
    let mut all_cues = Vec::new();

    // 4 并发批量请求云端识别真实语音段，兼顾速度与 API 限流稳定
    for batch_start in (0..windows.len()).step_by(4) {
        let batch_end = (batch_start + 4).min(windows.len());
        let batch_results: Vec<InferenceResult<(Vec<TranscriptSegment>, Vec<CaptionCue>)>> =
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(batch_end - batch_start);
                for idx in batch_start..batch_end {
                    let (ws, we) = windows[idx];
                    let slice_path = tmp_dir.join(format!("speech_{idx}.mp3"));
                    handles.push(scope.spawn(move || {
                        let dur = (we - ws).max(0.15);
                        slice_wav_to_mp3(wav_path, &slice_path, ws, Some(dur))?;
                        let body =
                            call_cloud_asr_endpoint(endpoint, api_key, model, effective_lang, &slice_path)?;
                        let _ = std::fs::remove_file(&slice_path);
                        let offset_ms = (ws * 1000.0).round() as u64;
                        parse_cloud_asr_json(&body, offset_ms, dur, max_chars_per_cue)
                    }));
                }
                handles
                    .into_iter()
                    .map(|h| {
                        h.join().unwrap_or_else(|_| {
                            Err(InferenceError::Execution("云端 ASR 并发识别线程异常".into()))
                        })
                    })
                    .collect()
            });

        for res in batch_results {
            let (segs, cues) = res?;
            for mut seg in segs {
                let n = all_segments.len() + 1;
                seg.id = format!("seg_{n}");
                all_segments.push(seg);
            }
            for mut cue in cues {
                let n = all_cues.len() + 1;
                cue.id = format!("cue_{n}");
                all_cues.push(cue);
            }
        }
    }

    Ok((all_segments, all_cues))
}

pub struct CloudAsrRuntime;

impl CloudAsrRuntime {
    pub fn transcribe_blocking(
        req: &LocalTranscribeRequest,
        settings: &AsrSettings,
    ) -> InferenceResult<LocalTranscribeResponse> {
        let base_url = settings.cloud_base_url.trim().trim_end_matches('/');
        let api_key = settings.cloud_api_key.trim();
        let model = settings.cloud_model.trim();

        if base_url.is_empty() || model.is_empty() {
            return Err(InferenceError::Unavailable(
                "云端 ASR 配置不完整：请在顶部「⚙ 设置 → ASR 语音转写」填写 Base URL 与模型名".into(),
            ));
        }
        if api_key.is_empty() {
            return Err(InferenceError::Unavailable(
                "尚未填写云端 ASR API Key：请在顶部「⚙ 设置 → ASR 语音转写」填入 API Key（支持硅基流动 / Groq / OpenAI）".into(),
            ));
        }

        let media_path = PathBuf::from(&req.media_path);
        if !media_path.exists() {
            return Err(InferenceError::Execution(format!(
                "媒体文件不存在: {}",
                media_path.display()
            )));
        }

        let total_dur_sec = probe_media_file(&media_path)
            .ok()
            .and_then(|p| p.duration_sec)
            .unwrap_or(60.0)
            .max(1.0);

        let run_id = uuid::Uuid::new_v4().simple().to_string();
        let tmp_dir = std::env::temp_dir().join(format!("opencut_cloud_asr_{run_id}"));
        std::fs::create_dir_all(&tmp_dir)
            .map_err(|e| InferenceError::Execution(e.to_string()))?;

        // 先单次顺序解码出精准 16kHz PCM16 WAV，彻底消除对 MP4/MOV 直接 -ss 的关键帧偏移
        let full_wav = tmp_dir.join("full_16k.wav");
        if let Err(err) = extract_full_wav_16k(&media_path, &full_wav) {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err(err);
        }

        let endpoint = if base_url.ends_with("/audio/transcriptions") {
            base_url.to_string()
        } else {
            format!("{base_url}/audio/transcriptions")
        };

        let effective_lang = req
            .language
            .as_deref()
            .filter(|s| !s.trim().is_empty() && *s != "auto")
            .or_else(|| {
                let s = settings.language.trim();
                if s.is_empty() || s == "auto" {
                    None
                } else {
                    Some(s)
                }
            });
        let max_chars = req.max_chars_per_cue.unwrap_or(24);

        // 对已知不返回时间戳的纯文本模型（如硅基流动 SenseVoiceSmall），直接走真实语音段精准对齐
        let known_plain_text_model = model.to_ascii_lowercase().contains("sensevoice");
        if known_plain_text_model {
            let aligned = transcribe_plain_text_model_aligned(
                &full_wav,
                &tmp_dir,
                total_dur_sec,
                &endpoint,
                api_key,
                model,
                effective_lang,
                max_chars,
            );
            let _ = std::fs::remove_dir_all(&tmp_dir);
            let (all_segments, all_cues) = aligned?;
            return Ok(LocalTranscribeResponse {
                used_backend: format!("cloud-asr ({} · 语音段精确对齐)", settings.cloud_preset),
                model_path: format!("{model} @ {base_url}"),
                segments: all_segments,
                cues: all_cues,
            });
        }

        // 16kHz 64kbps MP3 每分钟仅 ~0.48MB，从无压缩 WAV 上按 15 分钟精准切片（0 漂移）
        const CHUNK_SEC: f64 = 900.0;
        let mut all_segments: Vec<TranscriptSegment> = Vec::new();
        let mut all_cues: Vec<CaptionCue> = Vec::new();
        let mut offset_sec = 0.0_f64;
        let mut chunk_idx = 0_usize;

        while offset_sec < total_dur_sec - 0.1 || chunk_idx == 0 {
            let remaining = (total_dur_sec - offset_sec).max(1.0);
            let this_dur = remaining.min(CHUNK_SEC);
            let mp3_path = tmp_dir.join(format!("chunk_{chunk_idx}.mp3"));

            let res = slice_wav_to_mp3(
                &full_wav,
                &mp3_path,
                offset_sec,
                if total_dur_sec > CHUNK_SEC {
                    Some(this_dur)
                } else {
                    None
                },
            );
            if let Err(err) = res {
                let _ = std::fs::remove_dir_all(&tmp_dir);
                return Err(err);
            }

            let body = match call_cloud_asr_endpoint(
                &endpoint,
                api_key,
                model,
                effective_lang,
                &mp3_path,
            ) {
                Ok(b) => b,
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&tmp_dir);
                    return Err(e);
                }
            };

            // 若自定义/未知云端端点首次响应未携带真实时间戳且音频 > 20s，自动切换至真实语音段对齐，拒绝假均分时间
            if chunk_idx == 0 && total_dur_sec > 20.0 && !cloud_asr_json_has_timestamps(&body) {
                if let Err(err) = parse_cloud_asr_json(&body, 0, this_dur, max_chars) {
                    let _ = std::fs::remove_dir_all(&tmp_dir);
                    return Err(err);
                }
                let aligned = transcribe_plain_text_model_aligned(
                    &full_wav,
                    &tmp_dir,
                    total_dur_sec,
                    &endpoint,
                    api_key,
                    model,
                    effective_lang,
                    max_chars,
                );
                let _ = std::fs::remove_dir_all(&tmp_dir);
                let (aligned_segs, aligned_cues) = aligned?;
                return Ok(LocalTranscribeResponse {
                    used_backend: format!("cloud-asr ({} · 自动语音段对齐)", settings.cloud_preset),
                    model_path: format!("{model} @ {base_url}"),
                    segments: aligned_segs,
                    cues: aligned_cues,
                });
            }

            let offset_ms = (offset_sec * 1000.0).round() as u64;
            let (mut segs, mut cues) =
                parse_cloud_asr_json(&body, offset_ms, this_dur, max_chars).map_err(|e| {
                    let _ = std::fs::remove_dir_all(&tmp_dir);
                    e
                })?;

            for seg in &mut segs {
                let n = all_segments.len() + 1;
                seg.id = format!("seg_{n}");
                all_segments.push(seg.clone());
            }
            for cue in &mut cues {
                let n = all_cues.len() + 1;
                cue.id = format!("cue_{n}");
                all_cues.push(cue.clone());
            }

            offset_sec += CHUNK_SEC;
            chunk_idx += 1;
            if total_dur_sec <= CHUNK_SEC {
                break;
            }
        }

        let _ = std::fs::remove_dir_all(&tmp_dir);

        Ok(LocalTranscribeResponse {
            used_backend: format!("cloud-asr ({})", settings.cloud_preset),
            model_path: format!("{model} @ {base_url}"),
            segments: all_segments,
            cues: all_cues,
        })
    }
}

/// 根据用户选择的 ASR 设置统一执行转写（macOS 默认 Apple SpeechAnalyzer / Windows 本地 Whisper 或云端 ASR）
pub fn transcribe_with_settings(
    req: &LocalTranscribeRequest,
    settings: &AsrSettings,
) -> InferenceResult<LocalTranscribeResponse> {
    if settings.provider.eq_ignore_ascii_case("cloud") {
        CloudAsrRuntime::transcribe_blocking(req, settings)
    } else {
        let mut local_req = req.clone();
        if local_req.model_path.is_none() {
            local_req.model_path = settings.local_model_path.clone();
        }
        if local_req.language.is_none() && !settings.language.trim().is_empty() {
            local_req.language = Some(settings.language.clone());
        }
        #[cfg(target_os = "macos")]
        let local_res = crate::apple_speech::AppleSpeechRuntime::transcribe_blocking(&local_req);
        #[cfg(not(target_os = "macos"))]
        let local_res = crate::whisper::WhisperAsrRuntime::transcribe_blocking(&local_req);

        local_res.map_err(|err| match err {
            InferenceError::Unavailable(msg) => InferenceError::Unavailable(format!(
                "{msg}。你也可以在顶部「⚙ 设置 → ASR 语音转写」中切换到云端 ASR（如硅基流动 / Groq / OpenAI），填入 API Key 立即使用。"
            )),
            other => other,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cloud_verbose_json_words_with_offset() {
        let raw = r#"{
            "text": "大家好欢迎来到分享",
            "words": [
                {"word": "大家", "start": 0.2, "end": 0.6},
                {"word": "好，", "start": 0.6, "end": 0.9},
                {"word": "欢迎", "start": 2.1, "end": 2.5},
                {"word": "分享。", "start": 2.5, "end": 3.0}
            ]
        }"#;
        let (segs, cues) = parse_cloud_asr_json(raw, 10_000, 5.0, 22).expect("parse ok");
        assert_eq!(segs.len(), 2);
        assert_eq!(cues.len(), 2);
        assert_eq!(segs[0].start_ms, 10_200);
        assert_eq!(segs[1].start_ms, 12_100);
    }

    #[test]
    fn parses_cloud_segments_and_plain_text_fallback() {
        let raw_seg = r#"{
            "segments": [
                {"start": 1.0, "end": 3.5, "text": "第一句主流程"},
                {"start": 5.0, "end": 8.0, "text": "第二句重点总结"}
            ]
        }"#;
        let (segs, cues) = parse_cloud_asr_json(raw_seg, 0, 10.0, 22).expect("seg ok");
        assert_eq!(segs.len(), 2);
        assert_eq!(cues[0].text, "第一句主流程");
        assert_eq!(cues[1].start_ms, 5000);

        let raw_plain = r#"{"text": "先看第一个案例。再看第二个案例！"}"#;
        assert!(!cloud_asr_json_has_timestamps(raw_plain));
        assert!(cloud_asr_json_has_timestamps(raw_seg));
        let (psegs, _) = parse_cloud_asr_json(raw_plain, 0, 10.0, 22).expect("plain ok");
        assert_eq!(psegs.len(), 2);
        assert_eq!(psegs[0].text, "先看第一个案例。");

        let windows = build_speech_alignment_windows(&[(1.0, 3.0), (3.1, 5.0), (10.0, 12.0)], 20.0);
        assert_eq!(windows.len(), 2);
        assert!((windows[0].0 - 0.94).abs() < 1e-6);
        assert!((windows[0].1 - 5.06).abs() < 1e-6);
        assert!((windows[1].0 - 9.94).abs() < 1e-6);
    }
}
