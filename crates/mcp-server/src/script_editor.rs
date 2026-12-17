//! 对齐 OpenChatCut 的文档式 AI 剪辑引擎：`read_script` / `apply_script` / `clean_script` /
//! `find_transcript` / `read_captions` / `edit_captions` / `validate_timeline`。
//!
//! 核心原则（来自 0xsline/OpenChatCut 实战经验）：
//! 1. **禁止大模型手算浮点秒数切视频**：通过 `[sN]` 段落编号 + `~~删词~~` + 重排行顺序 + `[silence=Ns→Ms]`
//!    的 Markdown 脚本编辑表面完成语义剪辑，后端按词级毫秒时间戳原子重建时间轴片段并同步字幕。
//! 2. **支持任意多段已剪时间轴**：无论主轨当前是 1 段还是 30 段，均可无损二次精剪、删词、压气口与调语序。
//! 3. **机械清理与语义清理分层**：`clean_script` 只清确定无意义语气词（呃/额/um/uh/er/ah）和批量长停顿，
//!    绝不误删有语义的连接词；复杂口误/重拍交由 `read_script` + `apply_script` 处理。
//! 4. **改完必自查**：`validate_timeline` 提供确定性技术质检（黑缝/重叠/缺文件/字幕越界/超长行/残留长气口）
//!    并输出跳剪切点帧列表供 `view_timeline_frames` 看图复核。

use crate::ripple::{clear_captions_in_span, is_caption_item, ripple_linked_items, RippleMap, RippleSeg};
use opencut_core::{
    ClipFilters, ClipKind, ClipTransform, ProjectDoc, Timeline, TimelineItem,
};
use opencut_inference::{LocalTranscribeResponse, TranscriptWord};
use opencut_storage::ProjectStore;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// 确定无意义语气词（严格遵循 OpenChatCut talking-head-guide：不碰 `然后/就是/对/所以/但是/那个` 等上下文词）
const FIXED_FILLERS: &[&str] = &["um", "uh", "er", "ah", "呃", "额"];

#[derive(Debug, Clone)]
pub struct ScriptWord {
    pub asset_id: String,
    pub track_id: String,
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub playback_rate: f64,
    pub template_item: TimelineItem,
    pub tl_start_frame: i64,
    pub tl_end_frame: i64,
}

#[derive(Debug, Clone)]
pub struct ScriptSegRow {
    pub sn: usize,
    pub asset_id: String,
    pub source_name: String,
    pub words: Vec<ScriptWord>,
    pub text: String,
    pub start_sec: f64,
    pub end_sec: f64,
    /// 该段与上一段之间在时间轴/源音频上存在的停顿时长（ms）
    pub pause_before_ms: u64,
}

#[derive(Debug, Clone)]
pub struct BuiltScript {
    pub track_id: String,
    pub stamp: String,
    pub markdown: String,
    pub rows: Vec<ScriptSegRow>,
    pub show_silence: bool,
    pub total_duration_sec: f64,
}

fn is_cjk(ch: char) -> bool {
    ('\u{3400}'..='\u{9FFF}').contains(&ch) || ('\u{F900}'..='\u{FAFF}').contains(&ch)
}

pub fn join_words(tokens: &[&str]) -> String {
    let mut out = String::new();
    for tok in tokens {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        if let (Some(prev_ch), Some(next_ch)) = (out.chars().last(), t.chars().next()) {
            let need_space = !(is_cjk(prev_ch) && is_cjk(next_ch))
                && !matches!(
                    next_ch,
                    '，' | '。' | '！' | '？' | '、' | '；' | '：' | ',' | '.' | '!' | '?' | ';' | ':'
                );
            if need_space {
                out.push(' ');
            }
        }
        out.push_str(t);
    }
    out
}

fn norm_text(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn is_fixed_filler(word: &str) -> bool {
    let n = norm_text(word);
    !n.is_empty() && FIXED_FILLERS.contains(&n.as_str())
}

fn djb2_stamp(body: &str) -> String {
    let mut h: u32 = 5381;
    for b in body.bytes() {
        h = h.wrapping_shl(5).wrapping_add(h).wrapping_add(b as u32);
    }
    format!("{h:08x}")
}

fn format_sec_compact(ms: u64) -> String {
    let s = (ms as f64) / 1000.0;
    let formatted = format!("{s:.2}");
    let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 解析目标口播轨道（优先用户指定；否则选包含已转写视频/音频片段的最高优先级轨道）
pub fn resolve_speech_track(
    doc: &ProjectDoc,
    tl: &Timeline,
    store: &ProjectStore,
    requested_track: Option<&str>,
) -> Result<String, String> {
    if let Some(t) = requested_track.map(str::trim).filter(|s| !s.is_empty()) {
        if tl.tracks.contains_key(t) {
            return Ok(t.to_string());
        }
        return Err(format!("时间轴中未找到轨道: {t}"));
    }

    // 优先找包含已缓存 ASR 逐字稿的音视频轨
    let mut best_transcribed: Option<String> = None;
    let mut best_any_av: Option<String> = None;

    for tid in &tl.track_order {
        let has_av = tl.items.iter().any(|i| {
            i.track_id == *tid
                && !i.disabled
                && matches!(i.kind, ClipKind::Video | ClipKind::Audio)
                && i.source_asset_id.is_some()
        });
        if !has_av {
            continue;
        }
        if best_any_av.is_none() {
            best_any_av = Some(tid.clone());
        }
        let has_tr = tl.items.iter().any(|i| {
            i.track_id == *tid
                && !i.disabled
                && i.source_asset_id
                    .as_deref()
                    .and_then(|aid| store.get_kv(&format!("transcript:v2:{aid}")).ok().flatten())
                    .is_some()
        });
        if has_tr {
            best_transcribed = Some(tid.clone());
            break;
        }
    }

    best_transcribed
        .or(best_any_av)
        .or_else(|| {
            doc.assets
                .iter()
                .find(|a| matches!(a.kind, opencut_core::MediaKind::Video | opencut_core::MediaKind::Audio))
                .map(|_| "V1".to_string())
        })
        .ok_or_else(|| "当前时间轴上没有可处理的音视频口播片段".to_string())
}

pub(crate) fn load_transcript_words(store: &ProjectStore, asset_id: &str) -> Option<LocalTranscribeResponse> {
    store
        .get_kv(&format!("transcript:v2:{asset_id}"))
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<LocalTranscribeResponse>(&raw).ok())
}

fn flatten_response_words(resp: &LocalTranscribeResponse) -> Vec<TranscriptWord> {
    let mut out = Vec::new();
    for seg in &resp.segments {
        if seg.words.is_empty() {
            out.push(TranscriptWord {
                text: seg.text.clone(),
                start_ms: seg.start_ms,
                end_ms: seg.end_ms,
            });
        } else {
            out.extend(seg.words.iter().cloned());
        }
    }
    if out.is_empty() {
        for cue in &resp.cues {
            out.push(TranscriptWord {
                text: cue.text.clone(),
                start_ms: cue.start_ms,
                end_ms: cue.end_ms,
            });
        }
    }
    // 严格保留原始说话语序，绝不按 start_ms 重排打乱（Whisper DTW 偶尔出现单字 start_ms 轻微回退）；
    // 只做单调不重叠夹紧（对齐 OpenChatCut retimedWordEntries 约束）
    let mut prev_end = 0_u64;
    for w in &mut out {
        if w.start_ms < prev_end {
            w.start_ms = prev_end;
        }
        if w.end_ms <= w.start_ms {
            w.end_ms = w.start_ms + 30;
        }
        prev_end = w.end_ms;
    }
    out
}

/// 把目标轨道上的所有活跃剪辑片段映射为按播放顺序排列的「脚本段落模型」
pub fn build_timeline_script(
    doc: &ProjectDoc,
    tl: &Timeline,
    store: &ProjectStore,
    requested_track: Option<&str>,
    show_silence: bool,
) -> Result<BuiltScript, String> {
    let track_id = resolve_speech_track(doc, tl, store, requested_track)?;
    let fps = tl.fps.max(1) as f64;
    let asset_names: HashMap<&str, &str> = doc
        .assets
        .iter()
        .map(|a| (a.id.as_str(), a.name.as_str()))
        .collect();

    let mut clips: Vec<&TimelineItem> = tl
        .items
        .iter()
        .filter(|i| {
            i.track_id == track_id
                && !i.disabled
                && matches!(i.kind, ClipKind::Video | ClipKind::Audio)
                && i.source_asset_id.is_some()
        })
        .collect();
    clips.sort_by_key(|c| (c.start_frame, c.id.clone()));

    if clips.is_empty() {
        return Err(format!("轨道 {track_id} 上没有音视频片段"));
    }

    let mut transcript_cache: HashMap<String, Vec<TranscriptWord>> = HashMap::new();
    for clip in &clips {
        if let Some(aid) = clip.source_asset_id.as_deref() {
            if !transcript_cache.contains_key(aid) {
                if let Some(resp) = load_transcript_words(store, aid) {
                    transcript_cache.insert(aid.to_string(), flatten_response_words(&resp));
                }
            }
        }
    }

    if transcript_cache.is_empty() {
        return Err(
            "轨道上的音视频素材尚未完成 ASR 语音转写，请先调用 `transcribe_asset_local` 完成转写后再调用 `read_script`。"
                .to_string(),
        );
    }

    // 收集当前时间轴播放顺序下实际可听见的全部词
    let mut playable_words: Vec<ScriptWord> = Vec::new();
    for clip in &clips {
        let Some(aid) = clip.source_asset_id.as_deref() else {
            continue;
        };
        let Some(words) = transcript_cache.get(aid) else {
            continue;
        };
        let rate = clip.playback_rate.max(0.05);
        let clip_src_start_ms = ((clip.src_in_frame as f64) / fps * 1000.0).round() as u64;
        let clip_src_end_ms = (((clip.src_in_frame as f64)
            + (clip.duration_in_frames as f64) * rate)
            / fps
            * 1000.0)
            .round() as u64;

        for w in words {
            if w.start_ms >= clip_src_end_ms || w.end_ms <= clip_src_start_ms {
                continue;
            }
            let clamped_s = w.start_ms.max(clip_src_start_ms);
            let clamped_e = w.end_ms.min(clip_src_end_ms);
            let overlap_ms = clamped_e.saturating_sub(clamped_s);
            let word_len_ms = w.end_ms.saturating_sub(w.start_ms).max(1);
            // 防止 60ms 呼吸余量把刚删掉的邻词尾巴误判为存活，同时保留片尾起音已在片内的最后一个词
            let starts_inside_near_end =
                w.start_ms >= clip_src_start_ms && w.end_ms > clip_src_end_ms && overlap_ms >= 30;
            if overlap_ms * 2 < word_len_ms && !starts_inside_near_end {
                continue;
            }
            let clamped_e = clamped_e.max(clamped_s + 20);
            let rel_s_frames = (((clamped_s.saturating_sub(clip_src_start_ms)) as f64 / 1000.0)
                / rate
                * fps)
                .round() as i64;
            let rel_e_frames = (((clamped_e.saturating_sub(clip_src_start_ms)) as f64 / 1000.0)
                / rate
                * fps)
                .round() as i64;

            playable_words.push(ScriptWord {
                asset_id: aid.to_string(),
                track_id: track_id.clone(),
                text: w.text.clone(),
                start_ms: clamped_s,
                end_ms: clamped_e,
                playback_rate: rate,
                template_item: (*clip).clone(),
                tl_start_frame: clip.start_frame + rel_s_frames,
                tl_end_frame: (clip.start_frame + rel_e_frames).max(clip.start_frame + rel_s_frames + 1),
            });
        }
    }

    if playable_words.is_empty() {
        return Err("当前时间轴剪辑范围内没有匹配到有效口播词，请检查片段入点或重新转写。".to_string());
    }

    // 按标点断句、停顿 >= 550ms、换素材或每行上限 24 词聚合成可读的 [sN] 段落行
    let mut rows: Vec<ScriptSegRow> = Vec::new();
    let mut cur: Vec<ScriptWord> = Vec::new();
    let mut cur_pause_before_ms: u64 = 0;

    let flush_row = |rows: &mut Vec<ScriptSegRow>,
                     cur: &mut Vec<ScriptWord>,
                     pause_before_ms: u64| {
        if cur.is_empty() {
            return;
        }
        let sn = rows.len() + 1;
        let first = cur.first().unwrap();
        let last = cur.last().unwrap();
        let toks: Vec<&str> = cur.iter().map(|w| w.text.as_str()).collect();
        let text = join_words(&toks);
        let source_name = asset_names
            .get(first.asset_id.as_str())
            .copied()
            .unwrap_or(first.asset_id.as_str())
            .to_string();
        rows.push(ScriptSegRow {
            sn,
            asset_id: first.asset_id.clone(),
            source_name,
            start_sec: ((first.tl_start_frame as f64 / fps) * 100.0).round() / 100.0,
            end_sec: ((last.tl_end_frame as f64 / fps) * 100.0).round() / 100.0,
            text,
            words: std::mem::take(cur),
            pause_before_ms,
        });
    };

    for w in playable_words {
        if let Some(prev) = cur.last() {
            let same_asset = prev.asset_id == w.asset_id;
            let same_clip = prev.template_item.id == w.template_item.id;
            let tl_gap_ms = if w.tl_start_frame > prev.tl_end_frame {
                (((w.tl_start_frame - prev.tl_end_frame) as f64 / fps) * 1000.0).round() as u64
            } else {
                0
            };
            let src_gap_ms = if same_asset && same_clip && w.start_ms > prev.end_ms {
                w.start_ms - prev.end_ms
            } else {
                tl_gap_ms
            };
            let effective_gap_ms = tl_gap_ms.max(src_gap_ms);
            let prev_ends_sentence = prev
                .text
                .chars()
                .last()
                .map(|c| matches!(c, '。' | '！' | '？' | '.' | '!' | '?' | '；' | ';'))
                .unwrap_or(false);
            let char_count: usize = cur.iter().map(|x| x.text.chars().count()).sum();

            if !same_asset
                || !same_clip
                || effective_gap_ms >= 550
                || prev_ends_sentence
                || char_count >= 28
            {
                flush_row(&mut rows, &mut cur, cur_pause_before_ms);
                cur_pause_before_ms = effective_gap_ms;
            }
        }
        cur.push(w);
    }
    flush_row(&mut rows, &mut cur, cur_pause_before_ms);

    let mut body_lines = Vec::new();
    body_lines.push(format!("## {track_id}"));
    let mut last_source = String::new();
    for row in &rows {
        if row.source_name != last_source {
            body_lines.push(format!("### {}", row.source_name));
            last_source = row.source_name.clone();
        }
        if show_silence && row.pause_before_ms >= 250 {
            body_lines.push(format!(
                "[silence={}s]",
                format_sec_compact(row.pause_before_ms)
            ));
        }
        body_lines.push(format!("[s{}] {}", row.sn, row.text));
    }
    let body = format!("{}\n", body_lines.join("\n"));
    let stamp = djb2_stamp(&body);

    let mut header = format!(
        "# Timeline\n<!-- script-stamp:{stamp} -->\n<!-- script-track:{track_id} -->\n"
    );
    if show_silence {
        header.push_str("<!-- script-silence:true -->\n");
    }
    header.push_str("<!-- script:body -->\n\n");
    let markdown = format!("{header}{body}");

    let max_end_frame = clips
        .iter()
        .map(|c| c.start_frame + c.duration_in_frames)
        .max()
        .unwrap_or(0);
    let total_duration_sec = ((max_end_frame as f64 / fps) * 100.0).round() / 100.0;

    Ok(BuiltScript {
        track_id,
        stamp,
        markdown,
        rows,
        show_silence,
        total_duration_sec,
    })
}

#[derive(Debug, Clone)]
struct ParsedRun {
    text: String,
    struck: bool,
}

#[derive(Debug, Clone)]
enum ParsedLine {
    Seg {
        line_no: usize,
        sn: usize,
        struck_whole: bool,
        runs: Vec<ParsedRun>,
    },
    Silence {
        target_ms: Option<u64>,
        struck: bool,
    },
}

fn parse_inline_runs(s: &str) -> Vec<ParsedRun> {
    let mut runs = Vec::new();
    let mut rest = s;
    while let Some(pos) = rest.find("~~") {
        let before = &rest[..pos];
        if !before.is_empty() {
            runs.push(ParsedRun {
                text: before.to_string(),
                struck: false,
            });
        }
        let after_open = &rest[pos + 2..];
        if let Some(close) = after_open.find("~~") {
            let inside = &after_open[..close];
            if !inside.is_empty() {
                runs.push(ParsedRun {
                    text: inside.to_string(),
                    struck: true,
                });
            }
            rest = &after_open[close + 2..];
        } else {
            runs.push(ParsedRun {
                text: rest[pos..].to_string(),
                struck: false,
            });
            rest = "";
            break;
        }
    }
    if !rest.is_empty() {
        runs.push(ParsedRun {
            text: rest.to_string(),
            struck: false,
        });
    }
    runs
}

fn parse_seconds_ms(s: &str) -> Option<u64> {
    let trimmed = s.trim().trim_end_matches('s').trim();
    let v: f64 = trimmed.parse().ok()?;
    if v.is_finite() && v >= 0.0 {
        Some((v * 1000.0).round() as u64)
    } else {
        None
    }
}

fn parse_script_markdown(
    md: &str,
) -> Result<(Option<String>, Option<String>, bool, Vec<ParsedLine>), String> {
    let mut stamp: Option<String> = None;
    let mut track: Option<String> = None;
    let mut show_silence = false;
    let mut parsed_lines = Vec::new();

    for (idx, raw_line) in md.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(inner) = line.strip_prefix("<!--").and_then(|s| s.strip_suffix("-->")) {
            let inner = inner.trim();
            if let Some(v) = inner.strip_prefix("script-stamp:") {
                stamp = Some(v.trim().to_string());
            } else if let Some(v) = inner.strip_prefix("script-track:") {
                track = Some(v.trim().to_string());
            } else if inner == "script-silence:true" {
                show_silence = true;
            }
            continue;
        }

        // 解析 [silence=1.2s] / ~~[silence=1.2s]~~ / [silence=1.2s→0.3s]
        let (sil_struck, sil_core) =
            if let Some(inner) = line.strip_prefix("~~").and_then(|s| s.strip_suffix("~~")) {
                (true, inner.trim())
            } else {
                (false, line)
            };
        if let Some(inner) = sil_core
            .strip_prefix("[silence=")
            .and_then(|s| s.strip_suffix(']'))
        {
            let arrow = inner
                .split_once('→')
                .or_else(|| inner.split_once("->"));
            let (_orig_ms, target_ms) = if let Some((l, r)) = arrow {
                let o = parse_seconds_ms(l)
                    .ok_or_else(|| format!("timeline.md 第 {line_no} 行: 无效停顿原时长"))?;
                let t = parse_seconds_ms(r)
                    .ok_or_else(|| format!("timeline.md 第 {line_no} 行: 无效停顿目标时长"))?;
                (o, Some(t))
            } else {
                let o = parse_seconds_ms(inner)
                    .ok_or_else(|| format!("timeline.md 第 {line_no} 行: 无效停顿时长"))?;
                (o, None)
            };
            parsed_lines.push(ParsedLine::Silence {
                target_ms: if sil_struck { Some(0) } else { target_ms },
                struck: sil_struck,
            });
            continue;
        }

        // 解析 [sN] 行 或 ~~[sN] ...~~ 整行删除
        let (whole_struck, seg_core) =
            if let Some(inner) = line.strip_prefix("~~").and_then(|s| s.strip_suffix("~~")) {
                if inner.trim().starts_with("[s") {
                    (true, inner.trim())
                } else {
                    (false, line)
                }
            } else {
                (false, line)
            };

        if let Some(after_s) = seg_core.strip_prefix("[s") {
            let Some((num_str, rest)) = after_s.split_once(']') else {
                return Err(format!("timeline.md 第 {line_no} 行: 缺少 ] 闭合标签"));
            };
            let sn: usize = num_str
                .trim()
                .parse()
                .map_err(|_| format!("timeline.md 第 {line_no} 行: 无效段落编号 [s{num_str}]"))?;
            let runs = if whole_struck {
                vec![ParsedRun {
                    text: rest.trim().to_string(),
                    struck: true,
                }]
            } else {
                parse_inline_runs(rest.trim())
            };
            parsed_lines.push(ParsedLine::Seg {
                line_no,
                sn,
                struck_whole: whole_struck,
                runs,
            });
            continue;
        }
    }

    Ok((stamp, track, show_silence, parsed_lines))
}

/// 将行内 runs 对齐到源词序列，返回需要保留的局部词索引（严格禁止编造源口播中不存在的文字）
fn match_runs_to_kept_word_indices(
    words: &[ScriptWord],
    runs: &[ParsedRun],
    line_no: usize,
) -> Result<Vec<usize>, String> {
    let mut kept = Vec::new();
    let mut wi = 0_usize;

    for run in runs {
        let target = norm_text(&run.text);
        if target.is_empty() {
            continue;
        }
        let start = wi;
        let mut acc = String::new();
        while wi < words.len() && acc.len() < target.len() {
            acc.push_str(&norm_text(&words[wi].text));
            wi += 1;
        }
        if acc != target {
            // 容错：若前跳了已删去/未写出的词，尝试向前搜索精确对齐点
            let mut found = None;
            for probe_start in start..words.len() {
                let mut probe_acc = String::new();
                let mut pj = probe_start;
                while pj < words.len() && probe_acc.len() < target.len() {
                    probe_acc.push_str(&norm_text(&words[pj].text));
                    pj += 1;
                }
                if probe_acc == target {
                    found = Some((probe_start, pj));
                    break;
                }
            }
            if let Some((fs, fe)) = found {
                wi = fe;
                if !run.struck {
                    for k in fs..fe {
                        kept.push(k);
                    }
                }
            } else {
                let sample: String = run.text.chars().take(24).collect();
                return Err(format!(
                    "timeline.md 第 {line_no} 行: 文本「{sample}」与源口播不匹配——脚本剪辑只能用 ~~删除~~ 删词、删行或调换顺序，不能改写原口播台词"
                ));
            }
        } else if !run.struck {
            for k in start..wi {
                kept.push(k);
            }
        }
    }

    Ok(kept)
}

#[derive(Debug, Clone)]
struct PlannedSpan {
    template: TimelineItem,
    asset_id: String,
    src_start_ms: u64,
    src_end_ms: u64,
    playback_rate: f64,
    label: String,
}

/// 根据保留词列表与目标最大停顿限制，将连续词合并为平滑的源素材时间区间并写入时间轴 + 同步 C1 字幕
fn commit_word_sequence_to_timeline(
    tl: &mut Timeline,
    store: &ProjectStore,
    track_id: &str,
    kept_units: &[(ScriptWord, Option<u64>)], // (word, 可选紧随其前的最大保留停顿 ms)
    cut_pad_ms: u64,
    sync_captions: bool,
    ripple_linked: bool,
) -> Result<(usize, f64, usize), String> {
    if kept_units.is_empty() {
        return Err("计算后的保留口播为空，已拒绝清空整条轨道".to_string());
    }

    let fps = tl.fps.max(1) as f64;
    let mut spans: Vec<PlannedSpan> = Vec::new();

    for (idx, (w, max_pause_before_ms)) in kept_units.iter().enumerate() {
        let mut s_ms = w.start_ms.saturating_sub(cut_pad_ms);
        let e_ms = w.end_ms + cut_pad_ms;

        if let Some(last) = spans.last_mut() {
            let same_asset = last.asset_id == w.asset_id
                && (last.playback_rate - w.playback_rate).abs() < 0.001;

            if same_asset && w.start_ms >= last.src_end_ms.saturating_sub(cut_pad_ms * 2) {
                let raw_gap_ms = w.start_ms.saturating_sub(last.src_end_ms);
                let should_compress = max_pause_before_ms
                    .map(|cap| raw_gap_ms > cap + 40)
                    .unwrap_or(false);

                if !should_compress && s_ms <= last.src_end_ms + 220 {
                    // 源时间自然连续且无需压停顿：直接合并为一段，避免不必要切分
                    last.src_end_ms = last.src_end_ms.max(e_ms);
                    continue;
                }

                if should_compress {
                    // 压缩停顿：保留 cap 毫秒的自然静默，平分给切点两侧（从原静音借取，绝不切半字）
                    let cap = max_pause_before_ms.unwrap_or(0);
                    let half = cap / 2;
                    let orig_last_word_end = last.src_end_ms.saturating_sub(cut_pad_ms);
                    last.src_end_ms = (orig_last_word_end + half).min(w.start_ms);
                    s_ms = w.start_ms.saturating_sub(cap - half).max(last.src_end_ms);
                    if s_ms <= last.src_end_ms + 20 {
                        last.src_end_ms = last.src_end_ms.max(e_ms);
                        continue;
                    }
                }
            }
        }

        let label_hint = if idx == 0 {
            w.template_item
                .label
                .clone()
                .unwrap_or_else(|| "口播片段".into())
        } else {
            "口播片段".to_string()
        };
        spans.push(PlannedSpan {
            template: w.template_item.clone(),
            asset_id: w.asset_id.clone(),
            src_start_ms: s_ms,
            src_end_ms: e_ms.max(s_ms + 40),
            playback_rate: w.playback_rate,
            label: label_hint,
        });
    }

    // 保留该轨道原有的最早起始帧（通常为 0）
    let track_origin = tl
        .items
        .iter()
        .filter(|i| {
            i.track_id == track_id
                && !i.disabled
                && matches!(i.kind, ClipKind::Video | ClipKind::Audio)
                && i.source_asset_id.is_some()
        })
        .map(|i| i.start_frame)
        .min()
        .unwrap_or(0);

    // 旧口播片段快照：用于把每个新片段反查回旧时间轴位置，驱动其他轨道联动
    let old_speech_clips: Vec<TimelineItem> = tl
        .items
        .iter()
        .filter(|i| {
            i.track_id == track_id
                && !i.disabled
                && matches!(i.kind, ClipKind::Video | ClipKind::Audio)
                && i.source_asset_id.is_some()
        })
        .cloned()
        .collect();
    let old_span_end = old_speech_clips
        .iter()
        .map(|i| i.start_frame + i.duration_in_frames)
        .max()
        .unwrap_or(track_origin);
    let mut ripple_segs: Vec<RippleSeg> = Vec::with_capacity(spans.len());

    let mut cursor_frame = track_origin;
    let mut new_clips: Vec<TimelineItem> = Vec::with_capacity(spans.len());
    let mut mapping_by_asset: HashMap<String, Vec<(u64, u64, i64, f64)>> = HashMap::new();

    for (idx, sp) in spans.iter().enumerate() {
        let src_in_frame = ((sp.src_start_ms as f64 / 1000.0) * fps).round().max(0.0) as i64;
        let dur_sec = ((sp.src_end_ms.saturating_sub(sp.src_start_ms)) as f64) / 1000.0;
        let duration_in_frames = ((dur_sec / sp.playback_rate) * fps).round().max(1.0) as i64;

        let mut clip = sp.template.clone();
        clip.id = format!("clip_{}", uuid::Uuid::new_v4().simple());
        clip.track_id = track_id.to_string();
        clip.start_frame = cursor_frame;
        clip.duration_in_frames = duration_in_frames;
        clip.src_in_frame = src_in_frame;
        clip.fade_in_frames = if idx == 0 { sp.template.fade_in_frames } else { 0 };
        clip.fade_out_frames = if idx + 1 == spans.len() {
            sp.template.fade_out_frames
        } else {
            0
        };
        clip.label = Some(format!("{} #{}", sp.label.split(" #").next().unwrap_or("口播"), idx + 1));

        mapping_by_asset
            .entry(sp.asset_id.clone())
            .or_default()
            .push((sp.src_start_ms, sp.src_end_ms, cursor_frame, sp.playback_rate));

        let src_start_sec = sp.src_start_ms as f64 / 1000.0;
        if let Some(old) = old_speech_clips.iter().find(|c| {
            let c_src_start = c.src_in_frame as f64 / fps;
            let c_src_end = c_src_start + c.duration_in_frames as f64 * c.playback_rate.max(0.05) / fps;
            c.source_asset_id.as_deref() == Some(sp.asset_id.as_str())
                && src_start_sec >= c_src_start - 0.001
                && src_start_sec < c_src_end
        }) {
            let rate = old.playback_rate.max(0.05);
            let old_start = old.start_frame
                + (((src_start_sec - old.src_in_frame as f64 / fps) / rate) * fps).round() as i64;
            ripple_segs.push(RippleSeg {
                old_start,
                old_end: old_start + duration_in_frames,
                new_start: cursor_frame,
            });
        }

        cursor_frame += duration_in_frames;
        new_clips.push(clip);
    }

    // 替换目标轨道上的所有未禁用音视频片段
    tl.items.retain(|i| {
        !(i.track_id == track_id
            && !i.disabled
            && matches!(i.kind, ClipKind::Video | ClipKind::Audio)
            && i.source_asset_id.is_some())
    });
    let first_id = new_clips.first().map(|c| c.id.clone());
    tl.items.extend(new_clips.iter().cloned());
    tl.selected_id = first_id.clone();
    tl.selected_ids = first_id.into_iter().collect();

    let ripple_map = RippleMap::new(ripple_segs, (track_origin, old_span_end), cursor_frame);
    let new_ids: std::collections::HashSet<String> = new_clips.iter().map(|c| c.id.clone()).collect();
    if sync_captions {
        clear_captions_in_span(tl, &ripple_map);
    }
    if ripple_linked {
        ripple_linked_items(tl, &ripple_map, |i| {
            !new_ids.contains(&i.id)
                && i.track_id != track_id
                && !(sync_captions && is_caption_item(i))
        });
    }
    let synced_captions = if sync_captions {
        rebuild_synced_captions(tl, store, &mapping_by_asset)
    } else {
        0
    };

    let new_duration_sec = (((cursor_frame - track_origin) as f64 / fps) * 100.0).round() / 100.0;
    Ok((new_clips.len(), new_duration_sec, synced_captions))
}

/// 根据新时间轴的源时间映射，从缓存 ASR 词级时间戳自动重生成严丝合缝的 C1 字幕（跨剪辑切点必断句，绝不跨段粘连）
pub(crate) fn rebuild_synced_captions(
    tl: &mut Timeline,
    store: &ProjectStore,
    mapping_by_asset: &HashMap<String, Vec<(u64, u64, i64, f64)>>,
) -> usize {
    let fps = tl.fps.max(1) as f64;
    let mut mapped_words: Vec<(i64, i64, usize, String)> = Vec::new();
    // 按素材 ID 排序遍历，保证结果与 HashMap 迭代顺序无关
    let mut assets: Vec<&String> = mapping_by_asset.keys().collect();
    assets.sort();

    for aid in assets {
        let segs = &mapping_by_asset[aid];
        let Some(resp) = load_transcript_words(store, aid) else {
            continue;
        };
        let words = flatten_response_words(&resp);
        for &(ks_ms, ke_ms, dst_start_frame, rate) in segs {
            // 每段在新时间轴上的起点唯一，直接作为切段标识
            let span_id = dst_start_frame.max(0) as usize;
            for w in &words {
                if w.start_ms >= ke_ms || w.end_ms <= ks_ms {
                    continue;
                }
                let s = w.start_ms.max(ks_ms);
                let e = w.end_ms.min(ke_ms);
                let overlap_ms = e.saturating_sub(s);
                let word_len_ms = w.end_ms.saturating_sub(w.start_ms).max(1);
                let starts_inside_near_end =
                    w.start_ms >= ks_ms && w.end_ms > ke_ms && overlap_ms >= 30;
                if overlap_ms * 2 < word_len_ms && !starts_inside_near_end {
                    continue;
                }
                let e = e.max(s + 30);
                let f_s = dst_start_frame
                    + (((s - ks_ms) as f64 / 1000.0 / rate) * fps).round() as i64;
                let f_e = (dst_start_frame
                    + (((e - ks_ms) as f64 / 1000.0 / rate) * fps).round() as i64)
                    .max(f_s + 1);
                mapped_words.push((f_s, f_e, span_id, w.text.clone()));
            }
        }
    }

    if mapped_words.is_empty() {
        return 0;
    }
    mapped_words.sort_by_key(|x| (x.0, x.2, x.1));

    // 聚合成每条 <= 18 字、停顿 >= 0.45s 或跨越剪辑切点必断行的清晰字幕
    // （调用方已用 clear_captions_in_span 只清除受影响区间的旧字幕）

    let gap_break_frames = (0.45 * fps).round() as i64;
    let mut cur: Vec<(i64, i64, usize, String)> = Vec::new();
    let mut count = 0_usize;

    let mut push_cue = |tl: &mut Timeline, cur: &mut Vec<(i64, i64, usize, String)>| {
        if cur.is_empty() {
            return;
        }
        let start_f = cur.first().unwrap().0;
        let end_f = cur.last().unwrap().1.max(start_f + 6);
        let toks: Vec<&str> = cur.iter().map(|x| x.3.as_str()).collect();
        let text = join_words(&toks);
        if text.trim().is_empty() {
            cur.clear();
            return;
        }
        tl.items.push(TimelineItem {
            id: format!("clip_{}", uuid::Uuid::new_v4().simple()),
            kind: ClipKind::Text,
            track_id: "C1".into(),
            start_frame: start_f,
            duration_in_frames: (end_f - start_f).max(6),
            src_in_frame: 0,
            playback_rate: 1.0,
            source_asset_id: None,
            text: Some(text.clone()),
            transform: ClipTransform::default(),
            filters: ClipFilters::default(),
            volume: 1.0,
            fade_in_frames: 0,
            fade_out_frames: 0,
            disabled: false,
            label: Some(text.chars().take(18).collect()),
        });
        count += 1;
        cur.clear();
    };

    for item in mapped_words {
        if let Some(prev) = cur.last() {
            let char_len: usize = cur.iter().map(|x| x.3.chars().count()).sum();
            let ends_punct = prev
                .3
                .chars()
                .last()
                .map(|c| matches!(c, '。' | '！' | '？' | '，' | '.' | '!' | '?' | ','))
                .unwrap_or(false);
            let crossed_cut = item.2 != prev.2;
            let gap_too_long = item.0 - prev.1 >= gap_break_frames;
            if crossed_cut || gap_too_long || char_len >= 18 || (ends_punct && char_len >= 10) {
                push_cue(tl, &mut cur);
            }
        }
        cur.push(item);
    }
    push_cue(tl, &mut cur);

    count
}

/// 应用 Agent 修改后的 `timeline.md`（对齐 OpenChatCut `apply_script`）
pub fn apply_timeline_script(
    doc: &mut ProjectDoc,
    store: &ProjectStore,
    timeline_md: &str,
    requested_track: Option<&str>,
    preview: bool,
    sync_captions: bool,
    cut_pad_ms: u64,
    ripple_linked: bool,
) -> Result<Value, String> {
    let (parsed_stamp, parsed_track, show_silence, parsed_lines) =
        parse_script_markdown(timeline_md)?;
    let scope_track = requested_track.or(parsed_track.as_deref());

    let active_id = doc.active_timeline_id.clone();
    let tl_ref = doc
        .timelines
        .iter()
        .find(|t| t.id == active_id)
        .ok_or_else(|| "未找到活跃时间轴".to_string())?;

    let canon = build_timeline_script(doc, tl_ref, store, scope_track, show_silence)?;
    if let Some(ref st) = parsed_stamp {
        if st != &canon.stamp {
            return Err(
                "时间线已被其他操作修改（script-stamp 不匹配），请先重新调用 `read_script` 获取最新脚本再应用。"
                    .to_string(),
            );
        }
    }

    let row_by_sn: HashMap<usize, &ScriptSegRow> = canon.rows.iter().map(|r| (r.sn, r)).collect();

    let mut kept_units: Vec<(ScriptWord, Option<u64>)> = Vec::new();
    let mut seen_sns: HashSet<usize> = HashSet::new();
    let mut removed_segments: Vec<String> = Vec::new();
    let mut deleted_word_count: usize = 0;
    let mut adjusted_silence_count: usize = 0;
    let mut pending_pause_cap: Option<u64> = None;

    for pl in &parsed_lines {
        match pl {
            ParsedLine::Silence {
                target_ms, struck, ..
            } => {
                if *struck {
                    pending_pause_cap = Some(0);
                    adjusted_silence_count += 1;
                } else if let Some(cap) = target_ms {
                    pending_pause_cap = Some(*cap);
                    adjusted_silence_count += 1;
                } else {
                    pending_pause_cap = None;
                }
            }
            ParsedLine::Seg {
                line_no,
                sn,
                struck_whole,
                runs,
            } => {
                let Some(canon_row) = row_by_sn.get(sn) else {
                    return Err(format!(
                        "timeline.md 第 {line_no} 行: 段落 [s{sn}] 不在当前时间轴脚本中"
                    ));
                };
                seen_sns.insert(*sn);
                if *struck_whole {
                    deleted_word_count += canon_row.words.len();
                    removed_segments.push(canon_row.text.clone());
                    pending_pause_cap = None;
                    continue;
                }
                let kept_indices = match_runs_to_kept_word_indices(&canon_row.words, runs, *line_no)?;
                let dropped = canon_row.words.len().saturating_sub(kept_indices.len());
                deleted_word_count += dropped;
                if kept_indices.is_empty() {
                    removed_segments.push(canon_row.text.clone());
                    pending_pause_cap = None;
                    continue;
                }
                for (k_pos, word_idx) in kept_indices.into_iter().enumerate() {
                    let cap = if k_pos == 0 {
                        pending_pause_cap.take()
                    } else {
                        None
                    };
                    kept_units.push((canon_row.words[word_idx].clone(), cap));
                }
            }
        }
    }

    // 整行直接删掉的段落计入移除统计
    for row in &canon.rows {
        if !seen_sns.contains(&row.sn) {
            deleted_word_count += row.words.len();
            removed_segments.push(row.text.clone());
        }
    }

    if preview {
        return Ok(json!({
            "preview": true,
            "valid": true,
            "trackId": canon.track_id,
            "originalDurationSec": canon.total_duration_sec,
            "keptWordCount": kept_units.len(),
            "deletedWordCount": deleted_word_count,
            "removedSegments": removed_segments,
            "adjustedSilenceCount": adjusted_silence_count,
        }));
    }

    let tl = doc
        .timelines
        .iter_mut()
        .find(|t| t.id == active_id)
        .ok_or_else(|| "未找到活跃时间轴".to_string())?;

    let (new_clip_count, new_duration_sec, synced_captions) = commit_word_sequence_to_timeline(
        tl,
        store,
        &canon.track_id,
        &kept_units,
        cut_pad_ms,
        sync_captions,
        ripple_linked,
    )?;

    Ok(json!({
        "applied": true,
        "trackId": canon.track_id,
        "originalDurationSec": canon.total_duration_sec,
        "newDurationSec": new_duration_sec,
        "savedSec": ((canon.total_duration_sec - new_duration_sec).max(0.0) * 100.0).round() / 100.0,
        "newClipCount": new_clip_count,
        "keptWordCount": kept_units.len(),
        "deletedWordCount": deleted_word_count,
        "removedSegments": removed_segments,
        "adjustedSilenceCount": adjusted_silence_count,
        "syncedCaptionCount": synced_captions,
    }))
}

/// 解析 OpenChatCut 风格的 `silence` 规则：`compress:300` / `range:300-800` / `normalize:400` / `max:400` / `300`
fn parse_silence_cap_ms(silence_rule: Option<&str>, max_pause_sec: Option<f64>) -> Option<u64> {
    if let Some(sec) = max_pause_sec {
        if sec.is_finite() && sec >= 0.0 {
            return Some((sec * 1000.0).round() as u64);
        }
    }
    let raw = silence_rule?.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return None;
    }
    if let Some(v) = raw
        .strip_prefix("compress:")
        .or_else(|| raw.strip_prefix("max:"))
        .or_else(|| raw.strip_prefix("normalize:"))
    {
        return v.trim().parse::<u64>().ok();
    }
    if let Some(v) = raw.strip_prefix("range:") {
        if let Some((_, upper)) = v.split_once('-') {
            return upper.trim().parse::<u64>().ok();
        }
    }
    if let Ok(ms) = raw.parse::<u64>() {
        return Some(ms);
    }
    None
}

/// 机械第一遍清理：批量清除确定无意义口癖（呃/额/um/uh/er/ah）并压缩长停顿（对齐 OpenChatCut `clean_script`）
pub fn clean_timeline_script(
    doc: &mut ProjectDoc,
    store: &ProjectStore,
    requested_track: Option<&str>,
    only: Option<&str>,
    silence_rule: Option<&str>,
    max_pause_seconds: Option<f64>,
    remove_fillers_flag: Option<bool>,
    cut_pad_ms: u64,
    sync_captions: bool,
    ripple_linked: bool,
) -> Result<Value, String> {
    let only_norm = only.unwrap_or("fillers,silence").to_ascii_lowercase();
    let do_fillers = remove_fillers_flag.unwrap_or(only_norm.contains("filler"));
    let do_silence = only_norm.contains("silence") || silence_rule.is_some() || max_pause_seconds.is_some();
    let cap_ms = if do_silence {
        Some(parse_silence_cap_ms(silence_rule, max_pause_seconds).unwrap_or(350))
    } else {
        None
    };

    let active_id = doc.active_timeline_id.clone();
    let tl_ref = doc
        .timelines
        .iter()
        .find(|t| t.id == active_id)
        .ok_or_else(|| "未找到活跃时间轴".to_string())?;
    let canon = build_timeline_script(doc, tl_ref, store, requested_track, true)?;

    let mut kept_units: Vec<(ScriptWord, Option<u64>)> = Vec::new();
    let mut removed_fillers: Vec<String> = Vec::new();
    let mut compressed_pauses: usize = 0;

    for row in &canon.rows {
        for (idx, w) in row.words.iter().enumerate() {
            if do_fillers && is_fixed_filler(&w.text) {
                removed_fillers.push(w.text.clone());
                continue;
            }
            let pause_cap = if idx == 0 {
                if let Some(cap) = cap_ms {
                    if row.pause_before_ms > cap + 80 {
                        compressed_pauses += 1;
                    }
                    Some(cap)
                } else {
                    None
                }
            } else {
                cap_ms
            };
            kept_units.push((w.clone(), pause_cap));
        }
    }

    let tl = doc
        .timelines
        .iter_mut()
        .find(|t| t.id == active_id)
        .ok_or_else(|| "未找到活跃时间轴".to_string())?;

    let (new_clip_count, new_duration_sec, synced_captions) = commit_word_sequence_to_timeline(
        tl,
        store,
        &canon.track_id,
        &kept_units,
        cut_pad_ms,
        sync_captions,
        ripple_linked,
    )?;

    Ok(json!({
        "cleaned": true,
        "trackId": canon.track_id,
        "originalDurationSec": canon.total_duration_sec,
        "newDurationSec": new_duration_sec,
        "savedSec": ((canon.total_duration_sec - new_duration_sec).max(0.0) * 100.0).round() / 100.0,
        "removedFillerCount": removed_fillers.len(),
        "removedFillers": removed_fillers,
        "compressedPauseCount": compressed_pauses,
        "silenceCapMs": cap_ms,
        "newClipCount": new_clip_count,
        "syncedCaptionCount": synced_captions,
    }))
}

/// 按关键词定位口播在当前时间轴上的精确帧区间与秒数（对齐 OpenChatCut `find_transcript`）
pub fn find_in_transcript(
    doc: &ProjectDoc,
    tl: &Timeline,
    store: &ProjectStore,
    query: &str,
    requested_track: Option<&str>,
    limit: usize,
) -> Result<Value, String> {
    let q_norm = norm_text(query);
    if q_norm.is_empty() {
        return Err("query 不能为空".to_string());
    }
    let built = build_timeline_script(doc, tl, store, requested_track, false)?;
    let fps = tl.fps.max(1) as f64;
    let mut matches = Vec::new();

    for row in &built.rows {
        let row_norm = norm_text(&row.text);
        if !row_norm.contains(&q_norm) {
            continue;
        }
        // 在词级中寻找最小匹配覆盖区间
        let mut hit_start_f = row.words.first().map(|w| w.tl_start_frame).unwrap_or(0);
        let mut hit_end_f = row.words.last().map(|w| w.tl_end_frame).unwrap_or(hit_start_f + 1);
        'outer: for i in 0..row.words.len() {
            let mut acc = String::new();
            for j in i..row.words.len() {
                acc.push_str(&norm_text(&row.words[j].text));
                if acc.contains(&q_norm) {
                    hit_start_f = row.words[i].tl_start_frame;
                    hit_end_f = row.words[j].tl_end_frame;
                    break 'outer;
                }
            }
        }
        matches.push(json!({
            "segment": format!("s{}", row.sn),
            "text": row.text,
            "fromFrame": hit_start_f,
            "toFrame": hit_end_f,
            "fromSec": ((hit_start_f as f64 / fps) * 100.0).round() / 100.0,
            "toSec": ((hit_end_f as f64 / fps) * 100.0).round() / 100.0,
        }));
        if matches.len() >= limit.max(1) {
            break;
        }
    }

    Ok(json!({
        "query": query,
        "trackId": built.track_id,
        "matchCount": matches.len(),
        "matches": matches,
    }))
}

/// 读取当前时间轴 C1 字幕条目（对齐 OpenChatCut `read_captions`）
pub fn read_captions_summary(tl: &Timeline) -> Value {
    let fps = tl.fps.max(1) as f64;
    let mut caps: Vec<&TimelineItem> = tl
        .items
        .iter()
        .filter(|i| i.track_id == "C1" && i.kind == ClipKind::Text)
        .collect();
    caps.sort_by_key(|c| c.start_frame);

    let list: Vec<Value> = caps
        .iter()
        .enumerate()
        .map(|(idx, c)| {
            let text = c.text.as_deref().unwrap_or("");
            let chars = text.chars().count();
            json!({
                "index": idx + 1,
                "itemId": c.id,
                "startFrame": c.start_frame,
                "endFrame": c.start_frame + c.duration_in_frames,
                "startSec": ((c.start_frame as f64 / fps) * 100.0).round() / 100.0,
                "endSec": (((c.start_frame + c.duration_in_frames) as f64 / fps) * 100.0).round() / 100.0,
                "text": text,
                "charCount": chars,
                "tooLong": chars > 22,
                "disabled": c.disabled,
            })
        })
        .collect();

    json!({
        "captionsHidden": tl.captions_hidden,
        "captionCount": list.len(),
        "captions": list,
    })
}

/// 批量同步或编辑 C1 字幕（对齐 OpenChatCut `edit_captions`）
pub fn edit_captions_on_timeline(
    doc: &mut ProjectDoc,
    store: &ProjectStore,
    action: &str,
    updates: Option<&[Value]>,
    requested_track: Option<&str>,
) -> Result<Value, String> {
    let active_id = doc.active_timeline_id.clone();

    match action {
        "show" => {
            let tl = doc
                .timelines
                .iter_mut()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            tl.captions_hidden = false;
            if let Some(tr) = tl.tracks.get_mut("C1") {
                tr.hidden = false;
            }
            Ok(json!({ "action": "show", "captionsHidden": false }))
        }
        "hide" => {
            let tl = doc
                .timelines
                .iter_mut()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            tl.captions_hidden = true;
            if let Some(tr) = tl.tracks.get_mut("C1") {
                tr.hidden = true;
            }
            Ok(json!({ "action": "hide", "captionsHidden": true }))
        }
        "sync_from_transcript" => {
            let tl_ref = doc
                .timelines
                .iter()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            let track_id = resolve_speech_track(doc, tl_ref, store, requested_track)?;
            let fps = tl_ref.fps.max(1) as f64;
            let mut mapping_by_asset: HashMap<String, Vec<(u64, u64, i64, f64)>> = HashMap::new();
            for clip in tl_ref.items.iter().filter(|i| {
                i.track_id == track_id
                    && !i.disabled
                    && matches!(i.kind, ClipKind::Video | ClipKind::Audio)
                    && i.source_asset_id.is_some()
            }) {
                let aid = clip.source_asset_id.clone().unwrap();
                let rate = clip.playback_rate.max(0.05);
                let s_ms = ((clip.src_in_frame as f64 / fps) * 1000.0).round() as u64;
                let e_ms = (((clip.src_in_frame as f64 + clip.duration_in_frames as f64 * rate)
                    / fps)
                    * 1000.0)
                    .round() as u64;
                mapping_by_asset
                    .entry(aid)
                    .or_default()
                    .push((s_ms, e_ms, clip.start_frame, rate));
            }
            let tl = doc
                .timelines
                .iter_mut()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            let count = rebuild_synced_captions(tl, store, &mapping_by_asset);
            Ok(json!({
                "action": "sync_from_transcript",
                "trackId": track_id,
                "syncedCaptionCount": count,
            }))
        }
        "update" => {
            let list = updates.ok_or_else(|| "action=update 需要提供 updates 数组".to_string())?;
            let tl = doc
                .timelines
                .iter_mut()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            let mut updated = 0_usize;
            for u in list {
                let Some(id) = u["itemId"].as_str() else {
                    continue;
                };
                if let Some(clip) = tl.items.iter_mut().find(|i| i.id == id) {
                    if let Some(text) = u["text"].as_str() {
                        clip.text = Some(text.to_string());
                        clip.label = Some(text.chars().take(18).collect());
                        updated += 1;
                    }
                    if let Some(disabled) = u["disabled"].as_bool() {
                        clip.disabled = disabled;
                    }
                }
            }
            Ok(json!({ "action": "update", "updatedCount": updated }))
        }
        other => Err(format!(
            "不支持的 edit_captions action: {other}（可选：sync_from_transcript / update / show / hide）"
        )),
    }
}

/// 确定性成片技术质检（对齐 OpenChatCut `cut-review` + `verification`：改完必自查再汇报）
pub fn validate_active_timeline(doc: &ProjectDoc, tl: &Timeline, store: &ProjectStore) -> Value {
    let fps = tl.fps.max(1) as f64;
    let mut issues: Vec<Value> = Vec::new();
    let mut cut_frames: Vec<i64> = Vec::new();

    // 1. 按轨道检查重叠与主视频轨黑缝
    let mut max_video_end = 0_i64;
    let mut video_clip_count = 0_usize;
    let mut caption_count = 0_usize;

    for tid in &tl.track_order {
        let mut track_clips: Vec<&TimelineItem> = tl
            .items
            .iter()
            .filter(|i| i.track_id == *tid && !i.disabled)
            .collect();
        track_clips.sort_by_key(|c| (c.start_frame, c.id.clone()));

        let is_video_track = tl
            .tracks
            .get(tid)
            .map(|t| matches!(t.kind, opencut_core::TrackKind::Video))
            .unwrap_or(false);

        let mut prev_end: Option<i64> = None;
        let mut prev_clip: Option<&TimelineItem> = None;
        for clip in &track_clips {
            let end_f = clip.start_frame + clip.duration_in_frames;
            if is_video_track {
                video_clip_count += 1;
                max_video_end = max_video_end.max(end_f);
            }
            if clip.track_id == "C1" && clip.kind == ClipKind::Text {
                caption_count += 1;
                let char_len = clip.text.as_deref().unwrap_or("").chars().count();
                if char_len > 24 {
                    issues.push(json!({
                        "severity": "warn",
                        "code": "CAPTION_TOO_LONG",
                        "frame": clip.start_frame,
                        "sec": ((clip.start_frame as f64 / fps) * 100.0).round() / 100.0,
                        "finding": format!("字幕单行 {char_len} 字偏长，建议控制在 22 字以内"),
                    }));
                }
            }

            if let Some(pe) = prev_end {
                if clip.start_frame < pe {
                    issues.push(json!({
                        "severity": "blocker",
                        "code": "TRACK_OVERLAP",
                        "trackId": tid,
                        "frame": clip.start_frame,
                        "sec": ((clip.start_frame as f64 / fps) * 100.0).round() / 100.0,
                        "finding": format!("轨道 {tid} 存在片段重叠（重叠 {} 帧）", pe - clip.start_frame),
                    }));
                } else if is_video_track && clip.start_frame - pe >= 2 {
                    issues.push(json!({
                        "severity": "blocker",
                        "code": "BLACK_GAP",
                        "trackId": tid,
                        "frame": pe,
                        "sec": ((pe as f64 / fps) * 100.0).round() / 100.0,
                        "finding": format!(
                            "视频轨 {tid} 在 {:.2}s 处存在 {:.2}s 意外黑缝（{} 帧）",
                            pe as f64 / fps,
                            (clip.start_frame - pe) as f64 / fps,
                            clip.start_frame - pe
                        ),
                    }));
                } else if is_video_track && clip.start_frame == pe {
                    if let Some(pc) = prev_clip {
                        let expected_src =
                            pc.src_in_frame + ((pc.duration_in_frames as f64) * pc.playback_rate).round() as i64;
                        if (clip.src_in_frame - expected_src).abs() > 3 || clip.source_asset_id != pc.source_asset_id {
                            cut_frames.push(clip.start_frame);
                        }
                    }
                }
            }
            prev_end = Some(end_f);
            prev_clip = Some(*clip);
        }
    }

    // 2. 检查媒体文件可读性
    for asset in &doc.assets {
        let raw = asset.original_file_path.as_deref().unwrap_or(&asset.src);
        if !raw.starts_with("http://")
            && !raw.starts_with("https://")
            && !raw.starts_with("blob:")
            && !Path::new(raw).is_file()
        {
            issues.push(json!({
                "severity": "blocker",
                "code": "MISSING_MEDIA",
                "assetId": asset.id,
                "finding": format!("素材文件不存在或已移动: {}", asset.name),
            }));
        }
    }

    // 3. 检查字幕是否超出视频末尾
    if max_video_end > 0 {
        for cap in tl
            .items
            .iter()
            .filter(|i| i.track_id == "C1" && i.kind == ClipKind::Text && !i.disabled)
        {
            let cap_end = cap.start_frame + cap.duration_in_frames;
            if cap_end > max_video_end + (fps as i64) {
                issues.push(json!({
                    "severity": "warn",
                    "code": "CAPTION_EXCEEDS_VIDEO",
                    "frame": cap.start_frame,
                    "sec": ((cap.start_frame as f64 / fps) * 100.0).round() / 100.0,
                    "finding": "存在超出主视频末尾时长的字幕条目，建议执行 edit_captions(action=\"sync_from_transcript\")",
                }));
                break;
            }
        }
    }

    // 4. 检查残留超长气口（> 1.1s）
    if let Ok(script) = build_timeline_script(doc, tl, store, None, true) {
        for row in &script.rows {
            if row.pause_before_ms >= 1100 {
                issues.push(json!({
                    "severity": "info",
                    "code": "LONG_PAUSE_REMAINING",
                    "sec": row.start_sec,
                    "finding": format!(
                        "在 {:.2}s 处存在 {:.2}s 较长停顿，如追求紧凑节奏可用 clean_script 压缩",
                        row.start_sec,
                        row.pause_before_ms as f64 / 1000.0
                    ),
                }));
            }
        }
    }

    let blocker_count = issues
        .iter()
        .filter(|i| i["severity"] == "blocker")
        .count();
    let warn_count = issues.iter().filter(|i| i["severity"] == "warn").count();

    json!({
        "ok": blocker_count == 0,
        "blockerCount": blocker_count,
        "warnCount": warn_count,
        "totalDurationSec": ((max_video_end as f64 / fps) * 100.0).round() / 100.0,
        "fps": tl.fps,
        "videoClipCount": video_clip_count,
        "captionCount": caption_count,
        "jumpCutFrames": cut_frames,
        "issues": issues,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencut_core::{CaptionCue, MediaAsset, MediaKind};
    use opencut_inference::TranscriptSegment;

    fn seed_demo_project_and_store() -> (ProjectDoc, ProjectStore) {
        let store = ProjectStore::open_in_memory().expect("mem db");
        let mut doc = ProjectDoc::new("脚本剪辑单测");
        let asset_id = "asset_demo_1".to_string();
        doc.assets.push(MediaAsset {
            id: asset_id.clone(),
            name: "demo.mp4".into(),
            kind: MediaKind::Video,
            src: "https://example.com/demo.mp4".into(),
            original_file_path: Some("https://example.com/demo.mp4".into()),
            duration_sec: Some(16.0),
            width: Some(1920),
            height: Some(1080),
            fps: Some(30.0),
            source_content_hash: None,
        });
        doc.timelines[0].items.push(TimelineItem {
            id: "clip_main".into(),
            kind: ClipKind::Video,
            track_id: "V1".into(),
            start_frame: 0,
            duration_in_frames: 480,
            src_in_frame: 0,
            playback_rate: 1.0,
            source_asset_id: Some(asset_id.clone()),
            text: None,
            transform: ClipTransform::default(),
            filters: ClipFilters::default(),
            volume: 1.0,
            fade_in_frames: 0,
            fade_out_frames: 0,
            disabled: false,
            label: Some("测试口播".into()),
        });

        let tr = LocalTranscribeResponse {
            used_backend: "test".into(),
            model_path: "mock".into(),
            segments: vec![
                TranscriptSegment {
                    id: "seg_1".into(),
                    start_ms: 200,
                    end_ms: 2600,
                    text: "大家好欢迎来到 OpenCut。".into(),
                    words: vec![
                        TranscriptWord { text: "大家".into(), start_ms: 200, end_ms: 700 },
                        TranscriptWord { text: "好".into(), start_ms: 700, end_ms: 1000 },
                        TranscriptWord { text: "欢迎".into(), start_ms: 1000, end_ms: 1500 },
                        TranscriptWord { text: "来到".into(), start_ms: 1500, end_ms: 2000 },
                        TranscriptWord { text: "OpenCut。".into(), start_ms: 2000, end_ms: 2600 },
                    ],
                },
                TranscriptSegment {
                    id: "seg_2".into(),
                    start_ms: 4800,
                    end_ms: 7600,
                    text: "呃这一段念错了重来。".into(),
                    words: vec![
                        TranscriptWord { text: "呃".into(), start_ms: 4800, end_ms: 5200 },
                        TranscriptWord { text: "这一段".into(), start_ms: 5200, end_ms: 6000 },
                        TranscriptWord { text: "念错了".into(), start_ms: 6000, end_ms: 6800 },
                        TranscriptWord { text: "重来。".into(), start_ms: 6800, end_ms: 7600 },
                    ],
                },
                TranscriptSegment {
                    id: "seg_3".into(),
                    start_ms: 9000,
                    end_ms: 13000,
                    text: "现在开始正式分享核心干货。".into(),
                    words: vec![
                        TranscriptWord { text: "现在".into(), start_ms: 9000, end_ms: 9800 },
                        TranscriptWord { text: "开始".into(), start_ms: 9800, end_ms: 10600 },
                        TranscriptWord { text: "正式".into(), start_ms: 10600, end_ms: 11400 },
                        TranscriptWord { text: "分享".into(), start_ms: 11400, end_ms: 12200 },
                        TranscriptWord { text: "核心干货。".into(), start_ms: 12200, end_ms: 13000 },
                    ],
                },
            ],
            cues: vec![CaptionCue {
                id: "cue_1".into(),
                start_ms: 200,
                end_ms: 2600,
                text: "大家好欢迎来到 OpenCut。".into(),
            }],
        };
        store
            .set_kv("transcript:v2:asset_demo_1", &serde_json::to_string(&tr).unwrap())
            .expect("save tr");
        (doc, store)
    }

    #[test]
    fn read_clean_apply_find_and_validate_script_pipeline() {
        let (mut doc, store) = seed_demo_project_and_store();

        // 1. read_script 含停顿标记
        let built = build_timeline_script(&doc, &doc.timelines[0], &store, None, true).unwrap();
        assert_eq!(built.rows.len(), 3);
        assert!(built.markdown.contains("[s1]"));
        assert!(built.markdown.contains("[s2]"));
        assert!(built.markdown.contains("[silence=2.2s]"));

        // 2. clean_script 机械去固定语气词「呃」并压缩 2.2s 长停顿到 300ms
        let clean_res = clean_timeline_script(
            &mut doc,
            &store,
            None,
            Some("fillers,silence"),
            Some("compress:300"),
            None,
            Some(true),
            60,
            true,
            true,
        )
        .unwrap();
        assert_eq!(clean_res["removedFillerCount"], 1);
        assert!(clean_res["savedSec"].as_f64().unwrap() > 1.0);

        // 3. 重新 read_script 并用 apply_script 删掉口误句 [s2] + 重排（把干货句放到开头测试！）
        let built2 = build_timeline_script(&doc, &doc.timelines[0], &store, None, false).unwrap();
        assert!(!built2.markdown.contains("呃"));
        let edited_md = built2
            .markdown
            .replace("[s2] 这一段念错了重来。", "~~[s2] 这一段念错了重来。~~");

        // 干跑预览不改工程
        let preview_res =
            apply_timeline_script(&mut doc, &store, &edited_md, None, true, true, 60, true).unwrap();
        assert_eq!(preview_res["valid"], true);
        assert_eq!(preview_res["removedSegments"].as_array().unwrap().len(), 1);

        // 正式应用
        let apply_res =
            apply_timeline_script(&mut doc, &store, &edited_md, None, false, true, 60, true).unwrap();
        assert_eq!(apply_res["applied"], true);
        assert!(apply_res["syncedCaptionCount"].as_u64().unwrap() >= 2);

        // 4. find_transcript 核实口误已消失，正文仍可精准定位
        let miss = find_in_transcript(&doc, &doc.timelines[0], &store, "念错了", None, 5).unwrap();
        assert_eq!(miss["matchCount"], 0);
        let hit = find_in_transcript(&doc, &doc.timelines[0], &store, "核心干货", None, 5).unwrap();
        assert_eq!(hit["matchCount"], 1);

        // 5. validate_timeline 零阻断（无黑缝、无重叠）
        let val = validate_active_timeline(&doc, &doc.timelines[0], &store);
        assert_eq!(val["ok"], true);
        assert_eq!(val["blockerCount"], 0);
    }

    #[test]
    fn apply_script_rejects_fabricated_words() {
        let (mut doc, store) = seed_demo_project_and_store();
        let built = build_timeline_script(&doc, &doc.timelines[0], &store, None, false).unwrap();
        let bad_md = built.markdown.replace("大家好", "瞎编的台词");
        let err = apply_timeline_script(&mut doc, &store, &bad_md, None, false, true, 60, true)
            .expect_err("should reject fabricated text");
        assert!(err.contains("与源口播不匹配"));
    }

    fn overlay(id: &str, track: &str, kind: ClipKind, start: i64, dur: i64, text: Option<&str>) -> TimelineItem {
        TimelineItem {
            id: id.into(),
            kind,
            track_id: track.into(),
            start_frame: start,
            duration_in_frames: dur,
            src_in_frame: 0,
            playback_rate: 1.0,
            source_asset_id: None,
            text: text.map(str::to_string),
            transform: ClipTransform::default(),
            filters: ClipFilters::default(),
            volume: 1.0,
            fade_in_frames: 0,
            fade_out_frames: 0,
            disabled: false,
            label: None,
        }
    }

    #[test]
    fn apply_script_moves_broll_with_its_sentence_and_keeps_outside_captions() {
        let (mut doc, store) = seed_demo_project_and_store();
        // B-Roll 挂在「现在开始」(9.0s = 第 270 帧)；片尾 C1 字幕在口播区间之后
        doc.timelines[0].items.push(overlay("broll", "V2", ClipKind::Image, 270, 45, None));
        doc.timelines[0].items.push(overlay("outro_cap", "C1", ClipKind::Text, 500, 30, Some("片尾字幕")));

        let built = build_timeline_script(&doc, &doc.timelines[0], &store, None, false).unwrap();
        let edited = built
            .markdown
            .replace("[s2] 呃这一段念错了重来。", "~~[s2] 呃这一段念错了重来。~~");
        apply_timeline_script(&mut doc, &store, &edited, None, false, true, 60, true).unwrap();

        let tl = &doc.timelines[0];
        let hit = find_in_transcript(&doc, tl, &store, "现在开始", None, 5).unwrap();
        let sentence_frame = hit["matches"][0]["fromFrame"].as_i64().expect("match frame");
        let broll = tl.items.iter().find(|i| i.id == "broll").unwrap();
        assert!(
            (broll.start_frame - sentence_frame).abs() <= 3,
            "B-Roll 应跟随句子: broll={} sentence={sentence_frame}",
            broll.start_frame
        );
        assert_eq!(broll.duration_in_frames, 45);

        let outro = tl.items.iter().find(|i| i.id == "outro_cap").expect("区间外字幕必须保留");
        let speech_end = tl
            .items
            .iter()
            .filter(|i| i.track_id == "V1")
            .map(|i| i.start_frame + i.duration_in_frames)
            .max()
            .unwrap();
        assert_eq!(outro.start_frame, 500 - (480 - speech_end), "片尾字幕随口播结尾平移");
    }

    #[test]
    fn apply_transcript_cuts_tool_ripples_linked_tracks_and_rebuilds_word_captions() {
        use crate::tools::handle_tool_call;
        use crate::McpServerState;
        use std::sync::{Arc, Mutex};

        let (mut doc, store) = seed_demo_project_and_store();
        doc.timelines[0].items.push(overlay("broll", "V2", ClipKind::Image, 300, 30, None));
        doc.timelines[0].items.push(overlay("music", "A2", ClipKind::Audio, 0, 480, None));
        let store = Arc::new(store);
        let saved = store.save_project(doc, None).expect("save");
        let (tx, _rx) = tokio::sync::broadcast::channel(4);
        let state = McpServerState {
            store: Arc::clone(&store),
            compositor: Arc::new(Mutex::new(None)),
            token: "t".into(),
            skills_dir: std::env::temp_dir(),
            bound_port: Arc::new(Mutex::new(0)),
            active_project_id: Arc::new(Mutex::new(Some(saved.id.clone()))),
            change_tx: tx,
        };

        // 删掉 4.8s~7.6s 的口误句（144~228 帧，共约 84 帧）
        let res = handle_tool_call(
            &state,
            "apply_transcript_cuts",
            &serde_json::json!({ "itemId": "clip_main", "removeRangesSec": [{ "startSec": 4.8, "endSec": 7.6 }], "padSec": 0.0 }),
        );
        assert!(res.get("isError").is_none(), "tool error: {res}");
        let body: Value = serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["keptSegmentCount"], 2);

        let doc = store.load_project(&saved.id).unwrap().unwrap();
        let tl = &doc.timelines[0];
        let broll = tl.items.iter().find(|i| i.id == "broll").unwrap();
        assert_eq!(broll.start_frame, 300 - 84, "B-Roll 跟随后半段口播前移");
        let music = tl.items.iter().find(|i| i.id == "music").unwrap();
        assert_eq!(music.start_frame + music.duration_in_frames, 480 - 84, "背景音乐结尾跟随口播结尾");

        let caps: Vec<&TimelineItem> = tl.items.iter().filter(|i| i.track_id == "C1").collect();
        assert!(caps.len() >= 2, "应按词级时间戳重建字幕，而不是只用 cue");
        assert!(caps.iter().all(|c| !c.text.as_deref().unwrap_or("").contains("念错")));
        assert!(caps.iter().any(|c| c.text.as_deref().unwrap_or("").contains("干货")));
    }
}
