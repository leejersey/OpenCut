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

use crate::cut_snap::{frames_covering, settle_cut, snap_span, CutSide, EnergyEnvelope, WordBounds, NEIGHBOR_SLACK_MS, SNAP_PAD_MS};
use crate::caption_break::{plan_lines, split_leading_punct, text_width, CaptionToken, MIN_SHOW_SEC};
use crate::caption_sync::{sync_captions, AutoCaptions, CaptionMapping, CaptionSeg};
use crate::ripple::{carry_transitions, clear_captions_in_span, is_caption_item, ripple_linked_items, RippleMap, RippleSeg};
use opencut_core::{
    clip_ops, CaptionSource, ClipFilters, ClipKind, ClipTransform, ProjectDoc, SpeedMap, Timeline, TimelineItem,
};
use opencut_inference::{LocalTranscribeResponse, TranscriptWord};
use opencut_storage::ProjectStore;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

mod repeats;
pub use repeats::{list_repeats, local_listener, remove_repeats};

/// 确定无意义语气词（严格遵循 OpenChatCut talking-head-guide：不碰 `然后/就是/对/所以/但是/那个` 等上下文词）
const FIXED_FILLERS: &[&str] = &["um", "uh", "er", "ah", "呃", "额"];

#[derive(Debug, Clone)]
pub struct ScriptWord {
    pub asset_id: String,
    pub track_id: String,
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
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

impl BuiltScript {
    /// 按播放顺序能听到的全部字
    fn played(&self) -> Vec<&ScriptWord> {
        self.rows.iter().flat_map(|r| r.words.iter()).collect()
    }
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
            // 全角标点自带间距，后面不再加空格
            let full_width_punct = matches!(prev_ch, '，' | '。' | '！' | '？' | '、' | '；' | '：' | '…' | '”' | '）' | '》');
            let need_space = !full_width_punct
                && !(is_cjk(prev_ch) && is_cjk(next_ch))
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

fn format_mm_ss(sec: f64) -> String {
    let total = sec.max(0.0).round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// 将 `BuiltScript` 渲染为带每段起止时间码（`[s12 01:15-01:28] ...`）的 Markdown，方便大模型做长视频内容结构与时长分析
pub fn render_timed_script_markdown(built: &BuiltScript) -> String {
    let mut header = format!(
        "# Timeline\n<!-- script-stamp:{} -->\n<!-- script-track:{} -->\n",
        built.stamp, built.track_id
    );
    if built.show_silence {
        header.push_str("<!-- script-silence:true -->\n");
    }
    header.push_str("<!-- script:body -->\n\n");

    let mut body_lines = Vec::new();
    body_lines.push(format!("## {}", built.track_id));
    let mut last_source = String::new();
    for row in &built.rows {
        if row.source_name != last_source {
            body_lines.push(format!("### {}", row.source_name));
            last_source = row.source_name.clone();
        }
        if built.show_silence && row.pause_before_ms >= 250 {
            body_lines.push(format!(
                "[silence={}s]",
                format_sec_compact(row.pause_before_ms)
            ));
        }
        body_lines.push(format!(
            "[s{} {}-{}] {}",
            row.sn,
            format_mm_ss(row.start_sec),
            format_mm_ss(row.end_sec),
            row.text
        ));
    }
    format!("{header}{}\n", body_lines.join("\n"))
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
                // 从视频分离出的音频跟随视频剪辑，不作为口播轨
                && !(i.kind == ClipKind::Audio && i.link_group.is_some())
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
                    .and_then(|aid| load_transcript_words(store, aid))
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
    crate::caption_sync::load_transcript(store, asset_id)
}

pub(crate) fn flatten_response_words(resp: &LocalTranscribeResponse) -> Vec<TranscriptWord> {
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

/// 已被剪掉、可在逐字稿编辑器里恢复的源词（夹在两个保留字之间，或第一个保留字之前 / 最后一个之后）
const MAX_REMOVED_PER_GAP: usize = 300;
const EDGE_REMOVED_WINDOW_MS: u64 = 10_000;

/// 逐字稿编辑器（界面）用的结构化逐字稿：每行每个字带时间轴帧，用于点字跳转与播放高亮；
/// `removed` 列出每个位置被剪掉的原文（afterIndex = -1 表示在本行第一个字之前），可选中恢复
pub fn transcript_view(
    doc: &ProjectDoc,
    tl: &Timeline,
    store: &ProjectStore,
    requested_track: Option<&str>,
) -> Result<Value, String> {
    let built = build_timeline_script(doc, tl, store, requested_track, false)?;
    let mut source_words: HashMap<String, Vec<TranscriptWord>> = HashMap::new();
    let mut speakers = HashMap::new();
    for r in &built.rows {
        if !source_words.contains_key(&r.asset_id) {
            let words = load_transcript_words(store, &r.asset_id).map(|r| flatten_response_words(&r)).unwrap_or_default();
            source_words.insert(r.asset_id.clone(), words);
            speakers.insert(r.asset_id.clone(), crate::highlights::load_speakers(store, &r.asset_id));
        }
    }
    // 源上开始时间不早于 `ms` 的字（逐字稿按开始时间递增）
    let words_from = |asset: &str, ms: u64| -> &[TranscriptWord] {
        let all = source_words.get(asset).map_or(&[][..], |w| w.as_slice());
        &all[all.partition_point(|w| w.start_ms < ms)..]
    };
    // 扁平的保留字序列：(行下标, 行内下标, 字)
    let flat: Vec<(usize, usize, &ScriptWord)> = built
        .rows
        .iter()
        .enumerate()
        .flat_map(|(ri, r)| r.words.iter().enumerate().map(move |(wi, w)| (ri, wi, w)))
        .collect();
    let mut removed: Vec<Vec<Value>> = vec![Vec::new(); built.rows.len()];
    let gap_json = |after: i64, ws: Vec<&TranscriptWord>, asset: &str| {
        json!({
            "afterIndex": after,
            "words": ws.iter().map(|w| json!({ "text": w.text, "startMs": w.start_ms, "endMs": w.end_ms, "assetId": asset })).collect::<Vec<_>>(),
        })
    };
    for (k, (ri, wi, w)) in flat.iter().enumerate() {
        let prev = if k > 0 { Some(flat[k - 1].2) } else { None };
        let between: Vec<&TranscriptWord> = match prev {
            // 与上一个保留字同素材且源上向前推进：两者之间缺的字就是被剪掉的
            Some(p) if p.asset_id == w.asset_id && w.start_ms > p.end_ms => words_from(&w.asset_id, p.end_ms.saturating_sub(5))
                .iter()
                .take_while(|s| s.start_ms < w.start_ms)
                .filter(|s| s.end_ms <= w.start_ms + 5)
                .take(MAX_REMOVED_PER_GAP)
                .collect(),
            // 本素材第一次出现：开头被剪掉的一小段
            p if p.is_none_or(|p| p.asset_id != w.asset_id) => words_from(&w.asset_id, w.start_ms.saturating_sub(EDGE_REMOVED_WINDOW_MS))
                .iter()
                .take_while(|s| s.start_ms < w.start_ms)
                .filter(|s| s.end_ms <= w.start_ms + 5)
                .collect(),
            _ => Vec::new(),
        };
        if !between.is_empty() {
            removed[*ri].push(gap_json(*wi as i64 - 1, between, &w.asset_id));
        }
        // 最后一个保留字之后被剪掉的结尾
        let next_same = flat.get(k + 1).is_some_and(|n| n.2.asset_id == w.asset_id);
        if !next_same {
            let tail: Vec<&TranscriptWord> = words_from(&w.asset_id, w.end_ms.saturating_sub(5))
                .iter()
                .take_while(|s| s.start_ms <= w.end_ms + EDGE_REMOVED_WINDOW_MS)
                .collect();
            if !tail.is_empty() {
                removed[*ri].push(gap_json(*wi as i64, tail, &w.asset_id));
            }
        }
    }
    let rows: Vec<Value> = built
        .rows
        .iter()
        .enumerate()
        .map(|(ri, r)| {
            let speaker = speakers.get(&r.asset_id).and_then(|s| s.as_ref()).and_then(|spans| {
                let first = r.words.first()?;
                crate::highlights::speaker_at(spans, (first.start_ms + first.end_ms) / 2).map(str::to_string)
            });
            json!({
                "sn": r.sn,
                "assetId": r.asset_id,
                "sourceName": r.source_name,
                "pauseBeforeMs": r.pause_before_ms,
                "speaker": speaker,
                "words": r.words.iter().map(|w| json!({
                    "text": w.text,
                    "startFrame": w.tl_start_frame,
                    "endFrame": w.tl_end_frame,
                })).collect::<Vec<_>>(),
                "removed": removed[ri],
            })
        })
        .collect();
    Ok(json!({
        "trackId": built.track_id,
        "stamp": built.stamp,
        "totalDurationSec": built.total_duration_sec,
        "rows": rows,
    }))
}

/// 逐字稿编辑器的一次修改：删字、恢复已剪掉的原文、调整段落顺序
#[derive(Debug, Default, Clone)]
pub struct TranscriptEdits {
    /// 段号 → 被删字的下标
    pub deleted: HashMap<usize, HashSet<usize>>,
    /// 恢复的原文：(段号, 插在该段第几个字之后（-1 = 段首）, 源开始 ms, 源结束 ms)
    pub restores: Vec<(usize, i64, u64, u64)>,
    /// 新的段落顺序（省略或不完整时按原顺序，缺的段号接在后面）
    pub order: Option<Vec<usize>>,
}

/// 按逐字稿编辑器的修改重建口播轨：与 AI 剪辑同一流程（吸附静音、交叉淡化、字幕重建、跨轨联动、关联音频）
pub fn apply_transcript_edits(
    doc: &mut ProjectDoc,
    store: &ProjectStore,
    requested_track: Option<&str>,
    expected_stamp: &str,
    edits: &TranscriptEdits,
) -> Result<Value, String> {
    let active_id = doc.active_timeline_id.clone();
    let built = {
        let tl = doc
            .timelines
            .iter()
            .find(|t| t.id == active_id)
            .ok_or_else(|| "未找到活跃时间轴".to_string())?;
        build_timeline_script(doc, tl, store, requested_track, false)?
    };
    if built.stamp != expected_stamp {
        return Err("逐字稿已变化（时间轴在别处被修改），请刷新后再操作".into());
    }
    let mut order: Vec<usize> = edits.order.clone().unwrap_or_default();
    order.retain(|sn| built.rows.iter().any(|r| r.sn == *sn));
    for r in &built.rows {
        if !order.contains(&r.sn) {
            order.push(r.sn);
        }
    }
    let mut source_words: HashMap<String, Vec<TranscriptWord>> = HashMap::new();
    let mut kept: Vec<(ScriptWord, Option<u64>)> = Vec::new();
    let (mut deleted_count, mut restored_count) = (0usize, 0usize);
    for sn in order {
        let row = built.rows.iter().find(|r| r.sn == sn).expect("order filtered to existing rows");
        let src = source_words
            .entry(row.asset_id.clone())
            .or_insert_with(|| load_transcript_words(store, &row.asset_id).map(|r| flatten_response_words(&r)).unwrap_or_default());
        let del = edits.deleted.get(&sn);
        let mut push_restored = |after: i64, kept: &mut Vec<(ScriptWord, Option<u64>)>| {
            let mut picks: Vec<&(usize, i64, u64, u64)> =
                edits.restores.iter().filter(|r| r.0 == sn && r.1 == after).collect();
            picks.sort_by_key(|r| r.2);
            for (_, _, s_ms, e_ms) in picks.into_iter().map(|r| (r.0, r.1, r.2, r.3)) {
                let Some(tw) = src.iter().find(|w| w.start_ms == s_ms && w.end_ms == e_ms) else {
                    continue;
                };
                let neighbor = row.words.get(after.max(0) as usize).or(row.words.first());
                let Some(nb) = neighbor else { continue };
                let mut w = nb.clone();
                w.text = tw.text.clone();
                w.start_ms = tw.start_ms;
                w.end_ms = tw.end_ms;
                kept.push((w, None));
                restored_count += 1;
            }
        };
        push_restored(-1, &mut kept);
        for (i, w) in row.words.iter().enumerate() {
            if del.is_some_and(|d| d.contains(&i)) {
                deleted_count += 1;
            } else {
                kept.push((w.clone(), None));
            }
            push_restored(i as i64, &mut kept);
        }
    }
    let original = built.total_duration_sec;
    let snap_sources = snap_sources_for(doc);
    let tl = doc
        .timelines
        .iter_mut()
        .find(|t| t.id == active_id)
        .ok_or_else(|| "未找到活跃时间轴".to_string())?;
    let (clip_count, new_duration_sec, synced) =
        commit_word_sequence_to_timeline(tl, store, &built.track_id, &built.played(), &kept, 60, true, true, Some(&snap_sources), None)?;
    Ok(json!({
        "applied": true,
        "trackId": built.track_id,
        "newClipCount": clip_count,
        "originalDurationSec": original,
        "newDurationSec": new_duration_sec,
        "savedSec": ((original - new_duration_sec) * 100.0).round() / 100.0,
        "deletedWordCount": deleted_count,
        "restoredWordCount": restored_count,
        "syncedCaptionCount": synced,
    }))
}

/// 把「删除哪些字」写成带 ~~删除线~~ 的 timeline.md（`deleted`: 段号 → 该段内被删字的下标）
pub fn script_with_deletions(built: &BuiltScript, deleted: &HashMap<usize, HashSet<usize>>) -> String {
    let mut md = built.markdown.clone();
    for row in &built.rows {
        let Some(del) = deleted.get(&row.sn).filter(|d| !d.is_empty()) else {
            continue;
        };
        let original = format!("[s{}] {}", row.sn, row.text);
        let edited = if (0..row.words.len()).all(|i| del.contains(&i)) {
            format!("~~{original}~~")
        } else {
            // 相邻同状态的字合成一段，被删的段落包上 ~~ ~~
            let mut pieces: Vec<String> = Vec::new();
            let mut i = 0;
            while i < row.words.len() {
                let struck = del.contains(&i);
                let mut j = i;
                while j < row.words.len() && del.contains(&j) == struck {
                    j += 1;
                }
                let toks: Vec<&str> = row.words[i..j].iter().map(|w| w.text.as_str()).collect();
                let text = join_words(&toks);
                pieces.push(if struck { format!("~~{text}~~") } else { text });
                i = j;
            }
            let mut line = String::new();
            for p in pieces {
                let needs_space = line
                    .trim_end_matches('~')
                    .chars()
                    .last()
                    .is_some_and(|c| c.is_ascii_alphanumeric())
                    && p.trim_start_matches('~').chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
                if needs_space {
                    line.push(' ');
                }
                line.push_str(&p);
            }
            format!("[s{}] {}", row.sn, line)
        };
        md = md.replacen(&format!("{original}\n"), &format!("{edited}\n"), 1);
    }
    md
}

/// 逐字稿编辑器删字：校验逐字稿未变化（stamp）后，按与 AI 相同的自然剪辑流程写回时间轴
pub fn apply_word_deletions(
    doc: &mut ProjectDoc,
    store: &ProjectStore,
    requested_track: Option<&str>,
    expected_stamp: &str,
    deleted: &HashMap<usize, HashSet<usize>>,
) -> Result<Value, String> {
    let built = {
        let tl = doc
            .timelines
            .iter()
            .find(|t| t.id == doc.active_timeline_id)
            .ok_or_else(|| "未找到活跃时间轴".to_string())?;
        build_timeline_script(doc, tl, store, requested_track, false)?
    };
    if built.stamp != expected_stamp {
        return Err("逐字稿已变化（时间轴在别处被修改），请刷新后再删".into());
    }
    let md = script_with_deletions(&built, deleted);
    apply_timeline_script(doc, store, &md, Some(&built.track_id), false, true, 60, true, true)
}

/// 某个字在成片里能听到的位置：第几个片段、源上从哪到哪
struct HeardWord {
    clip: usize,
    word: usize,
    start_ms: u64,
    end_ms: u64,
}

/// `heard_words` 的结果里属于第 `clip` 个片段的部分
fn heard_in(heard: &[HeardWord], clip: usize) -> &[HeardWord] {
    let from = heard.partition_point(|h| h.clip < clip);
    &heard[from..from + heard[from..].partition_point(|h| h.clip == clip)]
}

/// 按播放顺序的片段源区间（`None` = 别的素材）→ 每个字能不能听到、算在哪个片段里。
/// 一个字中间的静音被切掉后，声音会分在前后两个片段里：合起来判断还在不在，在的话只算进声音最多的那段，
/// 既不漏字也不重字。
fn heard_words(ranges: &[Option<(u64, u64)>], words: &[TranscriptWord], fps: f64) -> Vec<HeardWord> {
    // 切点吸附允许越过相邻字的 ASR 边界（再加一帧取整）：只剩这点残留的字视为已被剪掉
    let residue_ms = NEIGHBOR_SLACK_MS + (1000.0 / fps.max(1.0)).ceil() as u64;
    let mut pieces: Vec<Vec<HeardWord>> = words.iter().map(|_| Vec::new()).collect();
    for (clip, range) in ranges.iter().enumerate() {
        let Some((lo, hi)) = *range else { continue };
        for (word, w) in words.iter().enumerate() {
            let (start_ms, end_ms) = (w.start_ms.max(lo), w.end_ms.min(hi));
            if start_ms >= end_ms {
                continue;
            }
            let (heard, len) = (end_ms - start_ms, w.end_ms - w.start_ms);
            if heard <= residue_ms && heard * 5 < len * 4 {
                continue;
            }
            pieces[word].push(HeardWord { clip, word, start_ms, end_ms });
        }
    }

    let mut out: Vec<HeardWord> = Vec::new();
    for (w, pieces) in words.iter().zip(pieces) {
        let mut group: Vec<HeardWord> = Vec::new();
        let mut settle = |group: &mut Vec<HeardWord>| {
            let (Some(first), Some(last)) = (group.first(), group.last()) else {
                return;
            };
            let heard: u64 = group.iter().map(|p| p.end_ms - p.start_ms).sum();
            // 首尾都在，只是中间的静音被切掉
            let whole = group.len() > 1 && first.start_ms == w.start_ms && last.end_ms == w.end_ms;
            // 片尾起音已在片内的最后一个字
            let starts_inside = last.start_ms == w.start_ms && last.end_ms < w.end_ms && heard >= 30;
            // 识别时间里吞了一段停顿的字：字音在末尾，停顿被裁掉后末尾还在就是还在（残留的零头上面已经去掉）
            let ends_inside = w.end_ms - w.start_ms > SpokenWords::MAX_TRUSTED_MS && last.end_ms == w.end_ms;
            if heard * 2 >= w.end_ms - w.start_ms || whole || starts_inside || ends_inside {
                out.extend(group.drain(..).max_by_key(|p| p.end_ms - p.start_ms));
            }
            group.clear();
        };
        for p in pieces {
            // 紧挨着往后播的才是同一次发音；同一句被放了两遍时各算各的
            if group.last().is_some_and(|g| p.clip != g.clip + 1 || p.start_ms < g.end_ms) {
                settle(&mut group);
            }
            group.push(p);
        }
        settle(&mut group);
    }
    out.sort_by_key(|h| (h.clip, h.word));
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
    let mut heard_by_asset: HashMap<&str, Vec<HeardWord>> = HashMap::new();
    for (aid, words) in &transcript_cache {
        let ranges: Vec<Option<(u64, u64)>> = clips
            .iter()
            .map(|c| (c.source_asset_id.as_deref() == Some(aid.as_str())).then(|| clip_source_ms(c, fps)))
            .collect();
        heard_by_asset.insert(aid.as_str(), heard_words(&ranges, words, fps));
    }
    for (clip_idx, clip) in clips.iter().enumerate() {
        let Some(aid) = clip.source_asset_id.as_deref() else {
            continue;
        };
        let Some(words) = transcript_cache.get(aid) else {
            continue;
        };
        let speed = SpeedMap::new(clip);
        let clip_src_start_ms = ((clip.src_in_frame as f64) / fps * 1000.0).round() as u64;

        let heard = heard_by_asset.get(aid).map(Vec::as_slice).unwrap_or_default();
        for h in heard_in(heard, clip_idx) {
            let w = &words[h.word];
            let (clamped_s, clamped_e) = (h.start_ms, h.end_ms);
            let clamped_e = clamped_e.max(clamped_s + 20);
            let rel_s_frames =
                speed.local_at(clamped_s.saturating_sub(clip_src_start_ms) as f64 / 1000.0 * fps).round() as i64;
            let rel_e_frames =
                speed.local_at(clamped_e.saturating_sub(clip_src_start_ms) as f64 / 1000.0 * fps).round() as i64;

            playable_words.push(ScriptWord {
                asset_id: aid.to_string(),
                track_id: track_id.clone(),
                text: w.text.clone(),
                start_ms: clamped_s,
                end_ms: clamped_e,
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

            // 标点跟着前面的字，不单独成段
            let only_punct = split_leading_punct(&w.text).1.trim().is_empty();
            if !same_asset
                || (!only_punct
                    && (!same_clip || effective_gap_ms >= 550 || prev_ends_sentence || char_count >= 28))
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
    // 校验码只看台词：显示停顿与否都是同一条时间轴，不能因此对不上
    let spoken: Vec<&str> = body_lines.iter().map(String::as_str).filter(|l| !l.starts_with("[silence=")).collect();
    let stamp = djb2_stamp(&spoken.join("\n"));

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
            // 兼容 [s12] 以及带时间码的 [s12 01:15-01:28]
            let sn_token = num_str.split_whitespace().next().unwrap_or("");
            let sn: usize = sn_token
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
    let is_punct = |k: usize| words.get(k).is_some_and(|w| norm_text(&w.text).is_empty());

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
                while is_punct(wi) {
                    wi += 1;
                }
                if !run.struck {
                    kept.extend(fs..wi);
                }
            } else {
                let sample: String = run.text.chars().take(24).collect();
                return Err(format!(
                    "timeline.md 第 {line_no} 行: 文本「{sample}」与源口播不匹配——脚本剪辑只能用 ~~删除~~ 删词、删行或调换顺序，不能改写原口播台词"
                ));
            }
        } else {
            // 标点跟着前面的字：比对时不看标点，漏掉它会被当成删了一个字，在句末凭空多切一刀
            while is_punct(wi) {
                wi += 1;
            }
            if !run.struck {
                kept.extend(start..wi);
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
    /// 段内第一个字的 ASR 开始 / 最后一个字的 ASR 结束（切点吸附的起点）
    first_word_start_ms: u64,
    last_word_end_ms: u64,
    /// 本段与源上紧随其后的下一段之间要保留的停顿（压缩停顿时设置）
    pause_after_ms: Option<u64>,
    /// 吸附得到的真实发音起止（无能量包络时为 None）
    speech_start_ms: Option<u64>,
    speech_end_ms: Option<u64>,
    /// 沿用旧时间轴上的入点 / 出点（源帧）：那里本来就是切点或片段边缘，不再吸附、不重新取整
    fixed_start_frame: Option<i64>,
    fixed_end_frame: Option<i64>,
    /// 口播轨上没有台词的片段（空镜、图片、无转写的视频等）：原样保留，只随前后内容移动
    passthrough: bool,
    label: String,
}

impl PlannedSpan {
    /// 从第 `idx` 个保留词开始的新一段
    fn for_word(w: &ScriptWord, src_start_ms: u64, src_end_ms: u64, idx: usize) -> Self {
        let label = if idx == 0 { w.template_item.label.clone() } else { None };
        Self {
            template: w.template_item.clone(),
            asset_id: w.asset_id.clone(),
            src_start_ms,
            src_end_ms: src_end_ms.max(src_start_ms + 40),
            first_word_start_ms: w.start_ms,
            last_word_end_ms: w.end_ms,
            pause_after_ms: None,
            speech_start_ms: None,
            speech_end_ms: None,
            fixed_start_frame: None,
            fixed_end_frame: None,
            passthrough: false,
            label: label.unwrap_or_else(|| "口播片段".into()),
        }
    }

    fn passthrough(item: &TimelineItem, fps: f64) -> Self {
        let (start_ms, end_ms) = clip_source_ms(item, fps);
        Self {
            template: item.clone(),
            asset_id: item.source_asset_id.clone().unwrap_or_default(),
            src_start_ms: start_ms,
            src_end_ms: end_ms,
            first_word_start_ms: start_ms,
            last_word_end_ms: end_ms,
            pause_after_ms: None,
            speech_start_ms: None,
            speech_end_ms: None,
            fixed_start_frame: None,
            fixed_end_frame: None,
            passthrough: true,
            label: String::new(),
        }
    }
}

/// 口播轨上可以带台词的片段（重剪时整体替换）
fn is_speech_clip(i: &TimelineItem, track_id: &str) -> bool {
    i.track_id == track_id
        && !i.disabled
        && matches!(i.kind, ClipKind::Video | ClipKind::Audio)
        && i.source_asset_id.is_some()
}

/// 口播轨上的非口播画面（图片、复合片段、动画等）：占着时间，重剪时必须跟着前后内容一起移动
fn is_still_clip(i: &TimelineItem, track_id: &str) -> bool {
    i.track_id == track_id
        && !i.disabled
        && matches!(i.kind, ClipKind::Image | ClipKind::Solid | ClipKind::MotionGraphic | ClipKind::Sequence)
}

fn src_out_frame(i: &TimelineItem) -> i64 {
    (i.src_in_frame as f64 + clip_ops::src_length(i)).round() as i64
}

/// 片段播放的源区间（毫秒）
fn clip_source_ms(i: &TimelineItem, fps: f64) -> (u64, u64) {
    let ms = |f: i64| (f.max(0) as f64 / fps * 1000.0).round() as u64;
    (ms(i.src_in_frame), ms(src_out_frame(i)))
}

/// 切点吸附所需的素材路径（asset_id → 本地文件）；None 表示不吸附
pub(crate) type SnapSources = HashMap<String, std::path::PathBuf>;

pub(crate) fn snap_sources_for(doc: &ProjectDoc) -> SnapSources {
    doc.assets
        .iter()
        .map(|a| {
            let p = a.original_file_path.as_deref().unwrap_or(a.src.as_str());
            (a.id.clone(), std::path::PathBuf::from(p))
        })
        .filter(|(_, p)| p.is_file())
        .collect()
}

/// 按源音频能量把各段首尾吸附到真实静音（修正 ASR 时间戳偏早导致的吞字），并消除相邻段在源上的重叠
fn snap_planned_spans(spans: &mut [PlannedSpan], store: &ProjectStore, sources: &SnapSources) {
    let mut bounds_cache: HashMap<String, Option<WordBounds>> = HashMap::new();
    for sp in spans.iter_mut().filter(|sp| !sp.passthrough) {
        let Some(path) = sources.get(&sp.asset_id) else {
            continue;
        };
        let Some(env) = EnergyEnvelope::load(path) else {
            continue;
        };
        let bounds = bounds_cache.entry(sp.asset_id.clone()).or_insert_with(|| {
            load_transcript_words(store, &sp.asset_id).map(|resp| {
                WordBounds::new(
                    flatten_response_words(&resp)
                        .iter()
                        .map(|w| (w.start_ms, w.end_ms))
                        .collect(),
                )
            })
        });
        let (ns, ne) = snap_span(&env, bounds.as_ref(), sp.first_word_start_ms, sp.last_word_end_ms);
        let lo = bounds
            .as_ref()
            .and_then(|b| b.prev_end_before(sp.first_word_start_ms))
            .unwrap_or(0);
        let hi = bounds
            .as_ref()
            .and_then(|b| b.next_start_after(sp.last_word_end_ms))
            .unwrap_or(u64::MAX);
        if sp.fixed_start_frame.is_none() {
            sp.src_start_ms = sp.src_start_ms.min(ns).max(lo.min(ns));
        }
        if sp.fixed_end_frame.is_none() {
            // 有意保留的停顿可以比吸附结果更长，但不越过下一个字
            sp.src_end_ms = sp.src_end_ms.max(ne).min(hi.max(ne));
        }
        sp.speech_start_ms = Some(ns + SNAP_PAD_MS.min(sp.first_word_start_ms.saturating_sub(ns)));
        sp.speech_end_ms = Some(ne.saturating_sub(SNAP_PAD_MS).max(sp.last_word_end_ms));
    }
    apply_precise_pauses(spans);
    dedupe_adjacent_overlap(spans);
}

/// 素材 → 声音包络与逐字稿里的字（切点质检与修复共用）
struct CutSources(HashMap<String, (std::sync::Arc<EnergyEnvelope>, Option<WordBounds>)>);

impl CutSources {
    fn load<'a>(store: &ProjectStore, sources: &SnapSources, assets: impl Iterator<Item = &'a str>) -> Self {
        let mut out = HashMap::new();
        for id in assets {
            if out.contains_key(id) {
                continue;
            }
            let Some(env) = sources.get(id).and_then(|p| EnergyEnvelope::load(p)) else {
                continue;
            };
            let bounds = load_transcript_words(store, id).map(|resp| {
                WordBounds::new(flatten_response_words(&resp).iter().map(|w| (w.start_ms, w.end_ms)).collect())
            });
            out.insert(id.to_string(), (env, bounds));
        }
        Self(out)
    }

    fn side(&self, asset: &str) -> Option<CutSide<'_>> {
        self.0.get(asset).map(|(env, bounds)| CutSide { env, bounds: bounds.as_ref() })
    }
}

impl PlannedSpan {
    /// 帧对齐后的源区间（起始帧，结束帧）
    fn frame_range(&self, fps: f64) -> (i64, i64) {
        let (start, len) = frames_covering(self.src_start_ms, self.src_end_ms, fps);
        let start_f = self.fixed_start_frame.unwrap_or(start);
        (start_f, self.fixed_end_frame.unwrap_or(start + len).max(start_f + 1))
    }
}

/// 逐个切点收尾：仍切在发音里的一侧挪到静音处，其余不动。`keep_fixed` 时不碰指定了帧的一侧
fn settle_planned_cuts(spans: &mut [PlannedSpan], store: &ProjectStore, sources: &SnapSources, fps: f64, keep_fixed: bool) {
    let loaded = CutSources::load(store, sources, spans.iter().filter(|s| !s.passthrough).map(|s| s.asset_id.as_str()));
    for i in 1..spans.len() {
        let (left, right) = spans.split_at_mut(i);
        let (a, b) = (&mut left[i - 1], &mut right[0]);
        if a.passthrough || b.passthrough || (keep_fixed && (a.fixed_end_frame.is_some() || b.fixed_start_frame.is_some())) {
            continue;
        }
        let ((a_start, a_end), (b_start, _)) = (a.frame_range(fps), b.frame_range(fps));
        let same_asset = a.asset_id == b.asset_id;
        // 取整后重叠一帧的本来就是连着的
        if same_asset && (a_start..=a_end).contains(&b_start) {
            continue;
        }
        if same_asset && repeats::is_checked_join(store, &a.asset_id, fps, a_end, b_start) {
            continue;
        }
        let (Some(sa), Some(sb)) = (loaded.side(&a.asset_id), loaded.side(&b.asset_id)) else {
            continue;
        };
        let (end, start) = settle_cut(sa, a_end, sb, b_start, same_asset, fps);
        if end != a_end {
            a.fixed_end_frame = Some(end);
        }
        if start != b_start {
            b.fixed_start_frame = Some(start);
        }
    }
}

/// 压缩停顿按真实发音边界计算：A 的发音结束到 B 的发音开始之间只留目标时长，平分在切点两侧。
/// （ASR 时间戳偏早，若按时间戳留停顿，实际听到的静音会比目标短、甚至吃掉字尾）
fn apply_precise_pauses(spans: &mut [PlannedSpan]) {
    for i in 0..spans.len().saturating_sub(1) {
        let (left, right) = spans.split_at_mut(i + 1);
        let (a, b) = (&mut left[i], &mut right[0]);
        let Some(target) = a.pause_after_ms else {
            continue;
        };
        if b.passthrough || a.asset_id != b.asset_id || b.first_word_start_ms <= a.last_word_end_ms {
            continue;
        }
        let (Some(real_end), Some(real_start)) = (a.speech_end_ms, b.speech_start_ms) else {
            continue;
        };
        if real_start <= real_end {
            continue;
        }
        let silence = real_start - real_end;
        if silence > target {
            a.src_end_ms = real_end + target / 2;
            b.src_start_ms = real_start - (target - target / 2);
        } else {
            // 实际静音本就不长于目标：完整保留，两段在源上首尾相接
            a.src_end_ms = real_end + silence / 2;
            b.src_start_ms = a.src_end_ms;
        }
    }
}

/// 时间轴上相邻、源上重叠的两段（同素材）：后一段从前一段结尾开始，避免同一段声音播两遍
fn dedupe_adjacent_overlap(spans: &mut [PlannedSpan]) {
    for i in 1..spans.len() {
        let (prev, cur) = spans.split_at_mut(i);
        let (a, b) = (&prev[i - 1], &mut cur[0]);
        if !a.passthrough
            && !b.passthrough
            && a.asset_id == b.asset_id
            && b.src_start_ms < a.src_end_ms
            && b.src_start_ms >= a.src_start_ms
        {
            b.src_start_ms = a.src_end_ms;
            b.fixed_start_frame = None;
            b.src_end_ms = b.src_end_ms.max(b.src_start_ms + 40);
        }
    }
}

/// 素材里时间可信的字。句尾越说越轻的字（的、了）音量会低到像余音，收紧停顿时不能切进去；
/// 识别时间过长的字多半吞了停顿，不算
struct SpokenWords(HashMap<String, Vec<(u64, u64)>>);

impl SpokenWords {
    const MAX_TRUSTED_MS: u64 = 400;

    fn load<'a>(store: &ProjectStore, assets: impl Iterator<Item = &'a str>) -> Self {
        let mut out: HashMap<String, Vec<(u64, u64)>> = HashMap::new();
        for id in assets {
            if out.contains_key(id) {
                continue;
            }
            let mut words: Vec<(u64, u64)> = load_transcript_words(store, id)
                .map(|resp| flatten_response_words(&resp))
                .unwrap_or_default()
                .iter()
                .filter(|w| !split_leading_punct(&w.text).1.trim().is_empty())
                .filter(|w| w.end_ms > w.start_ms && w.end_ms - w.start_ms <= Self::MAX_TRUSTED_MS)
                .map(|w| (w.start_ms, w.end_ms))
                .collect();
            words.sort_unstable();
            out.insert(id.to_string(), words);
        }
        Self(out)
    }

    /// 与 `[lo, hi)` 有重叠的字
    fn within(&self, asset: &str, lo: u64, hi: u64) -> impl Iterator<Item = (u64, u64)> + '_ {
        let words = self.0.get(asset).map_or(&[][..], Vec::as_slice);
        let from = words.partition_point(|w| w.0 + Self::MAX_TRUSTED_MS < lo);
        words[from..].iter().copied().take_while(move |w| w.0 < hi).filter(move |w| w.1 > lo)
    }

    /// `[lo, hi)` 去掉字占用的时间后剩下的部分
    fn gaps(&self, asset: &str, lo: u64, hi: u64) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        let mut from = lo;
        for (s, e) in self.within(asset, lo, hi) {
            if s > from {
                out.push((from, s));
            }
            from = from.max(e);
        }
        if from < hi {
            out.push((from, hi));
        }
        out
    }
}

/// 扫描已规划片段内部的真实 PCM 音频能量，把被 ASR 时间戳吞噬掉的超长死寂空白（如无 VAD 时单字拉长数秒）
/// 直接按真实波形切开并压缩到 `rule` 允许的停顿时长，同时裁掉片段首尾多余的长死寂。
fn split_spans_on_real_silences(
    spans: &mut Vec<PlannedSpan>,
    sources: &SnapSources,
    spoken: &SpokenWords,
    rule: PauseRule,
) -> usize {
    let trigger_ms = match rule {
        PauseRule::Cap(cap) => (cap + 120).max(480),
        PauseRule::Tiered { sentence_max_ms, .. } => sentence_max_ms + 100,
    };
    const EDGE_KEEP_MS: u64 = 80;
    const MIN_KEEP_SPAN_MS: u64 = 80;

    let mut out: Vec<PlannedSpan> = Vec::with_capacity(spans.len());
    let mut split_count: usize = 0;

    for sp in spans.drain(..) {
        if sp.passthrough {
            out.push(sp);
            continue;
        }
        let Some(path) = sources.get(&sp.asset_id) else {
            out.push(sp);
            continue;
        };
        let Some(env) = EnergyEnvelope::load(path) else {
            out.push(sp);
            continue;
        };
        let silences: Vec<(u64, u64)> = env
            .find_silences(sp.src_start_ms, sp.src_end_ms, trigger_ms)
            .into_iter()
            .flat_map(|(lo, hi)| spoken.gaps(&sp.asset_id, lo, hi))
            .filter(|(lo, hi)| hi - lo >= trigger_ms)
            .collect();
        if silences.is_empty() {
            out.push(sp);
            continue;
        }

        let mut cur_start = sp.src_start_ms;
        let orig_end = sp.src_end_ms;
        let mut produced: Vec<PlannedSpan> = Vec::new();

        for (sil_s, sil_e) in silences {
            if sil_e <= cur_start || sil_s >= orig_end {
                continue;
            }
            let sil_dur = sil_e - sil_s;

            // 1. 前导死寂：紧贴片段开头，推进起点到声音真正开始前 80ms
            if sil_s <= cur_start + 80 {
                let new_start = sil_e.saturating_sub(EDGE_KEEP_MS).max(cur_start);
                if new_start > cur_start + 80 && orig_end > new_start + MIN_KEEP_SPAN_MS {
                    cur_start = new_start;
                    split_count += 1;
                }
                continue;
            }

            // 2. 尾随死寂：紧贴片段结尾，提前结束在收音后 80ms
            if sil_e + 80 >= orig_end {
                let trim_end = (sil_s + EDGE_KEEP_MS).min(orig_end);
                if trim_end > cur_start + MIN_KEEP_SPAN_MS && orig_end > trim_end + 80 {
                    let mut piece = sp.clone();
                    piece.src_start_ms = cur_start;
                    piece.src_end_ms = trim_end;
                    piece.fixed_end_frame = None;
                    if cur_start != sp.src_start_ms {
                        piece.fixed_start_frame = None;
                    }
                    piece.first_word_start_ms = piece.first_word_start_ms.clamp(cur_start, trim_end);
                    piece.last_word_end_ms = piece.last_word_end_ms.clamp(cur_start, trim_end);
                    produced.push(piece);
                    cur_start = orig_end;
                    split_count += 1;
                }
                continue;
            }

            // 3. 片段内部真实死寂：保留目标自然停顿平分给切口两侧，把中间死寂彻底剪掉
            let keep = rule.target_ms(sil_dur, PauseKind::Sentence);
            if sil_dur <= keep + 80 {
                continue;
            }
            let half = keep / 2;
            let left_end = (sil_s + half).min(sil_e);
            let right_start = sil_e.saturating_sub(keep - half).max(left_end);
            if left_end > cur_start + MIN_KEEP_SPAN_MS && orig_end > right_start + MIN_KEEP_SPAN_MS {
                let mut left_piece = sp.clone();
                left_piece.src_start_ms = cur_start;
                left_piece.src_end_ms = left_end;
                left_piece.fixed_end_frame = None;
                if cur_start != sp.src_start_ms {
                    left_piece.fixed_start_frame = None;
                }
                left_piece.first_word_start_ms = left_piece.first_word_start_ms.clamp(cur_start, left_end);
                left_piece.last_word_end_ms = left_end.saturating_sub(half).max(cur_start);
                left_piece.pause_after_ms = Some(keep);
                produced.push(left_piece);
                cur_start = right_start;
                split_count += 1;
            }
        }

        if orig_end > cur_start + MIN_KEEP_SPAN_MS {
            let mut tail = sp.clone();
            tail.src_start_ms = cur_start;
            if cur_start != sp.src_start_ms {
                tail.fixed_start_frame = None;
            }
            tail.src_end_ms = orig_end;
            tail.first_word_start_ms = tail.first_word_start_ms.clamp(cur_start, orig_end);
            tail.last_word_end_ms = tail.last_word_end_ms.clamp(cur_start, orig_end);
            produced.push(tail);
        }

        if produced.is_empty() {
            out.push(sp);
        } else {
            out.extend(produced);
        }
    }

    *spans = out;
    split_count
}

/// 最后按听感再量一遍：切点两侧从话音落下到下一句响起，超过目标的部分裁掉。
/// 前面的规划依据逐字稿时间，字尾余音、换气、杂音都会让实际停顿比目标长
fn tighten_audible_pauses(spans: &mut [PlannedSpan], sources: &SnapSources, spoken: &SpokenWords, rule: PauseRule, fps: f64) {
    const LOOK_MS: u64 = 3000;
    const MIN_SIDE_MS: u64 = 50;
    let ms = |f: i64| (f.max(0) as f64 / fps * 1000.0).round() as u64;
    for i in 1..spans.len() {
        let (left, right) = spans.split_at_mut(i);
        let (a, b) = (&mut left[i - 1], &mut right[0]);
        if a.passthrough || b.passthrough {
            continue;
        }
        let env = |id: &str| sources.get(id).and_then(|p| EnergyEnvelope::load(p));
        let (Some(env_a), Some(env_b)) = (env(&a.asset_id), env(&b.asset_id)) else {
            continue;
        };
        let ((a_start, a_end), (b_start, b_end)) = (a.frame_range(fps), b.frame_range(fps));
        let (end_ms, start_ms) = (ms(a_end), ms(b_start));
        // 整段都没有话音的不在这里处理，免得裁成空片段
        let tail = env_a.silence_before(end_ms, LOOK_MS);
        let head = env_b.silence_after(start_ms, LOOK_MS);
        if end_ms.saturating_sub(tail) <= ms(a_start) + 80 || start_ms + head + 80 >= ms(b_end) {
            continue;
        }
        let pause = tail + head;
        let target = a.pause_after_ms.map_or(rule.target_ms(pause, PauseKind::Sentence), |t| t.min(pause));
        if pause <= target + 40 {
            continue;
        }
        // 两侧按比例各留一点：字尾余音与下一句起音都不能贴着切
        let keep_tail = (target * 3 / 5).max(MIN_SIDE_MS).min(tail);
        let keep_head = target.saturating_sub(keep_tail).max(MIN_SIDE_MS).min(head);
        let keep_tail = target.saturating_sub(keep_head).max(keep_tail).min(tail);
        if keep_tail < tail {
            let cut = end_ms - tail + keep_tail;
            a.src_end_ms = spoken.within(&a.asset_id, cut, end_ms).map(|w| w.1.min(end_ms)).max().unwrap_or(cut).max(cut);
            a.fixed_end_frame = None;
        }
        if keep_head < head {
            let cut = start_ms + head - keep_head;
            b.src_start_ms = spoken.within(&b.asset_id, start_ms, cut).map(|w| w.0.max(start_ms)).min().unwrap_or(cut).min(cut);
            b.fixed_start_frame = None;
        }
    }
}

/// 源上相连的两个旧片段能否合成一段：带动画，或画面 / 音量不同的片段必须各自保留，否则后一段的效果会丢失
fn can_merge(a: &TimelineItem, b: &TimelineItem) -> bool {
    a.id == b.id
        || (a.transform.keyframes.is_empty()
            && b.transform.keyframes.is_empty()
            && a.transform == b.transform
            && a.filters == b.filters
            && a.volume == b.volume
            && a.preserve_pitch == b.preserve_pitch
            && a.audio_detached == b.audio_detached
            && (a.playback_rate - b.playback_rate).abs() < 0.001)
}

/// `[lo, hi)` 内有没有不属于任何台词的明显声音（没识别出来的话、笑声等）。
/// 去掉两头各一小段：前一个字的尾音、后一个字的起音常落在 ASR 时间之外。
fn has_unscripted_sound(snap: Option<&SnapSources>, asset_id: &str, lo: u64, hi: u64) -> bool {
    let (lo, hi) = (lo + 250, hi.saturating_sub(150));
    if hi <= lo {
        return false;
    }
    snap.and_then(|s| s.get(asset_id))
        .and_then(|p| EnergyEnvelope::load(p))
        .is_some_and(|env| env.loud_ms(lo, hi) >= 300)
}

/// 成片里相邻两个字之间，有没有不属于任何台词的明显声音
fn sound_between(snap: &SnapSources, prev: &ScriptWord, next: &ScriptWord, fps: f64) -> bool {
    if prev.template_item.id == next.template_item.id {
        return has_unscripted_sound(Some(snap), &prev.asset_id, prev.end_ms, next.start_ms);
    }
    // 中间还夹着没有台词的片段：压缩停顿时只有带声音的才会留下
    if next.template_item.start_frame > prev.template_item.start_frame + prev.template_item.duration_in_frames {
        return true;
    }
    let (tail_end, head_start) = (clip_source_ms(&prev.template_item, fps).1, clip_source_ms(&next.template_item, fps).0);
    has_unscripted_sound(Some(snap), &prev.asset_id, prev.end_ms, tail_end)
        || has_unscripted_sound(Some(snap), &next.asset_id, head_start, next.start_ms)
}

/// 根据保留词列表与目标最大停顿限制，将连续词合并为平滑的源素材时间区间并写入时间轴 + 同步 C1 字幕
fn commit_word_sequence_to_timeline(
    tl: &mut Timeline,
    store: &ProjectStore,
    track_id: &str,
    played: &[&ScriptWord], // 重剪前按播放顺序能听到的全部字
    kept_units: &[(ScriptWord, Option<u64>)], // (word, 可选紧随其前的最大保留停顿 ms)
    cut_pad_ms: u64,
    sync_captions: bool,
    ripple_linked: bool,
    snap: Option<&SnapSources>,
    internal_silence_rule: Option<PauseRule>,
) -> Result<(usize, f64, usize), String> {
    if kept_units.is_empty() {
        return Err("计算后的保留口播为空，已拒绝清空整条轨道".to_string());
    }

    let fps = tl.fps.max(1) as f64;
    let mut spans: Vec<PlannedSpan> = Vec::new();
    let played_at: HashMap<(&str, u64), usize> =
        played.iter().enumerate().map(|(i, w)| ((w.template_item.id.as_str(), w.start_ms), i)).collect();
    let kept_at: Vec<Option<usize>> = kept_units
        .iter()
        .map(|(w, _)| played_at.get(&(w.template_item.id.as_str(), w.start_ms)).copied())
        .collect();
    let mut wordless = wordless_clips(tl, track_id, played, &kept_at, snap, internal_silence_rule);
    let take_wordless = |wordless: &mut HashMap<usize, Vec<TimelineItem>>, slot: usize| -> Vec<PlannedSpan> {
        wordless.remove(&slot).unwrap_or_default().iter().map(|i| PlannedSpan::passthrough(i, fps)).collect()
    };
    // 某个字之后 / 之前，在旧时间轴上直到相邻字或片段边缘为止能听到的位置；bool = 到的是片段边缘
    let heard_until = |i: usize| -> (u64, bool) {
        let w = played[i];
        match played.get(i + 1).filter(|n| n.template_item.id == w.template_item.id) {
            Some(n) => (n.start_ms.max(w.end_ms), false),
            None => (clip_source_ms(&w.template_item, fps).1.max(w.end_ms), true),
        }
    };
    let heard_from = |i: usize| -> (u64, bool) {
        let w = played[i];
        match i.checked_sub(1).map(|k| played[k]).filter(|n| n.template_item.id == w.template_item.id) {
            Some(n) => (n.end_ms.min(w.start_ms), false),
            None => (clip_source_ms(&w.template_item, fps).0.min(w.start_ms), true),
        }
    };
    // 片头片尾：没有压缩停顿、或停顿本就在 `max:` 上限之内时，保持原样
    let keeps_edge = |ms: u64| match internal_silence_rule {
        None => true,
        Some(PauseRule::Cap(cap)) => ms <= cap,
        Some(PauseRule::Tiered { .. }) => false,
    };
    let kept_set: HashSet<usize> = kept_at.iter().flatten().copied().collect();
    spans.extend(take_wordless(&mut wordless, 0));

    // 源上全部 ASR 字（含已删除的）：切口余量 / 压缩停顿都不得伸进相邻的字，避免把删掉的口癖带回来
    let mut bounds_cache: HashMap<String, Option<WordBounds>> = HashMap::new();

    for (idx, (w, max_pause_before_ms)) in kept_units.iter().enumerate() {
        let bounds = bounds_cache.entry(w.asset_id.clone()).or_insert_with(|| {
            load_transcript_words(store, &w.asset_id).map(|resp| {
                WordBounds::new(
                    flatten_response_words(&resp)
                        .iter()
                        .map(|tw| (tw.start_ms, tw.end_ms))
                        .collect(),
                )
            })
        });
        let floor_ms = bounds.as_ref().and_then(|b| b.prev_word_end(w.start_ms)).unwrap_or(0);
        let ceil_ms = bounds
            .as_ref()
            .and_then(|b| b.next_word_start(w.end_ms))
            .unwrap_or(u64::MAX);
        let mut s_ms = w.start_ms.saturating_sub(cut_pad_ms).max(floor_ms.min(w.start_ms));
        let e_ms = (w.end_ms + cut_pad_ms).min(ceil_ms.max(w.end_ms));

        if idx == 0 {
            let mut sp = PlannedSpan::for_word(w, s_ms, e_ms, idx);
            // 片头：第一个字没被删就保留它前面原有的内容；压缩停顿时只在有声音时保留
            if let Some(i) = kept_at[0] {
                let (from, at_edge) = heard_from(i);
                let sound = has_unscripted_sound(snap, &w.asset_id, from, w.start_ms);
                if at_edge && (sound || (i == 0 && keeps_edge(w.start_ms - from))) {
                    sp.src_start_ms = from;
                    sp.fixed_start_frame = Some(w.template_item.src_in_frame);
                }
            }
            spans.push(sp);
            continue;
        }

        let prev = &kept_units[idx - 1].0;
        let inserted = take_wordless(&mut wordless, idx);
        if let (Some(ip), Some(iw)) = (kept_at[idx - 1], kept_at[idx]) {
            let last = spans.last_mut().expect("前一个字已写入");
            let (until, until_edge) = heard_until(ip);
            let (from, from_edge) = heard_from(iw);
            let same_clip = prev.template_item.id == w.template_item.id;
            let untouched = iw == ip + 1;
            let tail = until - prev.end_ms;
            // 同一片段内相邻两字之间只有一段停顿，全部算在前一侧
            let head = if untouched && same_clip { 0 } else { w.start_ms - from };
            let tail_sound = has_unscripted_sound(snap, &prev.asset_id, prev.end_ms, until);
            let head_sound = head > 0 && has_unscripted_sound(snap, &w.asset_id, from, w.start_ms);
            let gap = tail + head;
            let kind = pause_kind(&prev.text, false);

            // 两字之间没有删过东西：原来怎么播还怎么播，除非明确要求压缩这处停顿
            if untouched {
                let cap = max_pause_before_ms.or_else(|| internal_silence_rule.map(|r| r.target_ms(gap, PauseKind::Sentence)));
                let keep_sound = internal_silence_rule.is_some() && (tail_sound || head_sound);
                let cap = cap.filter(|c| gap > c + 40 && !keep_sound);
                let contiguous = same_clip
                    || (inserted.is_empty()
                        && prev.asset_id == w.asset_id
                        && src_out_frame(&prev.template_item) == w.template_item.src_in_frame);
                let mergeable = same_clip
                    || (can_merge(&last.template, &w.template_item)
                        && !tl.transitions.iter().any(|t| {
                            t.outgoing_item_id == prev.template_item.id && t.incoming_item_id == w.template_item.id
                        }));
                match cap {
                    None if contiguous && mergeable => {
                        last.src_end_ms = last.src_end_ms.max(e_ms);
                        last.last_word_end_ms = last.last_word_end_ms.max(w.end_ms);
                        continue;
                    }
                    None => {
                        last.src_end_ms = until;
                        last.fixed_end_frame = Some(src_out_frame(&prev.template_item));
                        let mut sp = PlannedSpan::for_word(w, from, e_ms, idx);
                        sp.fixed_start_frame = Some(w.template_item.src_in_frame);
                        spans.extend(inserted);
                        spans.push(sp);
                        continue;
                    }
                    Some(cap) if !contiguous => {
                        // 停顿横跨一个旧切点：两侧各留一半，某侧不够时由另一侧补
                        let after = tail.min(cap - head.min(cap / 2));
                        let before = head.min(cap - after);
                        last.src_end_ms = prev.end_ms + after;
                        spans.extend(inserted);
                        spans.push(PlannedSpan::for_word(w, w.start_ms - before, e_ms, idx));
                        continue;
                    }
                    // 源上连续的停顿：走下面按真实发音边界压缩的逻辑
                    Some(_) => {}
                }
            } else {
                // 中间删了字（或调了顺序）：被删内容两侧的停顿只留较长的一侧，免得两段停顿叠在一起。
                // 停顿可能横跨旧切点：另一半在被删字所在的片段里，要一起算
                let beyond_tail = (ip + 1 < played.len() && until_edge && !kept_set.contains(&(ip + 1))).then(|| {
                    let x = played[ip + 1];
                    (x, heard_from(ip + 1).0, x.start_ms)
                });
                let beyond_head = (iw > 0 && from_edge && !kept_set.contains(&(iw - 1))).then(|| {
                    let y = played[iw - 1];
                    (y, y.end_ms, heard_until(iw - 1).0)
                });
                // 调换顺序时，前一个字还在：这段停顿跟着前一个字走，不重复算
                let head = if !from_edge && kept_set.contains(&(iw - 1)) { 0 } else { head };
                let head_sound = head > 0 && head_sound;
                let len = |b: &Option<(&ScriptWord, u64, u64)>| b.as_ref().map_or(0, |(_, lo, hi)| hi - lo);
                let sound = |b: &Option<(&ScriptWord, u64, u64)>| {
                    b.as_ref().is_some_and(|(x, lo, hi)| has_unscripted_sound(snap, &x.asset_id, *lo, *hi))
                };
                let (tail_all, head_all) = (tail + len(&beyond_tail), head + len(&beyond_head));
                let (tail_sound, head_sound) = (tail_sound || sound(&beyond_tail), head_sound || sound(&beyond_head));
                let longer = tail_all.max(head_all);
                let budget = match (internal_silence_rule, max_pause_before_ms) {
                    (Some(rule), _) => rule.target_ms(longer, kind),
                    (None, Some(cap)) => longer.min(*cap),
                    (None, None) => longer,
                };
                let keep_tail = if tail_sound { tail_all } else if tail_all >= head_all { budget } else { cut_pad_ms.min(tail) };
                let keep_head = if head_sound { head_all } else if tail_all < head_all { budget } else { cut_pad_ms.min(head) };
                let settle = |asset: &str, from: u64, to: u64| -> u64 {
                    // 被删的字尾音常比 ASR 时间长：等它真正收住再接上
                    snap.and_then(|s| s.get(asset))
                        .and_then(|p| EnergyEnvelope::load(p))
                        .map_or(from + ((to - from) / 3).min(150), |e| e.snap_end(from, to))
                        .min(to)
                };
                let slice = |x: &ScriptWord, start_ms: u64, end_ms: u64| {
                    let mut sp = PlannedSpan::for_word(x, start_ms, end_ms, idx);
                    sp.first_word_start_ms = start_ms;
                    sp.last_word_end_ms = end_ms;
                    let frame = |ms: u64| (ms as f64 / 1000.0 * fps).round() as i64;
                    sp.fixed_start_frame = Some(frame(start_ms));
                    sp.fixed_end_frame = Some(frame(end_ms));
                    sp
                };

                // 前一侧
                let near = keep_tail.min(tail);
                if near == tail && until_edge {
                    last.src_end_ms = until;
                    last.fixed_end_frame = Some(src_out_frame(&prev.template_item));
                } else {
                    // 被删的字可能比 ASR 时间早一点起音，留全时稍微提前收口
                    let guard = if near == tail { (tail / 4).min(40) } else { 0 };
                    last.src_end_ms = prev.end_ms + near - guard;
                }
                spans.extend(inserted);
                if let Some((x, lo, hi)) = beyond_tail {
                    let end = (lo + keep_tail - near).min(hi.saturating_sub(((hi - lo) / 4).min(40)));
                    if end >= lo + 80 {
                        spans.push(slice(x, lo, end));
                    }
                }
                // 后一侧
                let near = keep_head.min(head);
                if let Some((y, lo, hi)) = beyond_head {
                    let start = (hi - (keep_head - near)).max(settle(&y.asset_id, lo, hi));
                    if hi >= start + 80 {
                        spans.push(slice(y, start, hi));
                    }
                }
                let mut sp = PlannedSpan::for_word(w, w.start_ms - near, e_ms, idx);
                if near == head && from_edge {
                    sp.fixed_start_frame = Some(w.template_item.src_in_frame);
                } else if !from_edge && head > 0 {
                    sp.src_start_ms = sp.src_start_ms.max(settle(&w.asset_id, from, w.start_ms));
                }
                spans.push(sp);
                continue;
            }
        } else if let Some(last) = spans.last_mut() {
            // 恢复被剪掉的字：两侧保留的字沿用原来能听到的停顿
            if let Some(ip) = kept_at[idx - 1] {
                last.src_end_ms = last.src_end_ms.max(heard_until(ip).0);
            }
            if let Some(iw) = kept_at[idx] {
                s_ms = s_ms.min(heard_from(iw).0);
            }
        }

        let has_inserted = !inserted.is_empty();
        spans.extend(inserted);
        if let Some(last) = spans.last_mut().filter(|_| !has_inserted) {
            let same_asset = last.asset_id == w.asset_id;
            let mergeable = can_merge(&last.template, &w.template_item)
                && !tl.transitions.iter().any(|t| {
                    t.outgoing_item_id == last.template.id && t.incoming_item_id == w.template_item.id
                });

            // 源上两字之间夹着别的字（即被删掉的字）时绝不能合并，否则删掉的短词会被整段带回成片
            let consecutive_in_source = bounds
                .as_ref()
                .and_then(|b| b.next_word_start(last.last_word_end_ms))
                .is_none_or(|next| next >= w.start_ms);

            if same_asset
                && consecutive_in_source
                && w.start_ms >= last.src_end_ms.saturating_sub(cut_pad_ms * 2)
            {
                let raw_gap_ms = w.start_ms.saturating_sub(last.last_word_end_ms);
                let should_compress = max_pause_before_ms
                    .map(|cap| raw_gap_ms > cap + 40)
                    .unwrap_or(false);

                if !should_compress && s_ms <= last.src_end_ms + 220 {
                    if !mergeable {
                        // 声音照常连续，切点留在原来的位置（在两字之间）
                        let cut_ms = (w.template_item.src_in_frame.max(0) as f64 / tl.fps.max(1) as f64 * 1000.0).round() as u64;
                        let cut_ms = cut_ms.clamp(last.last_word_end_ms.min(w.start_ms), w.start_ms);
                        last.src_end_ms = cut_ms.max(last.src_start_ms + 40);
                        let start_ms = last.src_end_ms;
                        spans.push(PlannedSpan::for_word(w, start_ms, e_ms, idx));
                        continue;
                    }
                    // 源时间自然连续且无需压停顿：直接合并为一段，避免不必要切分
                    last.src_end_ms = last.src_end_ms.max(e_ms);
                    last.last_word_end_ms = last.last_word_end_ms.max(w.end_ms);
                    continue;
                }

                if should_compress {
                    // 压缩停顿：保留 cap 毫秒的自然静默，平分给切点两侧（从原静音借取，绝不切半字）
                    let cap = max_pause_before_ms.unwrap_or(0);
                    let half = cap / 2;
                    let orig_last_word_end = last.last_word_end_ms;
                    let last_ceil = bounds
                        .as_ref()
                        .and_then(|b| b.next_word_start(orig_last_word_end))
                        .unwrap_or(w.start_ms)
                        .max(orig_last_word_end);
                    last.src_end_ms = (orig_last_word_end + half).min(w.start_ms).min(last_ceil);
                    last.pause_after_ms = Some(cap);
                    s_ms = w
                        .start_ms
                        .saturating_sub(cap - half)
                        .max(last.src_end_ms)
                        .max(floor_ms.min(w.start_ms));
                    if mergeable && s_ms <= last.src_end_ms + 20 {
                        last.src_end_ms = last.src_end_ms.max(e_ms);
                        last.last_word_end_ms = last.last_word_end_ms.max(w.end_ms);
                        last.pause_after_ms = None;
                        continue;
                    }
                }
            }
        }

        spans.push(PlannedSpan::for_word(w, s_ms, e_ms, idx));
    }

    // 片尾：同片头
    if let (Some((w, _)), Some(Some(i)), Some(last)) = (kept_units.last(), kept_at.last(), spans.last_mut()) {
        let (until, at_edge) = heard_until(*i);
        let sound = has_unscripted_sound(snap, &w.asset_id, w.end_ms, until);
        if at_edge && (sound || (i + 1 == played.len() && keeps_edge(until - w.end_ms))) {
            last.src_end_ms = until;
            last.fixed_end_frame = Some(src_out_frame(&w.template_item));
        }
    }
    spans.extend(take_wordless(&mut wordless, kept_units.len()));

    write_spans_to_timeline(
        tl,
        store,
        track_id,
        spans,
        sync_captions,
        ripple_linked,
        snap,
        internal_silence_rule,
    )
}

/// 口播轨上没有台词的片段 → 应插在第几个保留字之前（`kept_at.len()` = 最后）。
/// 跟着旧时间轴上它前面最近的、仍保留的字；压缩停顿时，整段都是静音的口播素材按停顿处理，不再保留。
fn wordless_clips(
    tl: &Timeline,
    track_id: &str,
    played: &[&ScriptWord],
    kept_at: &[Option<usize>],
    snap: Option<&SnapSources>,
    rule: Option<PauseRule>,
) -> HashMap<usize, Vec<TimelineItem>> {
    let fps = tl.fps.max(1) as f64;
    let spoken: HashSet<&str> = played.iter().map(|w| w.template_item.id.as_str()).collect();
    let talking_assets: HashSet<&str> = played.iter().map(|w| w.asset_id.as_str()).collect();
    let mut clips: Vec<&TimelineItem> = tl
        .items
        .iter()
        .filter(|i| (is_speech_clip(i, track_id) && !spoken.contains(i.id.as_str())) || is_still_clip(i, track_id))
        .collect();
    clips.sort_by_key(|i| i.start_frame);

    let mut out: HashMap<usize, Vec<TimelineItem>> = HashMap::new();
    for clip in clips {
        let asset = clip.source_asset_id.as_deref().unwrap_or_default();
        if let Some(rule) = rule.filter(|_| is_speech_clip(clip, track_id) && talking_assets.contains(asset)) {
            let (lo, hi) = clip_source_ms(clip, fps);
            let dur = hi - lo;
            if rule.target_ms(dur, PauseKind::Sentence) + 80 < dur && !has_unscripted_sound(snap, asset, lo, hi) {
                continue;
            }
        }
        let before = played.iter().take_while(|w| w.template_item.start_frame < clip.start_frame).count();
        // 口播素材里没有台词的一小段（杂音、起头失败的声音）：前后的话都删了，它也跟着删
        let kept_word = |i: Option<usize>| i.is_some_and(|i| kept_at.contains(&Some(i)));
        if is_speech_clip(clip, track_id)
            && talking_assets.contains(asset)
            && !kept_word(before.checked_sub(1))
            && !kept_word(Some(before))
        {
            continue;
        }
        let slot = kept_at
            .iter()
            .enumerate()
            .filter_map(|(k, at)| at.filter(|at| *at < before).map(|at| (at, k + 1)))
            .max()
            .map_or(0, |(_, slot)| slot);
        out.entry(slot).or_default().push(clip.clone());
    }
    out
}

/// 把规划好的源区间写回口播轨（吸附切点 → 真实波形内部长静音切除 → 帧对齐 → 替换口播轨 → 联动其他轨道 → 重建字幕）
fn write_spans_to_timeline(
    tl: &mut Timeline,
    store: &ProjectStore,
    track_id: &str,
    mut spans: Vec<PlannedSpan>,
    sync_captions: bool,
    ripple_linked: bool,
    snap: Option<&SnapSources>,
    internal_silence_rule: Option<PauseRule>,
) -> Result<(usize, f64, usize), String> {
    let fps = tl.fps.max(1) as f64;
    // 改写前的快照：重建关联音频时恢复保留下来的切点上的 J/L 错位
    let before = tl.clone();
    if let Some(sources) = snap {
        snap_planned_spans(&mut spans, store, sources);
        if let Some(rule) = internal_silence_rule {
            let spoken = SpokenWords::load(store, spans.iter().filter(|s| !s.passthrough).map(|s| s.asset_id.as_str()));
            split_spans_on_real_silences(&mut spans, sources, &spoken, rule);
            tighten_audible_pauses(&mut spans, sources, &spoken, rule, fps);
        }
        settle_planned_cuts(&mut spans, store, sources, fps, true);
    } else {
        dedupe_adjacent_overlap(&mut spans);
    }

    let carried: HashSet<String> = spans.iter().filter(|s| s.passthrough).map(|s| s.template.id.clone()).collect();
    let replaced = |i: &TimelineItem| is_speech_clip(i, track_id) || carried.contains(&i.id);

    // 保留该轨道原有的最早起始帧（通常为 0）
    let track_origin = tl
        .items
        .iter()
        .filter(|i| replaced(i))
        .map(|i| i.start_frame)
        .min()
        .unwrap_or(0);

    // 旧口播片段快照：用于把每个新片段反查回旧时间轴位置，驱动其他轨道联动
    let old_speech_clips: Vec<TimelineItem> = tl
        .items
        .iter()
        .filter(|i| replaced(i))
        .cloned()
        .collect();
    let old_span_end = old_speech_clips
        .iter()
        .map(|i| i.start_frame + i.duration_in_frames)
        .max()
        .unwrap_or(track_origin);
    let mut ripple_segs: Vec<RippleSeg> = Vec::with_capacity(spans.len());

    let mut cursor_frame = track_origin;
    let mut prev_src_frames: Option<(String, i64, i64)> = None;
    let mut new_clips: Vec<TimelineItem> = Vec::with_capacity(spans.len());
    let mut mapping_by_asset = CaptionMapping::new();
    // 新片段 → 取自哪个旧片段，用于恢复转场
    let mut origin: HashMap<String, String> = HashMap::with_capacity(spans.len());

    for (idx, sp) in spans.iter().enumerate() {
        if sp.passthrough {
            let mut clip = sp.template.clone();
            clip.start_frame = cursor_frame;
            ripple_segs.push(RippleSeg::for_piece(&sp.template, 0, &clip));
            cursor_frame += clip.duration_in_frames;
            origin.insert(clip.id.clone(), clip.id.clone());
            new_clips.push(clip);
            prev_src_frames = None;
            continue;
        }
        // 帧对齐：开头向下、结尾向上取整，绝不因帧网格切进发音；
        // 与上一段在源上首尾相接时共用同一帧边界，避免重复播放一帧
        let (mut src_in_frame, src_end_frame) = sp.frame_range(fps);
        let mut src_frames = src_end_frame - src_in_frame;
        if let Some((prev_asset, prev_start_f, prev_end_f)) = prev_src_frames.as_ref() {
            if *prev_asset == sp.asset_id && src_in_frame < *prev_end_f && src_in_frame >= *prev_start_f {
                let end_f = src_in_frame + src_frames;
                src_in_frame = *prev_end_f;
                src_frames = (end_f - src_in_frame).max(1);
            }
        }
        prev_src_frames = Some((sp.asset_id.clone(), src_in_frame, src_in_frame + src_frames));

        // 时长按倍速 / 变速曲线换算，关键帧动画跟随各自的内容
        let (mut clip, local_start) = clip_ops::slice_source(&sp.template, src_in_frame, src_frames);
        clip.id = format!("clip_{}", uuid::Uuid::new_v4().simple());
        clip.track_id = track_id.to_string();
        clip.start_frame = cursor_frame;
        clip.fade_in_frames = if idx == 0 { sp.template.fade_in_frames } else { 0 };
        clip.fade_out_frames = if idx + 1 == spans.len() {
            sp.template.fade_out_frames
        } else {
            0
        };
        clip.label = Some(format!("{} #{}", sp.label.split(" #").next().unwrap_or("口播"), idx + 1));

        mapping_by_asset.entry(sp.asset_id.clone()).or_default().push(CaptionSeg::from_clip(&clip, fps));
        ripple_segs.push(RippleSeg::for_piece(&sp.template, local_start, &clip));

        cursor_frame += clip.duration_in_frames;
        origin.insert(clip.id.clone(), sp.template.id.clone());
        new_clips.push(clip);
    }

    // 替换目标轨道上的所有未禁用音视频片段
    tl.items.retain(|i| !replaced(i));
    let first_id = new_clips.first().map(|c| c.id.clone());
    tl.items.extend(new_clips.iter().cloned());
    tl.selected_id = first_id.clone();
    tl.selected_ids = first_id.into_iter().collect();

    let ripple_map = RippleMap::new(ripple_segs, (track_origin, old_span_end), cursor_frame);
    let new_ids: std::collections::HashSet<String> = new_clips.iter().map(|c| c.id.clone()).collect();
    if sync_captions {
        let mut old_layout = CaptionMapping::new();
        for c in &old_speech_clips {
            if let Some(aid) = &c.source_asset_id {
                old_layout.entry(aid.clone()).or_default().push(CaptionSeg::from_clip(c, fps));
            }
        }
        let auto = AutoCaptions::load(store, &old_layout, fps);
        clear_captions_in_span(tl, &ripple_map, |i| auto.is_auto(i));
    }
    if ripple_linked {
        ripple_linked_items(tl, &ripple_map, |i| {
            !new_ids.contains(&i.id)
                && i.track_id != track_id
                && !(sync_captions && is_caption_item(i))
        });
    }
    // 已分离原声的视频：按新的口播片段重建对齐的音频，保证声画同步
    tl.rebuild_linked_audio(track_id, Some(&before));
    carry_transitions(tl, &origin);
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
    mapping_by_asset: &CaptionMapping,
) -> usize {
    let fps = tl.fps.max(1) as f64;
    // 仍留在字幕轨上的字幕（人工校对 / 手动添加 / 范围外）占用的时间段：不再生成，避免重叠
    let mut taken: Vec<(i64, i64)> =
        tl.items.iter().filter(|i| is_caption_item(i)).map(|i| (i.start_frame, i.start_frame + i.duration_in_frames)).collect();
    taken.sort_unstable();
    struct Placed<'a> {
        start: i64,
        end: i64,
        /// 所在片段在新时间轴上的起点（唯一），以及该片段的结束帧
        span: i64,
        span_end: i64,
        src_start_ms: u64,
        src_end_ms: u64,
        text: String,
        asset: &'a String,
    }
    let mut mapped: Vec<Placed> = Vec::new();
    // 按素材 ID 排序遍历，保证结果与 HashMap 迭代顺序无关
    let mut assets: Vec<&String> = mapping_by_asset.keys().collect();
    assets.sort();

    for aid in assets {
        let segs = &mapping_by_asset[aid];
        let Some(resp) = load_transcript_words(store, aid) else {
            continue;
        };
        let words = flatten_response_words(&resp);
        let ranges: Vec<Option<(u64, u64)>> = segs.iter().map(|seg| Some((seg.start_ms, seg.end_ms))).collect();
        let heard = heard_words(&ranges, &words, fps);
        for (seg_idx, seg) in segs.iter().enumerate() {
            let span_end = seg.frame_at(seg.end_ms, fps);
            for h in heard_in(&heard, seg_idx) {
                let w = &words[h.word];
                let (s, e) = (h.start_ms, h.end_ms);
                let e = e.max(s + 30);
                let f_s = seg.frame_at(s, fps);
                let f_e = seg.frame_at(e, fps).max(f_s + 1);
                let mid = (f_s + f_e) / 2;
                if taken.iter().any(|(a, b)| mid >= *a && mid < *b) {
                    continue;
                }
                mapped.push(Placed {
                    start: f_s,
                    end: f_e,
                    span: seg.dst_frame,
                    span_end,
                    src_start_ms: w.start_ms,
                    src_end_ms: w.end_ms,
                    text: w.text.clone(),
                    asset: aid,
                });
            }
        }
    }

    if mapped.is_empty() {
        return 0;
    }
    mapped.sort_by_key(|w| (w.start, w.span, w.end));

    // 标点跟着前面的字走，不占时间；前面没有字可跟的直接去掉
    let gap_break_frames = (0.45 * fps).round() as i64;
    let mut words: Vec<Placed> = Vec::with_capacity(mapped.len());
    for mut w in mapped {
        let (punct, rest) = split_leading_punct(&w.text);
        if !punct.is_empty() {
            if let Some(prev) = words.last_mut().filter(|p| p.asset == w.asset && w.start - p.end < gap_break_frames) {
                if split_leading_punct(&prev.text.chars().last().map(String::from).unwrap_or_default()).0.is_empty() {
                    prev.text = format!("{}{punct}", prev.text.trim_end());
                }
            }
        }
        if rest.trim().is_empty() {
            continue;
        }
        w.text = rest.to_string();
        words.push(w);
    }

    // 必须分开的地方：换素材、停顿 >= 0.45s、中间隔着人工字幕、切点两侧在源里不相邻（内容已经跳走）
    let mut runs: Vec<Vec<Placed>> = Vec::new();
    for w in words {
        let joins = runs.last().and_then(|r| r.last()).is_some_and(|p| {
            let same_flow = p.span == w.span
                || (w.src_start_ms + 5 >= p.src_end_ms && w.src_start_ms - p.src_end_ms.min(w.src_start_ms) <= 1500);
            let around_kept = taken.iter().any(|(a, _)| *a >= p.start && *a < w.end);
            p.asset == w.asset && same_flow && !around_kept && w.start - p.end < gap_break_frames
        });
        if joins {
            runs.last_mut().unwrap().push(w);
        } else {
            runs.push(vec![w]);
        }
    }

    struct Cue<'a> {
        start: i64,
        end: i64,
        limit: i64,
        text: String,
        asset: &'a String,
    }
    let mut cues: Vec<Cue> = Vec::new();
    for run in &runs {
        let tokens: Vec<CaptionToken> = run
            .iter()
            .enumerate()
            .map(|(k, w)| CaptionToken {
                text: w.text.clone(),
                start_frame: w.start,
                end_frame: w.end,
                cut_before: k > 0 && run[k - 1].span != w.span,
            })
            .collect();
        for r in plan_lines(&tokens, fps) {
            let line = &run[r];
            let toks: Vec<&str> = line.iter().map(|w| w.text.as_str()).collect();
            let text = join_words(&toks);
            if !text.trim().is_empty() {
                let last = line.last().unwrap();
                cues.push(Cue { start: line[0].start, end: last.end, limit: last.span_end.max(last.end), text, asset: line[0].asset });
            }
        }
    }

    let min_show = (MIN_SHOW_SEC * fps).round() as i64;
    let mut prev_end = i64::MIN;
    let mut count = 0_usize;
    for k in 0..cues.len() {
        let next_start = cues.get(k + 1).map_or(i64::MAX, |c| c.start);
        let cue = &cues[k];
        // 太短的补足显示时长，但不超出所在片段，也不碰到下一条
        let mut start_f = cue.start.max(prev_end);
        let mut end_f = cue.end.max((start_f + min_show).min(cue.limit)).min(next_start);
        // 首尾的词只有少半落在保留字幕里时，边缘让给保留的字幕
        for (a, b) in &taken {
            if *a <= start_f && *b > start_f && *b < end_f {
                start_f = *b;
            } else if *a > start_f && *a < end_f {
                end_f = *a;
            }
        }
        let end_f = end_f.max(start_f + 1);
        prev_end = end_f;
        tl.items.push(TimelineItem {
            id: format!("clip_{}", uuid::Uuid::new_v4().simple()),
            kind: ClipKind::Text,
            track_id: "C1".into(),
            start_frame: start_f,
            duration_in_frames: end_f - start_f,
            src_in_frame: 0,
            playback_rate: 1.0,
            source_asset_id: None,
            text: Some(cue.text.clone()),
            transform: ClipTransform::default(),
            filters: ClipFilters::default(),
            volume: 1.0,
            fade_in_frames: 0,
            fade_out_frames: 0,
            disabled: false,
            label: Some(cue.text.chars().take(18).collect()),
            link_group: None,
            audio_detached: false,
            preserve_pitch: true,
            reversed_from: None,
            caption_source: Some(CaptionSource { asset_id: cue.asset.clone(), text: cue.text.clone() }),
        });
        count += 1;
    }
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
    snap_to_silence: bool,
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
        // 在副本上真剪一遍：时长要算上保留的停顿和切点吸附，光加台词时长会差很多
        let applied = apply_timeline_script(
            &mut doc.clone(), store, timeline_md, requested_track, false, sync_captions, cut_pad_ms, ripple_linked, snap_to_silence,
        )?;
        return Ok(json!({
            "preview": true,
            "valid": true,
            "estimatedNewDurationSec": applied["newDurationSec"],
            "trackId": canon.track_id,
            "originalDurationSec": canon.total_duration_sec,
            "keptWordCount": kept_units.len(),
            "deletedWordCount": deleted_word_count,
            "removedSegments": removed_segments,
            "adjustedSilenceCount": adjusted_silence_count,
        }));
    }

    let snap_sources = snap_to_silence.then(|| snap_sources_for(doc));
    let tl = doc
        .timelines
        .iter_mut()
        .find(|t| t.id == active_id)
        .ok_or_else(|| "未找到活跃时间轴".to_string())?;

    let (new_clip_count, new_duration_sec, synced_captions) = commit_word_sequence_to_timeline(
        tl,
        store,
        &canon.track_id,
        &canon.played(),
        &kept_units,
        cut_pad_ms,
        sync_captions,
        ripple_linked,
        snap_sources.as_ref(),
        None,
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

fn parse_single_sn(raw: &str, max_sn: usize) -> Result<usize, String> {
    let cleaned = raw
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim();
    let num = cleaned
        .strip_prefix('s')
        .or_else(|| cleaned.strip_prefix('S'))
        .unwrap_or(cleaned);
    let sn: usize = num
        .parse()
        .map_err(|_| format!("无效的段落编号: {raw}"))?;
    if sn == 0 || sn > max_sn {
        return Err(format!("段落编号 s{sn} 超出当前范围（1..={max_sn}）"));
    }
    Ok(sn)
}

/// 解析段落编号 / 区间列表，如 `["s88..s92", "s12..s28", "s45-s50", "s72"]`
pub(crate) fn parse_segment_spec_list(specs: &[String], max_sn: usize) -> Result<Vec<usize>, String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in specs {
        let s = raw.trim();
        if s.is_empty() {
            continue;
        }
        let range_pair = s
            .split_once("..")
            .or_else(|| s.split_once('-'))
            .or_else(|| s.split_once('~'))
            .or_else(|| s.split_once('～'));
        if let Some((a, b)) = range_pair {
            let start = parse_single_sn(a, max_sn)?;
            let end = parse_single_sn(b, max_sn)?;
            if start <= end {
                for sn in start..=end {
                    if seen.insert(sn) {
                        out.push(sn);
                    }
                }
            } else {
                for sn in (end..=start).rev() {
                    if seen.insert(sn) {
                        out.push(sn);
                    }
                }
            }
        } else {
            let sn = parse_single_sn(s, max_sn)?;
            if seen.insert(sn) {
                out.push(sn);
            }
        }
    }
    Ok(out)
}

/// 轻量段落级内容大剪：按 `keepSegments`（支持大段保留 + 重组/金句前置）和/或 `dropSegments`（批量砍废话）
/// 直接重建时间轴，无需大模型全文抄写回传 `timelineMd`。
#[allow(clippy::too_many_arguments)]
pub fn apply_segment_plan(
    doc: &mut ProjectDoc,
    store: &ProjectStore,
    requested_track: Option<&str>,
    expected_stamp: Option<&str>,
    keep_segments: Option<&[String]>,
    drop_segments: Option<&[String]>,
    preview: bool,
    sync_captions: bool,
    cut_pad_ms: u64,
    ripple_linked: bool,
    snap_to_silence: bool,
) -> Result<Value, String> {
    let active_id = doc.active_timeline_id.clone();
    let canon = {
        let tl_ref = doc
            .timelines
            .iter()
            .find(|t| t.id == active_id)
            .ok_or_else(|| "未找到活跃时间轴".to_string())?;
        build_timeline_script(doc, tl_ref, store, requested_track, false)?
    };
    if let Some(st) = expected_stamp.map(str::trim).filter(|s| !s.is_empty()) {
        if st != canon.stamp {
            return Err(format!(
                "时间轴已发生变化（期望 stamp={st}，当前={}），请先重新调用 read_script 获取最新段落编号。",
                canon.stamp
            ));
        }
    }

    let max_sn = canon.rows.len();
    if max_sn == 0 {
        return Err("当前轨道没有可剪辑的脚本段落".to_string());
    }

    let mut ordered_sns: Vec<usize> = if let Some(keeps) = keep_segments {
        parse_segment_spec_list(keeps, max_sn)?
    } else {
        (1..=max_sn).collect()
    };

    if let Some(drops) = drop_segments {
        let drop_set: HashSet<usize> = parse_segment_spec_list(drops, max_sn)?.into_iter().collect();
        ordered_sns.retain(|sn| !drop_set.contains(sn));
    }

    if ordered_sns.is_empty() {
        return Err("删留方案执行后剩余段落为空，已拒绝清空整条轨道".to_string());
    }

    let row_by_sn: HashMap<usize, &ScriptSegRow> = canon.rows.iter().map(|r| (r.sn, r)).collect();
    let kept_set: HashSet<usize> = ordered_sns.iter().copied().collect();
    let removed_segments: Vec<usize> = (1..=max_sn).filter(|sn| !kept_set.contains(sn)).collect();

    let mut kept_units: Vec<(ScriptWord, Option<u64>)> = Vec::new();
    for sn in &ordered_sns {
        if let Some(row) = row_by_sn.get(sn) {
            for w in &row.words {
                kept_units.push((w.clone(), None));
            }
        }
    }

    if preview {
        // 在副本上真剪一遍：时长要算上保留的停顿和切点吸附，光加台词时长会差很多
        let applied = apply_segment_plan(
            &mut doc.clone(), store, requested_track, expected_stamp, keep_segments, drop_segments, false, sync_captions, cut_pad_ms,
            ripple_linked, snap_to_silence,
        )?;
        return Ok(json!({
            "preview": true,
            "mode": "segment_plan",
            "trackId": canon.track_id,
            "stamp": canon.stamp,
            "originalSegmentCount": max_sn,
            "keptSegmentCount": ordered_sns.len(),
            "removedSegmentCount": removed_segments.len(),
            "originalDurationSec": canon.total_duration_sec,
            "estimatedNewDurationSec": applied["newDurationSec"],
            "estimatedSavedSec": applied["savedSec"],
            "keptWordCount": kept_units.len(),
        }));
    }

    let snap_sources = snap_to_silence.then(|| snap_sources_for(doc));
    let tl = doc
        .timelines
        .iter_mut()
        .find(|t| t.id == active_id)
        .ok_or_else(|| "未找到活跃时间轴".to_string())?;

    let (new_clip_count, new_duration_sec, synced_captions) = commit_word_sequence_to_timeline(
        tl,
        store,
        &canon.track_id,
        &canon.played(),
        &kept_units,
        cut_pad_ms,
        sync_captions,
        ripple_linked,
        snap_sources.as_ref(),
        None,
    )?;

    Ok(json!({
        "applied": true,
        "mode": "segment_plan",
        "trackId": canon.track_id,
        "originalSegmentCount": max_sn,
        "keptSegmentCount": ordered_sns.len(),
        "removedSegmentCount": removed_segments.len(),
        "originalDurationSec": canon.total_duration_sec,
        "newDurationSec": new_duration_sec,
        "savedSec": ((canon.total_duration_sec - new_duration_sec).max(0.0) * 100.0).round() / 100.0,
        "newClipCount": new_clip_count,
        "keptWordCount": kept_units.len(),
        "syncedCaptionCount": synced_captions,
    }))
}

/// 停顿类型：由停顿前一个字的标点 / 是否 ASR 分段边界决定
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PauseKind {
    /// 句内（无标点）
    Intra,
    /// 短语之间（，、；：）
    Phrase,
    /// 句子之间（。！？… 或分段边界）
    Sentence,
}

pub(crate) fn pause_kind(prev_word_text: &str, at_segment_boundary: bool) -> PauseKind {
    let last = prev_word_text.trim_end().chars().last();
    match last {
        Some('。' | '！' | '？' | '…' | '.' | '!' | '?') => PauseKind::Sentence,
        _ if at_segment_boundary => PauseKind::Sentence,
        Some('，' | '、' | '；' | '：' | ',' | ';' | ':') => PauseKind::Phrase,
        _ => PauseKind::Intra,
    }
}

/// 停顿压缩规则
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum PauseRule {
    /// 分档压缩（默认）：按停顿类型保留层次——句内短、短语间中、句间长；越长的原停顿压缩后仍相对更长
    Tiered { base_ms: u64, sentence_max_ms: u64 },
    /// 统一封顶（`max:N` / `maxPauseSeconds`）：所有超过 N 的停顿都变成 N
    Cap(u64),
}

impl PauseRule {
    /// 压缩后的目标停顿；不会把原本更短的停顿拉长
    pub(crate) fn target_ms(&self, orig_ms: u64, kind: PauseKind) -> u64 {
        match *self {
            PauseRule::Cap(cap) => orig_ms.min(cap),
            PauseRule::Tiered { base_ms, sentence_max_ms } => {
                let b = base_ms as f64;
                let (lo, hi) = match kind {
                    PauseKind::Intra => (0.5 * b, 0.8 * b),
                    PauseKind::Phrase => (0.8 * b, 1.3 * b),
                    PauseKind::Sentence => (1.3 * b, (sentence_max_ms as f64).max(1.3 * b)),
                };
                let orig = orig_ms as f64;
                if orig <= lo {
                    return orig_ms;
                }
                // 超出下限的部分只保留 30%，再封顶：长短停顿的相对关系得以保留
                (lo + (orig - lo) * 0.3).min(hi).round() as u64
            }
        }
    }
}

/// 解析 `silence` 规则：`compress:300` / `normalize:300`（分档，基准 300ms）、`range:250-700`（分档，基准 250、句间上限 700）、
/// `max:400` / 纯数字 / `maxPauseSeconds`（统一封顶）
pub(crate) fn parse_pause_rule(silence_rule: Option<&str>, max_pause_sec: Option<f64>) -> Option<PauseRule> {
    if let Some(sec) = max_pause_sec {
        if sec.is_finite() && sec >= 0.0 {
            return Some(PauseRule::Cap((sec * 1000.0).round() as u64));
        }
    }
    let raw = silence_rule?.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return None;
    }
    let tiered = |base: u64, smax: Option<u64>| PauseRule::Tiered {
        base_ms: base,
        sentence_max_ms: smax.unwrap_or(base * 17 / 10),
    };
    if let Some(v) = raw.strip_prefix("compress:").or_else(|| raw.strip_prefix("normalize:")) {
        return v.trim().parse::<u64>().ok().map(|b| tiered(b, None));
    }
    if let Some(v) = raw.strip_prefix("range:") {
        let (lo, hi) = v.split_once('-')?;
        let lo = lo.trim().parse::<u64>().ok()?;
        let hi = hi.trim().parse::<u64>().ok()?;
        return Some(tiered(lo, Some(hi)));
    }
    if let Some(v) = raw.strip_prefix("max:") {
        return v.trim().parse::<u64>().ok().map(PauseRule::Cap);
    }
    raw.parse::<u64>().ok().map(PauseRule::Cap)
}

/// 修复已剪好的口播轨：不改变剪辑内容，只把切在发音里的切点挪到真实静音（补回被吞掉的字尾 / 字头），干净的切点不动，
/// 同轨重新首尾相接排布，并联动其他轨道、按新位置重建字幕
pub fn refine_timeline_cuts(
    doc: &mut ProjectDoc,
    store: &ProjectStore,
    requested_track: Option<&str>,
    sync_captions: bool,
    ripple_linked: bool,
) -> Result<Value, String> {
    let sources = snap_sources_for(doc);
    let active_id = doc.active_timeline_id.clone();
    let track_id = {
        let tl_ref = doc
            .timelines
            .iter()
            .find(|t| t.id == active_id)
            .ok_or_else(|| "未找到活跃时间轴".to_string())?;
        resolve_speech_track(doc, tl_ref, store, requested_track)?
    };
    let tl = doc
        .timelines
        .iter_mut()
        .find(|t| t.id == active_id)
        .ok_or_else(|| "未找到活跃时间轴".to_string())?;
    let fps = tl.fps.max(1) as f64;

    let mut clips: Vec<TimelineItem> = tl
        .items
        .iter()
        .filter(|i| is_speech_clip(i, &track_id) || is_still_clip(i, &track_id))
        .cloned()
        .collect();
    if clips.is_empty() {
        return Err("口播轨上没有可修复的音视频片段".into());
    }
    clips.sort_by_key(|c| c.start_frame);
    let original_frames: i64 = clips.iter().map(|c| c.duration_in_frames).sum();

    let mut spans: Vec<PlannedSpan> = clips
        .iter()
        .map(|c| {
            let in_ms = ((c.src_in_frame as f64) / fps * 1000.0).round().max(0.0) as u64;
            let out_ms = (((c.src_in_frame as f64) + clip_ops::src_length(c)) / fps * 1000.0).round() as u64;
            if is_still_clip(c, &track_id) {
                return PlannedSpan::passthrough(c, fps);
            }
            PlannedSpan {
                template: c.clone(),
                asset_id: c.source_asset_id.clone().unwrap_or_default(),
                src_start_ms: in_ms,
                src_end_ms: out_ms,
                first_word_start_ms: in_ms,
                last_word_end_ms: out_ms,
                pause_after_ms: None,
                speech_start_ms: None,
                speech_end_ms: None,
                fixed_start_frame: Some(c.src_in_frame),
                fixed_end_frame: Some(src_out_frame(c)),
                passthrough: false,
                label: c.label.clone().unwrap_or_else(|| "口播片段".into()),
            }
        })
        .collect();

    settle_planned_cuts(&mut spans, store, &sources, fps, false);
    let (clip_count, new_duration_sec, synced_captions) =
        write_spans_to_timeline(tl, store, &track_id, spans, sync_captions, ripple_linked, None, None)?;
    let original_sec = original_frames as f64 / fps;
    Ok(json!({
        "refined": true,
        "trackId": track_id,
        "clipCount": clip_count,
        "originalDurationSec": (original_sec * 100.0).round() / 100.0,
        "newDurationSec": new_duration_sec,
        "addedSec": ((new_duration_sec - original_sec) * 100.0).round() / 100.0 + 0.0,
        "syncedCaptionCount": synced_captions,
        "snapAvailable": !sources.is_empty(),
    }))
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
    snap_to_silence: bool,
) -> Result<Value, String> {
    let only_norm = only.unwrap_or("fillers,silence").to_ascii_lowercase();
    let do_fillers = remove_fillers_flag.unwrap_or(only_norm.contains("filler"));
    let do_silence = only_norm.contains("silence") || silence_rule.is_some() || max_pause_seconds.is_some();
    let pause_rule = if do_silence {
        Some(parse_pause_rule(silence_rule, max_pause_seconds).unwrap_or(PauseRule::Tiered {
            base_ms: 160,
            sentence_max_ms: 272,
        }))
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
    let mut after_filler = false;

    // 上一个保留下来的字（跨行）：停顿 = 本字开始 - 上一保留字结束；类型由上一字的标点 / 是否换段决定
    let mut prev_kept: Option<(ScriptWord, bool)> = None;
    for row in &canon.rows {
        for (idx, w) in row.words.iter().enumerate() {
            if do_fillers && is_fixed_filler(&w.text) {
                removed_fillers.push(w.text.clone());
                after_filler = true;
                continue;
            }
            // 「呃，」整个去掉，不留下孤零零的逗号
            if std::mem::take(&mut after_filler) && matches!(w.text.trim(), "，" | "," | "、") {
                continue;
            }
            let pause_target = match (pause_rule, prev_kept.as_ref()) {
                (Some(rule), Some((prev, prev_row_end))) if prev.asset_id == w.asset_id && w.start_ms >= prev.end_ms => {
                    let gap = w.start_ms - prev.end_ms;
                    let kind = pause_kind(&prev.text, *prev_row_end || idx == 0);
                    let target = rule.target_ms(gap, kind);
                    if target + 40 < gap {
                        compressed_pauses += 1;
                    }
                    Some(target)
                }
                _ => None,
            };
            kept_units.push((w.clone(), pause_target));
            prev_kept = Some((w.clone(), idx + 1 == row.words.len()));
        }
    }

    let snap_sources = snap_to_silence.then(|| snap_sources_for(doc));
    let tl = doc
        .timelines
        .iter_mut()
        .find(|t| t.id == active_id)
        .ok_or_else(|| "未找到活跃时间轴".to_string())?;

    let (new_clip_count, new_duration_sec, synced_captions) = commit_word_sequence_to_timeline(
        tl,
        store,
        &canon.track_id,
        &canon.played(),
        &kept_units,
        cut_pad_ms,
        sync_captions,
        ripple_linked,
        snap_sources.as_ref(),
        pause_rule,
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
        "pauseRule": pause_rule.map(|r| match r {
            PauseRule::Tiered { base_ms, sentence_max_ms } => json!({
                "mode": "tiered",
                "intraMs": [base_ms / 2, base_ms * 8 / 10],
                "phraseMs": [base_ms * 8 / 10, base_ms * 13 / 10],
                "sentenceMs": [base_ms * 13 / 10, sentence_max_ms],
            }),
            PauseRule::Cap(cap) => json!({ "mode": "cap", "capMs": cap }),
        }),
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
/// `offset` / `limit` 分页，`from_frame` / `to_frame` 只取与该范围重叠的，`only_too_long` 只取超长的
pub fn read_captions_summary(tl: &Timeline, args: &Value) -> Value {
    let fps = tl.fps.max(1) as f64;
    let mut caps: Vec<&TimelineItem> = tl
        .items
        .iter()
        .filter(|i| i.track_id == "C1" && i.kind == ClipKind::Text)
        .collect();
    caps.sort_by_key(|c| c.start_frame);

    let too_long = |c: &TimelineItem| text_width(c.text.as_deref().unwrap_or("")) > 22.0;
    let total = caps.len();
    let too_long_count = caps.iter().filter(|c| too_long(c)).count();
    let (from, to) = (args["fromFrame"].as_i64().unwrap_or(i64::MIN), args["toFrame"].as_i64().unwrap_or(i64::MAX));
    let only_long = args["onlyTooLong"].as_bool().unwrap_or(false);
    let matched: Vec<(usize, &TimelineItem)> = caps
        .into_iter()
        .enumerate()
        .filter(|(_, c)| c.start_frame < to && c.start_frame + c.duration_in_frames > from && (!only_long || too_long(c)))
        .collect();
    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    let limit = args["limit"].as_u64().unwrap_or(150).clamp(1, 300) as usize;

    let list: Vec<Value> = matched
        .iter()
        .skip(offset)
        .take(limit)
        .map(|(idx, c)| {
            let text = c.text.as_deref().unwrap_or("");
            let mut row = json!({
                "index": idx + 1,
                "itemId": c.id,
                "startFrame": c.start_frame,
                "endFrame": c.start_frame + c.duration_in_frames,
                "startSec": ((c.start_frame as f64 / fps) * 100.0).round() / 100.0,
                "endSec": (((c.start_frame + c.duration_in_frames) as f64 / fps) * 100.0).round() / 100.0,
                "text": text,
            });
            if too_long(c) {
                row["tooLong"] = json!(true);
                row["charCount"] = json!(text.chars().count());
            }
            if c.disabled {
                row["disabled"] = json!(true);
            }
            row
        })
        .collect();

    let end = offset + list.len();
    let mut out = json!({
        "captionsHidden": tl.captions_hidden,
        "captionCount": total,
        "tooLongCount": too_long_count,
        "matchedCount": matched.len(),
        "captions": list,
    });
    if end < matched.len() {
        out["nextOffset"] = json!(end);
    }
    out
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
            let report = sync_captions(doc, store, None, Some(&track_id))?;
            Ok(json!({
                "action": "sync_from_transcript",
                "trackId": track_id,
                "syncedCaptionCount": report.written,
                "keptManualCaptionCount": report.kept,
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
/// 每类声音问题最多列出的条数（其余只计数），避免几百个切点把报告撑爆
const AUDIO_ISSUE_LIST_LIMIT: usize = 20;
/// 切点两侧实际静音之和低于该值视为粘连 / 抢话
const MIN_CUT_PAUSE_MS: u64 = 60;

/// 用源音频能量包络检查每个跳剪点的声音质量，问题写入 `issues`，返回统计
fn check_audio_cut_quality(doc: &ProjectDoc, tl: &Timeline, store: &ProjectStore, issues: &mut Vec<Value>) -> Value {
    let fps = tl.fps.max(1) as f64;
    let loaded = CutSources::load(store, &snap_sources_for(doc), tl.items.iter().filter_map(|i| i.source_asset_id.as_deref()));
    let mut pauses: Vec<u64> = Vec::new();
    let mut in_speech = 0_usize;
    let mut connected = 0_usize;
    let mut too_short = 0_usize;
    let mut checked = 0_usize;

    for tid in &tl.track_order {
        let mut clips: Vec<&TimelineItem> = tl
            .items
            .iter()
            .filter(|i| {
                i.track_id == *tid
                    && !i.disabled
                    && matches!(i.kind, ClipKind::Video | ClipKind::Audio)
                    && i.source_asset_id.is_some()
            })
            .collect();
        clips.sort_by_key(|c| c.start_frame);
        for pair in clips.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if a.start_frame + a.duration_in_frames != b.start_frame {
                continue;
            }
            let a_out_f = a.src_in_frame as f64 + clip_ops::src_length(a);
            let continuous = a.source_asset_id == b.source_asset_id && (a_out_f - b.src_in_frame as f64).abs() < 1.0;
            if continuous {
                continue;
            }
            let (Some(sa), Some(sb)) = (
                a.source_asset_id.as_deref().and_then(|id| loaded.side(id)),
                b.source_asset_id.as_deref().and_then(|id| loaded.side(id)),
            ) else {
                continue;
            };
            checked += 1;
            // 删连读口误时已经听写核对过的接点：切在发音里是有意的
            if a.source_asset_id == b.source_asset_id
                && repeats::is_checked_join(store, a.source_asset_id.as_deref().unwrap_or(""), fps, src_out_frame(a), b.src_in_frame)
            {
                continue;
            }
            let out_ms = (a_out_f / fps * 1000.0).round().max(0.0) as u64;
            let in_ms = (b.src_in_frame as f64 / fps * 1000.0).round().max(0.0) as u64;
            let cut_sec = ((b.start_frame as f64 / fps) * 100.0).round() / 100.0;

            let (tail_cut, head_cut) = (sa.tail_cut(out_ms), sb.head_cut(in_ms));
            if tail_cut || head_cut {
                in_speech += 1;
                // refine_cuts 真能修好才建议它；修不好的是连读，只能改剪辑决策
                let (a_end, same) = (src_out_frame(a), a.source_asset_id == b.source_asset_id);
                let (end, start) = settle_cut(sa, a_end, sb, b.src_in_frame, same, fps);
                let fixable = (!tail_cut || end != a_end) && (!head_cut || start != b.src_in_frame) || (same && end == start);
                if !fixable {
                    connected += 1;
                }
                if in_speech <= AUDIO_ISSUE_LIST_LIMIT {
                    let what = match (tail_cut, head_cut) {
                        (true, true) => "前段字尾与后段字头都被截断",
                        (true, false) => "前段字尾被截断",
                        _ => "后段字头被截断",
                    };
                    issues.push(if fixable {
                        json!({
                            "severity": "warn",
                            "code": "CUT_IN_SPEECH",
                            "frame": b.start_frame,
                            "sec": cut_sec,
                            "finding": format!(
                                "{cut_sec:.2}s 处切点切在发音中（{what}），会吞字、衔接发卡；附近有真实静音，调用 refine_cuts 即可吸附修复"
                            ),
                        })
                    } else {
                        json!({
                            "severity": "warn",
                            "code": "CUT_IN_CONNECTED_SPEECH",
                            "frame": b.start_frame,
                            "sec": cut_sec,
                            "finding": format!(
                                "{cut_sec:.2}s 处切点落在连读中（{what}），前后 300ms 内没有自然停顿，吸附修不好；回到 timeline.md 把删除范围扩展到完整短语/句子（逗号或句号处）再 apply_script"
                            ),
                        })
                    });
                }
                continue;
            }

            let pause = sa.env.silence_before(out_ms, 1500) + sb.env.silence_after(in_ms, 1500);
            pauses.push(pause);
            if pause < MIN_CUT_PAUSE_MS {
                too_short += 1;
                if too_short <= AUDIO_ISSUE_LIST_LIMIT {
                    issues.push(json!({
                        "severity": "warn",
                        "code": "CUT_PAUSE_TOO_SHORT",
                        "frame": b.start_frame,
                        "sec": cut_sec,
                        "finding": format!(
                            "{:.2}s 处切点两侧只剩 {}ms 静音，前后两句粘连像抢话；在 timeline.md 中放宽该处停顿或保留换气",
                            cut_sec, pause
                        ),
                    }));
                }
            }
        }
    }

    let mut sorted = pauses.clone();
    sorted.sort_unstable();
    let pct = |p: usize| sorted.get(sorted.len() * p / 100).copied();
    let cv = if pauses.len() >= 2 {
        let mean = pauses.iter().sum::<u64>() as f64 / pauses.len() as f64;
        let var = pauses.iter().map(|&x| (x as f64 - mean).powi(2)).sum::<f64>() / pauses.len() as f64;
        (mean > 0.0).then(|| var.sqrt() / mean)
    } else {
        None
    };
    if let Some(cv) = cv.filter(|_| pauses.len() >= 8) {
        if cv < 0.15 {
            issues.push(json!({
                "severity": "info",
                "code": "PAUSES_TOO_UNIFORM",
                "finding": format!(
                    "{} 个切点的停顿几乎一样长（变异系数 {:.2}），节奏有机械感；改用分档压缩 clean_script(silence=\"compress:160\") 让句间停顿长于句内",
                    pauses.len(), cv
                ),
            }));
        }
    }
    if in_speech > AUDIO_ISSUE_LIST_LIMIT || too_short > AUDIO_ISSUE_LIST_LIMIT {
        issues.push(json!({
            "severity": "info",
            "code": "AUDIO_ISSUES_TRUNCATED",
            "finding": format!("声音问题较多，仅列出前 {AUDIO_ISSUE_LIST_LIMIT} 条：切在发音中共 {in_speech} 处（其中连读处 {connected} 处），停顿过短共 {too_short} 处"),
        }));
    }

    json!({
        "cutsChecked": checked,
        "cutsInSpeech": in_speech,
        "cutsInConnectedSpeech": connected,
        "pausesTooShort": too_short,
        "pauseMsP10": pct(10),
        "pauseMsP50": pct(50),
        "pauseMsP90": pct(90),
        "pauseVariation": cv.map(|v| (v * 100.0).round() / 100.0),
    })
}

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
        // 黑缝只看主轨（B-Roll / 画中画轨道之间留空是正常的）
        let is_main_track = crate::clip_ops::main_track_id(tl).as_deref() == Some(tid.as_str());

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
                let char_len = text_width(clip.text.as_deref().unwrap_or("")).round() as usize;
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
                } else if is_main_track && clip.start_frame - pe >= 2 {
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
                            pc.src_in_frame + clip_ops::src_length(pc).round() as i64;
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

    // 竖拍素材用着横屏画布：两侧全是黑边，字幕还会伸到黑边里
    if tl.width > tl.height {
        let (mut portrait, mut total) = (0_i64, 0_i64);
        for clip in tl.items.iter().filter(|i| i.kind == ClipKind::Video && !i.disabled) {
            let size = clip.source_asset_id.as_ref().and_then(|id| doc.assets.iter().find(|a| &a.id == id)).and_then(|a| a.width.zip(a.height));
            if let Some((w, h)) = size {
                total += clip.duration_in_frames;
                portrait += if h > w { clip.duration_in_frames } else { 0 };
            }
        }
        if portrait * 2 > total {
            issues.push(json!({
                "severity": "warn",
                "code": "CANVAS_ORIENTATION",
                "finding": format!(
                    "素材是竖拍的，画布却是横屏 {}×{}，两侧全是黑边；除非用户要横屏成片，否则调用 reframe_timeline({{ aspect: \"9:16\", inPlace: true }}) 改成竖屏",
                    tl.width, tl.height
                ),
            }));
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

    // 4. 检查残留超长气口（> 0.8s）：先查 ASR 词间停顿，再查真实音频波形内部藏着的死寂静音（防 Whisper 吞静音漏检）
    let snap_sources = snap_sources_for(doc);
    let mut reported_pause_secs: Vec<f64> = Vec::new();
    if let Ok(script) = build_timeline_script(doc, tl, store, None, true) {
        for (k, row) in script.rows.iter().enumerate() {
            if row.pause_before_ms >= 800 {
                reported_pause_secs.push(row.start_sec);
                let prev = k.checked_sub(1).and_then(|p| script.rows[p].words.last());
                let noisy = prev.zip(row.words.first()).is_some_and(|(p, n)| sound_between(&snap_sources, p, n, fps));
                let what = if noisy {
                    "没有识别出文字，但有明显的声音（插话、笑声等），clean_script 会保留它；确认不需要时手动剪掉"
                } else {
                    "较长停顿，如追求紧凑节奏可用 clean_script 压缩"
                };
                issues.push(json!({
                    "severity": "info",
                    "code": if noisy { "UNSCRIPTED_SOUND" } else { "LONG_PAUSE_REMAINING" },
                    "sec": row.start_sec,
                    "finding": format!("在 {:.2}s 之前的 {:.2}s {what}", row.start_sec, row.pause_before_ms as f64 / 1000.0),
                }));
            }
        }
    }
    for clip in tl
        .items
        .iter()
        .filter(|i| !i.disabled && matches!(i.kind, ClipKind::Video | ClipKind::Audio) && i.source_asset_id.is_some())
    {
        if clip.kind == ClipKind::Audio && clip.link_group.is_some() {
            continue;
        }
        let Some(aid) = clip.source_asset_id.as_deref() else {
            continue;
        };
        let Some(path) = snap_sources.get(aid) else {
            continue;
        };
        let Some(env) = EnergyEnvelope::load(path) else {
            continue;
        };
        let speed = SpeedMap::new(clip);
        let src_start_ms = ((clip.src_in_frame as f64) / fps * 1000.0).round().max(0.0) as u64;
        let src_end_ms = (((clip.src_in_frame as f64) + clip_ops::src_length(clip)) / fps * 1000.0).round() as u64;
        let local_sec = |ms: u64| speed.local_at(ms.saturating_sub(src_start_ms) as f64 / 1000.0 * fps) / fps;
        for (sil_s, sil_e) in env.find_silences(src_start_ms, src_end_ms, 800) {
            let rel_sec = local_sec(sil_s);
            let tl_sec = (((clip.start_frame as f64) / fps + rel_sec) * 100.0).round() / 100.0;
            if reported_pause_secs.iter().any(|s| (*s - tl_sec).abs() < 0.8) {
                continue;
            }
            reported_pause_secs.push(tl_sec);
            let dur_sec = local_sec(sil_e) - rel_sec;
            issues.push(json!({
                "severity": "warn",
                "code": "LONG_SILENCE_IN_CLIP",
                "sec": tl_sec,
                "finding": format!(
                    "在 {:.2}s 处片段内部存在 {:.2}s 真实波形死寂空白（可能被 ASR 时间戳吞噬），建议运行 clean_script 切除",
                    tl_sec, dur_sec
                ),
            }));
        }
    }

    // 5. 切点声音质量：吞字（切在发音中）/ 停顿过短（粘连）/ 停顿过于均匀（机械节奏）
    let audio_cut_stats = check_audio_cut_quality(doc, tl, store, &mut issues);

    // 6. 结构 / 画面规则：音画同步、看不见的画面、关键帧越界、碎片、复合片段、结尾残留
    crate::inspect::structural_checks(doc, tl, &mut issues);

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
        "audioCutStats": audio_cut_stats,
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
            link_group: None,
            audio_detached: false,
            preserve_pitch: true,
            reversed_from: None,
            caption_source: None,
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
    fn a_word_split_by_a_removed_pause_is_counted_once() {
        let words: Vec<TranscriptWord> = [("的", 0, 200), ("真", 200, 1300), ("花", 1300, 1500), ("呃", 1500, 1700)]
            .iter()
            .map(|w| TranscriptWord { text: w.0.into(), start_ms: w.1, end_ms: w.2 })
            .collect();
        let run = |ranges: &[(u64, u64)]| -> Vec<(usize, String)> {
            let ranges: Vec<_> = ranges.iter().map(|r| Some(*r)).collect();
            heard_words(&ranges, &words, 30.0).iter().map(|h| (h.clip, words[h.word].text.clone())).collect()
        };
        let list = |v: &[(usize, &str)]| v.iter().map(|(c, t)| (*c, t.to_string())).collect::<Vec<_>>();
        // 「真」中间的静音被切掉：两边各有一截，只算声音多的那边
        assert_eq!(run(&[(0, 500), (800, 1500)]), list(&[(0, "的"), (1, "真"), (1, "花")]));
        // 两截加起来不到一半，但首尾都在：字还在
        assert_eq!(run(&[(0, 400), (1000, 1500)]), list(&[(0, "的"), (1, "真"), (1, "花")]));
        // 删掉的短字两侧只剩余量：不算
        assert_eq!(run(&[(0, 1560), (1640, 1900)]), list(&[(0, "的"), (0, "真"), (0, "花")]));
        // 「真」吞掉的停顿被裁掉，只剩末尾的字音：字还在；只剩切口余量则不算
        assert_eq!(run(&[(0, 200), (1200, 1500)]), list(&[(0, "的"), (1, "真"), (1, "花")]));
        assert_eq!(run(&[(0, 200), (1240, 1500)]), list(&[(0, "的"), (1, "花")]));
        // 同一句放两遍：各算一次
        assert_eq!(run(&[(200, 1300), (200, 1300)]), list(&[(0, "真"), (1, "真")]));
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
            apply_timeline_script(&mut doc, &store, &edited_md, None, true, true, 60, true, true).unwrap();
        assert_eq!(preview_res["valid"], true);
        assert_eq!(preview_res["removedSegments"].as_array().unwrap().len(), 1);

        // 正式应用
        let apply_res =
            apply_timeline_script(&mut doc, &store, &edited_md, None, false, true, 60, true, true).unwrap();
        assert_eq!(apply_res["applied"], true);
        assert_eq!(preview_res["estimatedNewDurationSec"], apply_res["newDurationSec"], "预计时长要与实际一致");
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
    fn transcript_editor_view_and_word_deletions() {
        let (mut doc, store) = seed_demo_project_and_store();
        let view = transcript_view(&doc, &doc.timelines[0], &store, None).unwrap();
        let rows = view["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        let w0 = &rows[0]["words"][0];
        assert_eq!(w0["text"], "大家");
        assert_eq!((w0["startFrame"].as_i64(), w0["endFrame"].as_i64()), (Some(6), Some(21)), "200ms→700ms @30fps");

        // 删 s1 的「欢迎」和整行 s2，写出的脚本带删除线
        let built = build_timeline_script(&doc, &doc.timelines[0], &store, None, false).unwrap();
        let mut del: HashMap<usize, HashSet<usize>> = HashMap::new();
        del.insert(1, HashSet::from([2]));
        del.insert(2, (0..4).collect());
        let md = script_with_deletions(&built, &del);
        assert!(md.contains("[s1] 大家好~~欢迎~~来到 OpenCut。"), "{md}");
        assert!(md.contains("~~[s2] 呃这一段念错了重来。~~"), "{md}");

        // 逐字稿过期时拒绝
        let stale = apply_word_deletions(&mut doc, &store, None, "stale", &del).unwrap_err();
        assert!(stale.contains("已变化"));

        let stamp = view["stamp"].as_str().unwrap().to_string();
        let res = apply_word_deletions(&mut doc, &store, None, &stamp, &del).unwrap();
        assert_eq!(res["applied"], true);
        let after = transcript_view(&doc, &doc.timelines[0], &store, None).unwrap();
        let text: String = after["rows"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|r| r["words"].as_array().unwrap().iter().map(|w| w["text"].as_str().unwrap().to_string()))
            .collect();
        assert!(!text.contains("欢迎") && !text.contains("念错了"), "{text}");
        assert!(text.contains("大家好来到") && text.contains("核心干货"), "{text}");
    }

    #[test]
    fn transcript_editor_shows_and_restores_removed_words_and_reorders_rows() {
        let (mut doc, store) = seed_demo_project_and_store();
        let view = transcript_view(&doc, &doc.timelines[0], &store, None).unwrap();
        let mut edits = TranscriptEdits::default();
        edits.deleted.insert(1, HashSet::from([2])); // 欢迎
        edits.deleted.insert(2, (0..4).collect()); // 整行口误
        apply_transcript_edits(&mut doc, &store, None, view["stamp"].as_str().unwrap(), &edits).unwrap();

        let view = transcript_view(&doc, &doc.timelines[0], &store, None).unwrap();
        let rows = view["rows"].as_array().unwrap().clone();
        // 找到挂着某段被剪原文的 (行, 缺口)
        let find_gap = |first: &str| {
            rows.iter()
                .find_map(|r| {
                    r["removed"].as_array().unwrap().iter().find(|g| g["words"][0]["text"] == first).map(|g| (r.clone(), g.clone()))
                })
                .unwrap_or_else(|| panic!("找不到被剪掉的「{first}」: {rows:?}"))
        };
        // 「欢迎」显示在「好」之后
        let (row, gap) = find_gap("欢迎");
        let after = gap["afterIndex"].as_i64().unwrap();
        let prev_text = if after >= 0 { row["words"][after as usize]["text"].as_str().unwrap() } else { "" };
        assert!(prev_text == "好" || (after == -1), "插入位置: {gap:?} in {row:?}");
        // 整行口误也能看到
        let (_, gap2) = find_gap("呃");
        let texts: Vec<&str> = gap2["words"].as_array().unwrap().iter().map(|w| w["text"].as_str().unwrap()).collect();
        assert_eq!(texts, vec!["呃", "这一段", "念错了", "重来。"]);

        // 恢复「欢迎」，并把最后一行（现在开始…）调到最前面
        let w = &gap["words"][0];
        let sn_of = |r: &Value| r["sn"].as_u64().unwrap() as usize;
        let last = sn_of(rows.last().unwrap());
        let mut order: Vec<usize> = vec![last];
        order.extend(rows.iter().map(sn_of).filter(|sn| *sn != last));
        let edits = TranscriptEdits {
            restores: vec![(sn_of(&row), after, w["startMs"].as_u64().unwrap(), w["endMs"].as_u64().unwrap())],
            order: Some(order),
            ..Default::default()
        };
        let res = apply_transcript_edits(&mut doc, &store, None, view["stamp"].as_str().unwrap(), &edits).unwrap();
        assert_eq!(res["restoredWordCount"], 1);
        let after = transcript_view(&doc, &doc.timelines[0], &store, None).unwrap();
        let text: String = after["rows"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|r| r["words"].as_array().unwrap().iter().map(|w| w["text"].as_str().unwrap().to_string()))
            .collect();
        assert!(text.starts_with("现在开始"), "段落顺序已调整: {text}");
        assert!(text.contains("大家好欢迎来到"), "「欢迎」已恢复: {text}");
        assert!(!text.contains("念错了"));
    }

    fn track_sec(doc: &ProjectDoc) -> f64 {
        doc.timelines[0].items.iter().filter(|i| i.track_id == "V1").map(|i| i.duration_in_frames).sum::<i64>() as f64 / 30.0
    }

    fn delete_word(doc: &mut ProjectDoc, store: &ProjectStore, text: &str) {
        let built = build_timeline_script(doc, &doc.timelines[0], store, None, false).unwrap();
        let (sn, i) = built
            .rows
            .iter()
            .find_map(|r| r.words.iter().position(|w| w.text == text).map(|i| (r.sn, i)))
            .unwrap_or_else(|| panic!("没有「{text}」"));
        let mut edits = TranscriptEdits::default();
        edits.deleted.insert(sn, HashSet::from([i]));
        apply_transcript_edits(doc, store, None, &built.stamp, &edits).unwrap();
    }

    fn clean(doc: &mut ProjectDoc, store: &ProjectStore, only: Option<&str>, silence: Option<&str>) {
        clean_timeline_script(doc, store, None, only, silence, None, None, 60, true, true, true).unwrap();
    }

    #[test]
    fn deleting_one_word_removes_only_that_word() {
        let (mut doc, store) = seed_demo_project_and_store();
        let before = track_sec(&doc);
        delete_word(&mut doc, &store, "欢迎"); // 0.5s，前后没有停顿
        let cut = before - track_sec(&doc);
        assert!((cut - 0.5).abs() < 0.1, "只应少 0.5s，实际少 {cut:.2}s");

        // 再删一个：上一次的切点和其他停顿都不变
        let before = track_sec(&doc);
        delete_word(&mut doc, &store, "正式"); // 0.8s
        let cut = before - track_sec(&doc);
        assert!((cut - 0.8).abs() < 0.1, "只应少 0.8s，实际少 {cut:.2}s");
    }

    #[test]
    fn deleting_a_word_after_cleaning_keeps_the_tightened_pauses() {
        let (mut doc, store) = seed_demo_project_and_store();
        clean(&mut doc, &store, None, Some("compress:300"));
        let before = track_sec(&doc);
        delete_word(&mut doc, &store, "分享"); // 0.8s
        let cut = before - track_sec(&doc);
        assert!((cut - 0.8).abs() < 0.1, "只应少 0.8s，实际少 {cut:.2}s");
        // 重复清理不会越剪越短
        let before = track_sec(&doc);
        clean(&mut doc, &store, None, Some("compress:300"));
        assert!((before - track_sec(&doc)).abs() < 0.15, "{before} → {}", track_sec(&doc));
    }

    #[test]
    fn fillers_only_and_high_pause_cap_leave_pauses_alone() {
        for (only, silence) in [(Some("fillers"), None), (None, Some("max:60000"))] {
            let (mut doc, store) = seed_demo_project_and_store();
            let before = track_sec(&doc);
            clean(&mut doc, &store, only, silence);
            let cut = before - track_sec(&doc);
            assert!((cut - 0.4).abs() < 0.1, "只应少掉「呃」的 0.4s，实际 {cut:.2}s ({only:?} {silence:?})");
        }
    }

    #[test]
    fn recut_keeps_clips_without_words_in_place() {
        let (mut doc, store) = seed_demo_project_and_store();
        // 口播在 3.3s 处切开，中间插 2s 无转写视频 + 1s 图片
        let tl = &mut doc.timelines[0];
        let main = tl.items.remove(0);
        let (mut a, mut b) = (main.clone(), main.clone());
        a.duration_in_frames = 100;
        b.id = "clip_b".into();
        b.src_in_frame = 100;
        b.start_frame = 190;
        b.duration_in_frames = 380;
        let mut broll = main.clone();
        broll.id = "broll".into();
        broll.source_asset_id = Some("asset_silent".into());
        broll.start_frame = 100;
        broll.duration_in_frames = 60;
        let mut photo = broll.clone();
        photo.id = "photo".into();
        photo.kind = ClipKind::Image;
        photo.start_frame = 160;
        photo.duration_in_frames = 30;
        tl.items.extend([a, broll, photo, b]);
        let before = track_sec(&doc);
        delete_word(&mut doc, &store, "欢迎");
        clean(&mut doc, &store, Some("fillers"), None);
        let cut = before - track_sec(&doc);
        assert!((cut - 0.9).abs() < 0.15, "只应少 0.9s，实际 {cut:.2}s");
        let mut v: Vec<&TimelineItem> = doc.timelines[0].items.iter().filter(|i| i.track_id == "V1").collect();
        v.sort_by_key(|i| i.start_frame);
        for w in v.windows(2) {
            assert_eq!(w[0].start_frame + w[0].duration_in_frames, w[1].start_frame, "首尾相接，无重叠");
        }
        let at = v.iter().position(|i| i.id == "broll").expect("空镜保留");
        assert_eq!((v[at].duration_in_frames, v[at + 1].id.as_str()), (60, "photo"));
        assert_eq!((v[at - 1].src_in_frame + v[at - 1].duration_in_frames, v[at + 2].src_in_frame), (100, 100));
    }

    /// 识别器把标点单独输出：「大家好，欢迎来到OpenCut。」拆成带独立标点的字
    fn seed_with_separate_punctuation() -> (ProjectDoc, ProjectStore) {
        let (doc, store) = seed_demo_project_and_store();
        let raw = store.get_kv("transcript:v2:asset_demo_1").unwrap().unwrap();
        let mut tr: LocalTranscribeResponse = serde_json::from_str(&raw).unwrap();
        for seg in &mut tr.segments {
            let mut words = Vec::new();
            for w in seg.words.drain(..) {
                match w.text.strip_suffix('。') {
                    Some(t) => {
                        let at = w.end_ms - 30;
                        words.push(TranscriptWord { text: t.into(), start_ms: w.start_ms, end_ms: at });
                        words.push(TranscriptWord { text: "。".into(), start_ms: at, end_ms: w.end_ms });
                    }
                    None => words.push(w),
                }
            }
            seg.words = words;
        }
        store.set_kv("transcript:v2:asset_demo_1", &serde_json::to_string(&tr).unwrap()).unwrap();
        (doc, store)
    }

    #[test]
    fn applying_an_edited_script_never_cuts_at_punctuation() {
        let (mut doc, store) = seed_with_separate_punctuation();
        let md = build_timeline_script(&doc, &doc.timelines[0], &store, None, false).unwrap().markdown;
        assert!(md.contains('。'));
        // 原样写回：一个字都没删，不应多出切点
        let res = apply_timeline_script(&mut doc, &store, &md, None, false, true, 60, true, true).unwrap();
        assert_eq!((res["deletedWordCount"].as_u64(), res["newClipCount"].as_u64()), (Some(0), Some(1)));
        // 只删「欢迎」：只多一刀，标点都还在
        let res = apply_timeline_script(&mut doc, &store, &md.replace("欢迎", "~~欢迎~~"), None, false, true, 60, true, true).unwrap();
        assert_eq!((res["deletedWordCount"].as_u64(), res["newClipCount"].as_u64()), (Some(1), Some(2)));
        let after = build_timeline_script(&doc, &doc.timelines[0], &store, None, false).unwrap().markdown;
        assert_eq!(after.matches('。').count(), md.matches('。').count());
    }

    #[test]
    fn wordless_scraps_leave_with_the_words_around_them() {
        let (mut doc, store) = seed_demo_project_and_store();
        // 0-1s「大家好」｜2.7-4.6s 没有台词的杂音｜4.8s 起第二句
        let tl = &mut doc.timelines[0];
        let mut noise = tl.items[0].clone();
        let mut rest = tl.items[0].clone();
        tl.items[0].duration_in_frames = 78;
        (noise.id, noise.start_frame, noise.src_in_frame, noise.duration_in_frames) = ("noise".into(), 78, 81, 57);
        (rest.id, rest.start_frame, rest.src_in_frame, rest.duration_in_frames) = ("rest".into(), 135, 138, 342);
        tl.items.extend([noise, rest]);
        let built = build_timeline_script(&doc, &doc.timelines[0], &store, None, false).unwrap();
        let has_noise = |d: &ProjectDoc| d.timelines[0].items.iter().any(|i| i.id == "noise");
        let last = built.rows.last().unwrap().sn;
        assert!(last >= 3, "{}", built.markdown);
        let mut one_side = doc.clone();
        apply_segment_plan(&mut one_side, &store, None, None, None, Some(&["s1".into()]), false, true, 60, true, false).unwrap();
        assert!(has_noise(&one_side), "一侧的话还在：保留");
        apply_segment_plan(&mut doc, &store, None, None, Some(&[format!("s{last}")]), None, false, true, 60, true, false).unwrap();
        assert!(!has_noise(&doc), "两侧的话都删了：一起删");
    }

    #[test]
    fn residue_of_a_deleted_short_word_is_not_listed_again() {
        let (mut doc, store) = seed_demo_project_and_store();
        // 「欢迎」当作 130ms 的短字：前一段多留了 70ms
        let raw = store.get_kv("transcript:v2:asset_demo_1").unwrap().unwrap();
        let mut tr: LocalTranscribeResponse = serde_json::from_str(&raw).unwrap();
        tr.segments[0].words[2].end_ms = 1130;
        tr.segments[0].words[3].start_ms = 1130;
        store.set_kv("transcript:v2:asset_demo_1", &serde_json::to_string(&tr).unwrap()).unwrap();
        let tl = &mut doc.timelines[0];
        tl.items[0].duration_in_frames = 32; // 0-1067ms
        let mut b = tl.items[0].clone();
        b.id = "b".into();
        b.start_frame = 32;
        b.src_in_frame = 34;
        b.duration_in_frames = 440;
        tl.items.push(b);
        let built = build_timeline_script(&doc, &doc.timelines[0], &store, None, false).unwrap();
        assert!(!built.markdown.contains("欢迎"), "{}", built.markdown);
        assert!(built.markdown.contains("大家好") && built.markdown.contains("来到"), "{}", built.markdown);
    }

    #[test]
    fn restoring_a_deleted_word_brings_back_the_original_length() {
        let (mut doc, store) = seed_demo_project_and_store();
        let before = track_sec(&doc);
        delete_word(&mut doc, &store, "呃");
        let view = transcript_view(&doc, &doc.timelines[0], &store, None).unwrap();
        let (sn, after) = view["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|r| {
                let g = r["removed"].as_array().unwrap().iter().find(|g| g["words"][0]["text"] == "呃")?;
                Some((r["sn"].as_u64().unwrap() as usize, g["afterIndex"].as_i64().unwrap()))
            })
            .unwrap();
        let edits = TranscriptEdits { restores: vec![(sn, after, 4800, 5200)], ..Default::default() };
        apply_transcript_edits(&mut doc, &store, None, view["stamp"].as_str().unwrap(), &edits).unwrap();
        assert!((before - track_sec(&doc)).abs() < 0.1, "{before} → {}", track_sec(&doc));
    }

    #[test]
    fn soft_final_words_are_not_cut_away_with_the_pause() {
        // 「的」850~1100ms 音量低到像余音，后面跟着单独成字的句号
        let store = ProjectStore::open_in_memory().unwrap();
        let word = |t: &str, s: u64, e: u64| TranscriptWord { text: t.into(), start_ms: s, end_ms: e };
        let tr = LocalTranscribeResponse {
            used_backend: "test".into(),
            model_path: String::new(),
            segments: vec![TranscriptSegment {
                id: "1".into(),
                start_ms: 600,
                end_ms: 4000,
                text: String::new(),
                words: vec![word("样", 600, 850), word("的", 850, 1100), word("。", 1100, 1130), word("停", 1500, 3600)],
            }],
            cues: vec![],
        };
        store.set_kv("transcript:v2:a", &serde_json::to_string(&tr).unwrap()).unwrap();
        let spoken = SpokenWords::load(&store, ["a"].into_iter());
        assert_eq!(spoken.gaps("a", 800, 3000), [(1100, 3000)], "可信的字不算停顿，标点和吞了停顿的长字不挡");
        assert_eq!(spoken.within("a", 900, 1200).map(|w| w.1).max(), Some(1100));
    }

    #[test]
    fn compressing_pauses_keeps_sound_the_transcript_missed() {
        let (mut doc, store) = seed_demo_project_and_store();
        let wav = std::env::temp_dir().join(format!("oc_unscripted_{}.wav", uuid::Uuid::new_v4().simple()));
        // 说话 0.2-2.6 / 4.8-7.6 / 9-13；3.2-4.2 是没识别出来的声音；7.6-9 没人说话，中间有一口换气
        let gate = "between(t,0.2,2.6)+between(t,3.2,4.2)+between(t,4.8,7.6)+0.02*between(t,8,8.6)+between(t,9,13)";
        let ok = std::process::Command::new(opencut_media_io::resolve_ffmpeg_bin())
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!("aevalsrc='0.3*sin(2*PI*300*t)*({gate})':d=16:s=16000"))
            .arg(&wav)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        doc.assets[0].original_file_path = Some(wav.to_string_lossy().into_owned());
        clean(&mut doc, &store, None, Some("compress:300"));
        let heard = |lo: i64, hi: i64| -> i64 {
            doc.timelines[0]
                .items
                .iter()
                .filter(|i| i.track_id == "V1")
                .map(|i| ((i.src_in_frame + i.duration_in_frames).min(hi) - i.src_in_frame.max(lo)).max(0))
                .sum()
        };
        std::fs::remove_file(&wav).ok();
        assert!(heard(96, 126) >= 29, "3.2-4.2s 的声音应保留，实际 {} 帧", heard(96, 126));
        assert!(heard(228, 270) <= 17, "1.4s 停顿应压到句间上限 510ms，换气不算说话，实际 {} 帧", heard(228, 270));
    }

    /// 每个新片段逐帧核对：播放的源内容与画面缩放都和重剪前同一处内容一致
    fn assert_animation_follows_content(old: &[TimelineItem], new: &[TimelineItem]) {
        for c in new {
            let speed = SpeedMap::new(c);
            for f in (0..c.duration_in_frames).step_by(3) {
                let src = c.src_in_frame as f64 + speed.src_offset(f as f64);
                let Some(o) = old.iter().find(|o| (o.src_in_frame as f64..o.src_in_frame as f64 + clip_ops::src_length(o)).contains(&src)) else {
                    continue; // 切口余量
                };
                let local = SpeedMap::new(o).local_at(src - o.src_in_frame as f64);
                let (want, got) = (o.transform.at(local as f32).scale_x, c.transform.at(f as f32).scale_x);
                assert!((want - got).abs() < 0.02, "源 {src:.1} 帧缩放 {want} vs {got}");
                let (want, got) = (SpeedMap::new(o).rate_at(local), speed.rate_at(f as f64));
                assert!((want - got).abs() < 0.06, "源 {src:.1} 帧速度 {want} vs {got}");
            }
        }
    }

    fn cut_words(doc: &mut ProjectDoc, store: &ProjectStore, from: &str, to: &str) {
        let md = build_timeline_script(doc, &doc.timelines[0], store, None, false).unwrap().markdown;
        assert!(md.contains(from), "{md}");
        apply_timeline_script(doc, store, &md.replace(from, to), None, false, true, 60, true, false).unwrap();
    }

    fn speech_clips(doc: &ProjectDoc) -> Vec<TimelineItem> {
        let mut v: Vec<TimelineItem> = doc.timelines[0].items.iter().filter(|i| i.track_id == "V1").cloned().collect();
        v.sort_by_key(|i| i.start_frame);
        v
    }

    #[test]
    fn recut_keeps_zoom_animation_and_speed_curve_on_the_same_content() {
        let (mut doc, store) = seed_demo_project_and_store();
        let clip = &mut doc.timelines[0].items[0];
        let source = clip_ops::src_length(clip);
        clip.transform = opencut_core::apply_zoom_preset(&clip.transform, "slow-zoom-in", 480, 0.5, (0.5, 0.5)).unwrap();
        *clip = clip_ops::apply_speed_curve(clip, &[(0.0, 1.0), (0.5, 2.0), (1.0, 0.8)]);
        assert!((clip_ops::src_length(clip) - source).abs() < 4.0);
        let old = speech_clips(&doc);
        cut_words(&mut doc, &store, "念错了", "~~念错了~~");
        let new = speech_clips(&doc);
        assert!(new.len() >= 2 && new.iter().all(|c| c.transform.keyframes.iter().any(|k| k.prop == "speed")));
        assert_animation_follows_content(&old, &new);
        for w in new.windows(2) {
            assert_eq!(w[0].start_frame + w[0].duration_in_frames, w[1].start_frame);
        }
        // 字幕仍与发音对齐：「正式」从源 10.6 秒开始
        let c = new.iter().find(|c| c.src_in_frame < 318 && c.src_in_frame as f64 + clip_ops::src_length(c) > 318.0).unwrap();
        let at = c.start_frame + SpeedMap::new(c).local_at(318.0 - c.src_in_frame as f64).round() as i64;
        let cap = doc.timelines[0].items.iter().find(|i| i.track_id == "C1" && i.start_frame <= at && i.start_frame + i.duration_in_frames > at).unwrap();
        assert!(cap.text.as_deref().unwrap().contains("正式"), "{cap:?}");
    }

    #[test]
    fn recut_does_not_merge_neighbours_with_different_looks() {
        let (mut doc, store) = seed_demo_project_and_store();
        // 在「欢迎 / 来到」之间切开，右半段推近
        let right = opencut_core::edit::split_off(&mut doc.timelines[0].items[0], 45, "right".into());
        doc.timelines[0].items.push(right);
        doc.timelines[0].items[1].transform.scale_x = 1.3;
        doc.timelines[0].items[1].transform.scale_y = 1.3;
        let old = speech_clips(&doc);
        cut_words(&mut doc, &store, "念错了", "~~念错了~~");
        let new = speech_clips(&doc);
        assert_animation_follows_content(&old, &new);
        assert_eq!(new[1].src_in_frame, new[0].src_in_frame + new[0].duration_in_frames, "两段声音仍然首尾相接");
        assert_eq!((new[0].transform.scale_x, new[1].transform.scale_x), (1.0, 1.3));
    }

    #[test]
    fn recut_keeps_transitions_between_clips_that_stay_adjacent() {
        // 源 0~45 / 45~258 / 258~480 三段，画面相同、源上连续；两个切点各有转场
        let setup = || {
            let (mut doc, store) = seed_demo_project_and_store();
            let tl = &mut doc.timelines[0];
            let mut mid = opencut_core::edit::split_off(&mut tl.items[0], 45, "mid".into());
            let last = opencut_core::edit::split_off(&mut mid, 213, "last".into());
            tl.items.extend([mid, last]);
            for (id, a, b) in [("t1", "clip_main", "mid"), ("t2", "mid", "last")] {
                tl.transitions.push(opencut_core::TransitionItem { id: id.into(), r#type: "dip-black".into(), duration_in_frames: 10, outgoing_item_id: a.into(), incoming_item_id: b.into(), track_id: "V1".into(), enabled: true });
            }
            (doc, store)
        };
        let resolved = |doc: &ProjectDoc| -> Vec<(String, i64, i64)> {
            doc.timelines[0].resolved_transitions().iter().map(|t| (t.transition.id.clone(), t.outgoing.src_in_frame, t.incoming.src_in_frame)).collect()
        };

        let (mut doc, store) = setup();
        cut_words(&mut doc, &store, "念错了", "~~念错了~~");
        let r = resolved(&doc);
        assert_eq!(r.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), ["t1", "t2"]);
        assert_eq!(r[0].2, 45, "转场仍在原来的切点");
        assert_eq!(doc.timelines[0].transitions.len(), 2);

        // 中间一段整段删掉：两侧不再是原来的两个片段，转场随之删除
        let (mut doc, store) = setup();
        apply_segment_plan(&mut doc, &store, None, None, Some(&["s1".into()]), None, false, true, 60, true, false).unwrap();
        assert!(doc.timelines[0].transitions.is_empty());
    }

    #[test]
    fn recut_keeps_detached_audio_in_sync_with_its_volume_animation() {
        let (mut doc, store) = seed_demo_project_and_store();
        let v = &mut doc.timelines[0].items[0];
        *v = clip_ops::apply_speed_curve(v, &[(0.0, 1.0), (1.0, 2.0)]);
        v.audio_detached = true;
        v.link_group = Some("g".into());
        let mut a = v.clone();
        a.id = "audio".into();
        a.kind = ClipKind::Audio;
        a.track_id = "A1".into();
        a.audio_detached = false;
        clip_ops::set_prop_keyframes(&mut a, "volume", &[(0, 0.2, "linear".into()), (300, 1.0, "linear".into())]).unwrap();
        doc.timelines[0].items.push(a.clone());
        cut_words(&mut doc, &store, "念错了", "~~念错了~~");
        for v in speech_clips(&doc) {
            let n = doc.timelines[0].items.iter().find(|i| i.kind == ClipKind::Audio && i.link_group == v.link_group).unwrap();
            assert_eq!((n.start_frame, n.duration_in_frames, n.src_in_frame), (v.start_frame, v.duration_in_frames, v.src_in_frame));
            for f in (0..n.duration_in_frames).step_by(5) {
                assert!((SpeedMap::new(n).src_offset(f as f64) - SpeedMap::new(&v).src_offset(f as f64)).abs() < 1e-6, "声画同速");
                let src = n.src_in_frame as f64 + SpeedMap::new(n).src_offset(f as f64);
                let want = opencut_core::VolumeEnvelope::new(&a).at(SpeedMap::new(&a).local_at(src - a.src_in_frame as f64) as f32);
                assert!((opencut_core::VolumeEnvelope::new(n).at(f as f32) - want).abs() < 0.02);
            }
        }
    }

    #[test]
    fn apply_script_rejects_fabricated_words() {
        let (mut doc, store) = seed_demo_project_and_store();
        let built = build_timeline_script(&doc, &doc.timelines[0], &store, None, false).unwrap();
        let bad_md = built.markdown.replace("大家好", "瞎编的台词");
        let err = apply_timeline_script(&mut doc, &store, &bad_md, None, false, true, 60, true, true)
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
            link_group: None,
            audio_detached: false,
            preserve_pitch: true,
            reversed_from: None,
            caption_source: None,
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
        apply_timeline_script(&mut doc, &store, &edited, None, false, true, 60, true, true).unwrap();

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
        let clip = &mut doc.timelines[0].items[0];
        clip.transform = opencut_core::apply_zoom_preset(&clip.transform, "slow-zoom-in", 480, 0.5, (0.5, 0.5)).unwrap();
        let old = speech_clips(&doc);
        // 口播后面接一张图片，切点有转场
        doc.timelines[0].items.push(overlay("outro", "V1", ClipKind::Image, 480, 60, None));
        doc.timelines[0].transitions.push(opencut_core::TransitionItem { id: "t".into(), r#type: "crossfade".into(), duration_in_frames: 10, outgoing_item_id: "clip_main".into(), incoming_item_id: "outro".into(), track_id: "V1".into(), enabled: true });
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
            caller: Default::default(),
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
        let speech: Vec<TimelineItem> = speech_clips(&doc).into_iter().filter(|c| c.kind == ClipKind::Video).collect();
        assert_animation_follows_content(&old, &speech);
        let t = tl.resolved_transitions();
        assert_eq!((t.len(), t[0].outgoing.id.as_str(), t[0].cut_frame), (1, speech[1].id.as_str(), 480 - 84), "转场跟到后半段的结尾");
        let broll = tl.items.iter().find(|i| i.id == "broll").unwrap();
        assert_eq!(broll.start_frame, 300 - 84, "B-Roll 跟随后半段口播前移");
        let music = tl.items.iter().find(|i| i.id == "music").unwrap();
        assert_eq!(music.start_frame + music.duration_in_frames, 480 - 84, "背景音乐结尾跟随口播结尾");

        let caps: Vec<&TimelineItem> = tl.items.iter().filter(|i| i.track_id == "C1").collect();
        assert!(caps.len() >= 2, "应按词级时间戳重建字幕，而不是只用 cue");
        assert!(caps.iter().all(|c| !c.text.as_deref().unwrap_or("").contains("念错")));
        assert!(caps.iter().any(|c| c.text.as_deref().unwrap_or("").contains("干货")));
    }

    #[test]
    fn tiered_pause_rule_keeps_rhythm_hierarchy() {
        let rule = parse_pause_rule(Some("compress:300"), None).unwrap();
        assert_eq!(rule, PauseRule::Tiered { base_ms: 300, sentence_max_ms: 510 });
        // 比下限短的停顿不动
        assert_eq!(rule.target_ms(120, PauseKind::Intra), 120);
        // 同样 1.5s 的原停顿：句内 < 短语间 < 句间
        let intra = rule.target_ms(1500, PauseKind::Intra);
        let phrase = rule.target_ms(1500, PauseKind::Phrase);
        let sentence = rule.target_ms(1500, PauseKind::Sentence);
        assert!(intra < phrase && phrase < sentence, "{intra} {phrase} {sentence}");
        assert!(sentence <= 510 && intra <= 240);
        // 同类型里更长的原停顿压缩后不短于更短的
        assert!(rule.target_ms(700, PauseKind::Sentence) <= rule.target_ms(1000, PauseKind::Sentence));
        // 统一封顶语义保留
        assert_eq!(parse_pause_rule(Some("max:400"), None), Some(PauseRule::Cap(400)));
        assert_eq!(parse_pause_rule(None, Some(0.35)), Some(PauseRule::Cap(350)));
        assert_eq!(
            parse_pause_rule(Some("range:250-700"), None),
            Some(PauseRule::Tiered { base_ms: 250, sentence_max_ms: 700 })
        );
        assert_eq!(pause_kind("干货。", false), PauseKind::Sentence);
        assert_eq!(pause_kind("然后，", false), PauseKind::Phrase);
        assert_eq!(pause_kind("我们", false), PauseKind::Intra);
        assert_eq!(pause_kind("我们", true), PauseKind::Sentence);
    }

    #[test]
    fn inline_struck_short_word_between_kept_words_is_really_removed() {
        let (mut doc, store) = seed_demo_project_and_store();
        // 把「好」改成 120ms 的短字（中文单字常见时长），前后都没有停顿
        let key = "transcript:v2:asset_demo_1";
        let mut tr: LocalTranscribeResponse =
            serde_json::from_str(&store.get_kv(key).unwrap().unwrap()).unwrap();
        tr.segments[0].words[1] = TranscriptWord { text: "好".into(), start_ms: 700, end_ms: 820 };
        tr.segments[0].words[2] = TranscriptWord { text: "欢迎".into(), start_ms: 820, end_ms: 1500 };
        store.set_kv(key, &serde_json::to_string(&tr).unwrap()).unwrap();
        let built = build_timeline_script(&doc, &doc.timelines[0], &store, None, false).unwrap();
        let edited = built.markdown.replace("[s1] 大家好欢迎来到 OpenCut。", "[s1] 大家~~好~~欢迎来到 OpenCut。");
        assert_ne!(edited, built.markdown, "测试脚本格式需与 read_script 输出一致");
        apply_timeline_script(&mut doc, &store, &edited, None, false, true, 60, true, true).unwrap();
        let after = build_timeline_script(&doc, &doc.timelines[0], &store, None, false).unwrap();
        assert!(!after.markdown.contains("大家好"), "被删的「好」不应回到成片:\n{}", after.markdown);
        assert!(after.markdown.contains("欢迎来到"), "{}", after.markdown);
    }

    #[test]
    fn script_stamp_does_not_depend_on_showing_pauses() {
        let (doc, store) = seed_demo_project_and_store();
        let stamp = |silence| build_timeline_script(&doc, &doc.timelines[0], &store, None, silence).unwrap().stamp;
        assert_eq!(stamp(true), stamp(false));
    }

    #[test]
    fn validate_reports_cuts_inside_speech_and_measures_pauses() {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let wav = std::env::temp_dir().join(format!("opencut_cutq_{id}.wav"));
        // 发音段 0.5~1.5s / 2.5~3.5s / 4.5~5.5s（正弦），其余为 -60dB 底噪
        let expr = r"if(lt(mod(t\,2)\,0.5)+gte(mod(t\,2)\,1.5)\,0.001*(random(0)-0.5)\,0.5*sin(2*PI*300*t))";
        let ok = std::process::Command::new(opencut_media_io::resolve_ffmpeg_bin())
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", &format!("aevalsrc={expr}:s=48000:d=6")])
            .arg(&wav)
            .status()
            .unwrap();
        assert!(ok.success());

        let store = ProjectStore::open_in_memory().unwrap();
        let mut doc = ProjectDoc::new("切点质检");
        doc.assets.push(MediaAsset {
            id: "a".into(),
            name: "tone.wav".into(),
            kind: MediaKind::Audio,
            src: wav.to_string_lossy().to_string(),
            original_file_path: Some(wav.to_string_lossy().to_string()),
            duration_sec: Some(6.0),
            width: None,
            height: None,
            fps: None,
            source_content_hash: None,
        });
        let mk = |cid: &str, start: i64, dur: i64, src_in: i64| TimelineItem {
            id: cid.into(),
            kind: ClipKind::Audio,
            track_id: "A1".into(),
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
        };
        let codes_of = |report: &Value| -> Vec<String> {
            report["issues"].as_array().unwrap().iter().filter_map(|i| i["code"].as_str().map(str::to_string)).collect()
        };

        // 场景 1：c2 在 3.3s 截断，发音 3.5s 结束 → 300ms 内有静音，可吸附修复
        let tl = &mut doc.timelines[0];
        tl.fps = 30;
        tl.items.push(mk("c1", 0, 36, 12)); // 源 0.4~1.6s：首尾都在静音里
        tl.items.push(mk("c2", 36, 27, 72)); // 源 2.4~3.3s：结尾切在发音中
        tl.items.push(mk("c3", 63, 36, 132)); // 源 4.4~5.6s
        let report = validate_active_timeline(&doc, &doc.timelines[0], &store);
        let stats = &report["audioCutStats"];
        assert_eq!(stats["cutsChecked"], 2, "{report}");
        assert_eq!(stats["cutsInSpeech"], 1, "{report}");
        assert_eq!(stats["cutsInConnectedSpeech"], 0, "{report}");
        assert!(codes_of(&report).contains(&"CUT_IN_SPEECH".to_string()));

        // 修复一次就干净；再修时间轴不变
        let mut fixed = doc.clone();
        refine_timeline_cuts(&mut fixed, &store, Some("A1"), false, true).unwrap();
        let after = validate_active_timeline(&fixed, &fixed.timelines[0], &store);
        assert_eq!(after["audioCutStats"]["cutsInSpeech"], 0, "{after}");
        let spans = |d: &ProjectDoc| {
            let mut v: Vec<_> = d.timelines[0].items.iter().map(|i| (i.start_frame, i.duration_in_frames, i.src_in_frame)).collect();
            v.sort_unstable();
            v
        };
        let once = spans(&fixed);
        assert_eq!((once[0], once[2].2), ((0, 36, 12), 132), "干净的切点不动");
        refine_timeline_cuts(&mut fixed, &store, Some("A1"), false, true).unwrap();
        assert_eq!(spans(&fixed), once);

        // 场景 2：c2 在 3.0s 截断，之后 500ms 都在发音 → 连读，需改剪辑决策
        let tl = &mut doc.timelines[0];
        tl.items.retain(|i| i.id == "c1");
        tl.items.push(mk("c2", 36, 18, 72));
        tl.items.push(mk("c3", 54, 36, 132));
        let report2 = validate_active_timeline(&doc, &doc.timelines[0], &store);
        assert_eq!(report2["audioCutStats"]["cutsInConnectedSpeech"], 1, "{report2}");
        assert!(codes_of(&report2).contains(&"CUT_IN_CONNECTED_SPEECH".to_string()));
        // 正常切点两侧各约 100ms 静音
        let p50 = stats["pauseMsP50"].as_u64().unwrap();
        assert!((160..=240).contains(&p50), "正常切点停顿应约 200ms，实际 {p50}");
        let _ = std::fs::remove_file(&wav);
    }

    #[test]
    fn set_transition_and_lut_tools() {
        use crate::tools::handle_tool_call;
        use crate::McpServerState;
        use std::sync::{Arc, Mutex};

        let (mut doc, store) = seed_demo_project_and_store();
        // 把主片段切成首尾相接的两段：0..240 与 240..480
        let mut second = doc.timelines[0].items[0].clone();
        second.id = "clip_b".into();
        second.start_frame = 240;
        second.duration_in_frames = 240;
        second.src_in_frame = 240;
        doc.timelines[0].items[0].duration_in_frames = 240;
        doc.timelines[0].items.push(second);
        let store = Arc::new(store);
        let saved = store.save_project(doc, None).unwrap();
        let (tx, _rx) = tokio::sync::broadcast::channel(4);
        let state = McpServerState {
            store: Arc::clone(&store),
            compositor: Arc::new(Mutex::new(None)),
            token: "t".into(),
            skills_dir: std::env::temp_dir(),
            bound_port: Arc::new(Mutex::new(0)),
            active_project_id: Arc::new(Mutex::new(Some(saved.id.clone()))),
            caller: Default::default(),
            change_tx: tx,
        };
        let call = |name: &str, args: Value| handle_tool_call(&state, name, &args);

        let res = call("set_transition", serde_json::json!({ "outgoingItemId": "clip_main", "type": "dip-black", "durationSec": 0.6 }));
        assert!(res.get("isError").is_none(), "{res}");
        let tl = store.load_project(&saved.id).unwrap().unwrap().timelines[0].clone();
        let resolved = tl.resolved_transitions();
        assert_eq!(resolved.len(), 1);
        assert_eq!((resolved[0].start_frame, resolved[0].end_frame), (231, 249));

        // 不相邻 / 非法类型应报错
        assert!(call("set_transition", serde_json::json!({ "outgoingItemId": "clip_b", "type": "crossfade" })).get("isError").is_some());
        assert!(call("set_transition", serde_json::json!({ "outgoingItemId": "clip_main", "type": "spin" })).get("isError").is_some());

        // 移除
        call("set_transition", serde_json::json!({ "outgoingItemId": "clip_main", "type": "none" }));
        assert!(store.load_project(&saved.id).unwrap().unwrap().timelines[0].transitions.is_empty());

        // LUT：不存在的文件报错；存在则写入，null 移除
        assert!(call("update_clip", serde_json::json!({ "itemId": "clip_main", "lutPath": "/no/such.cube" })).get("isError").is_some());
        let lut = std::env::temp_dir().join(format!("opencut_lut_{}.cube", uuid::Uuid::new_v4().simple()));
        std::fs::write(&lut, "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();
        let res = call("update_clip", serde_json::json!({ "itemId": "clip_main", "lutPath": lut.to_string_lossy(), "lutStrength": 0.6 }));
        assert!(res.get("isError").is_none(), "{res}");
        let item = store.load_project(&saved.id).unwrap().unwrap().timelines[0].items[0].clone();
        assert_eq!(item.filters.lut_path.as_deref(), Some(lut.to_string_lossy().as_ref()));
        assert!((item.filters.lut_strength - 0.6).abs() < 1e-6);
        call("update_clip", serde_json::json!({ "itemId": "clip_main", "lutPath": null }));
        assert!(store.load_project(&saved.id).unwrap().unwrap().timelines[0].items[0].filters.lut_path.is_none());
        let _ = std::fs::remove_file(&lut);
    }

    #[test]
    fn apply_zoom_alternates_on_jump_cuts_and_split_keeps_animation() {
        use crate::tools::handle_tool_call;
        use crate::McpServerState;
        use std::sync::{Arc, Mutex};

        let (mut doc, store) = seed_demo_project_and_store();
        let base = doc.timelines[0].items[0].clone();
        doc.timelines[0].items.clear();
        // c1→c2 源连续（原地切分），c2→c3、c3→c4 为跳剪
        for (id, start, src) in [("c1", 0, 0), ("c2", 100, 100), ("c3", 200, 260), ("c4", 300, 400)] {
            let mut c = base.clone();
            c.id = id.into();
            c.start_frame = start;
            c.duration_in_frames = 100;
            c.src_in_frame = src;
            doc.timelines[0].items.push(c);
        }
        let store = Arc::new(store);
        let saved = store.save_project(doc, None).unwrap();
        let (tx, _rx) = tokio::sync::broadcast::channel(4);
        let state = McpServerState {
            store: Arc::clone(&store),
            compositor: Arc::new(Mutex::new(None)),
            token: "t".into(),
            skills_dir: std::env::temp_dir(),
            bound_port: Arc::new(Mutex::new(0)),
            active_project_id: Arc::new(Mutex::new(Some(saved.id.clone()))),
            caller: Default::default(),
            change_tx: tx,
        };
        let call = |name: &str, args: Value| handle_tool_call(&state, name, &args);
        let scale_of = |id: &str| {
            let d = store.load_project(&saved.id).unwrap().unwrap();
            d.timelines[0].items.iter().find(|i| i.id == id).unwrap().transform.scale_x
        };

        let res = call("apply_zoom", serde_json::json!({ "preset": "punch-in", "jumpCuts": true }));
        assert!(res.get("isError").is_none(), "{res}");
        assert_eq!(scale_of("c1"), 1.0);
        assert_eq!(scale_of("c2"), 1.0, "源连续的原地切分沿用前一段状态");
        assert!((scale_of("c3") - 1.12).abs() < 1e-5, "第一个跳剪后推近");
        assert_eq!(scale_of("c4"), 1.0, "下一个跳剪恢复原尺寸");

        // 缓推后在中间拆分：两侧在拆分点画面连续
        call("apply_zoom", serde_json::json!({ "preset": "slow-zoom-in", "itemIds": ["c1"] }));
        let before = store.load_project(&saved.id).unwrap().unwrap().timelines[0].items[0].transform.at(40.0);
        let res = call("split_clip", serde_json::json!({ "itemId": "c1", "splitFrame": 40 }));
        assert!(res.get("isError").is_none(), "{res}");
        let d = store.load_project(&saved.id).unwrap().unwrap();
        let left = d.timelines[0].items.iter().find(|i| i.id == "c1").unwrap();
        let right = d.timelines[0].items.iter().find(|i| i.start_frame == 40).unwrap();
        assert!((left.transform.at(40.0).scale_x - before.scale_x).abs() < 1e-5);
        assert!((right.transform.at(0.0).scale_x - before.scale_x).abs() < 1e-5);
        assert!(call("apply_zoom", serde_json::json!({ "preset": "spin", "itemIds": ["c1"] })).get("isError").is_some());
    }

    #[test]
    fn background_music_loops_ducks_and_loudness_normalizes() {
        use crate::tools::handle_tool_call;
        use crate::McpServerState;
        use std::sync::{Arc, Mutex};

        let id = uuid::Uuid::new_v4().simple().to_string();
        let synth = |name: &str, expr: &str, dur: u32| {
            let p = std::env::temp_dir().join(format!("opencut_bgm_{id}_{name}.wav"));
            let ok = std::process::Command::new(opencut_media_io::resolve_ffmpeg_bin())
                .args(["-v", "error", "-y", "-f", "lavfi", "-i", &format!("{expr}:duration={dur}"), "-ac", "2"])
                .arg(&p)
                .status()
                .unwrap();
            assert!(ok.success());
            p
        };
        let speech = synth("speech", "sine=frequency=300", 10);
        let music = synth("music", "sine=frequency=800", 4);

        let mut doc = ProjectDoc::new("背景音乐");
        for (aid, p, dur) in [("speech", &speech, 10.0), ("music", &music, 4.0)] {
            doc.assets.push(MediaAsset {
                id: aid.into(),
                name: format!("{aid}.wav"),
                kind: MediaKind::Audio,
                src: p.to_string_lossy().to_string(),
                original_file_path: Some(p.to_string_lossy().to_string()),
                duration_sec: Some(dur),
                width: None,
                height: None,
                fps: None,
                source_content_hash: None,
            });
        }
        doc.timelines[0].fps = 30;
        doc.timelines[0].items.push(TimelineItem {
            id: "voice".into(),
            kind: ClipKind::Audio,
            track_id: "A1".into(),
            start_frame: 0,
            duration_in_frames: 300,
            src_in_frame: 0,
            playback_rate: 1.0,
            source_asset_id: Some("speech".into()),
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
        });
        let store = Arc::new(ProjectStore::open_in_memory().unwrap());
        let saved = store.save_project(doc, None).unwrap();
        let (tx, _rx) = tokio::sync::broadcast::channel(4);
        let state = McpServerState {
            store: Arc::clone(&store),
            compositor: Arc::new(Mutex::new(None)),
            token: "t".into(),
            skills_dir: std::env::temp_dir(),
            bound_port: Arc::new(Mutex::new(0)),
            active_project_id: Arc::new(Mutex::new(Some(saved.id.clone()))),
            caller: Default::default(),
            change_tx: tx,
        };
        let call = |name: &str, args: Value| handle_tool_call(&state, name, &args);

        let res = call("add_background_music", serde_json::json!({ "assetId": "music" }));
        assert!(res.get("isError").is_none(), "{res}");
        let tl = store.load_project(&saved.id).unwrap().unwrap().timelines[0].clone();
        let mut bgm: Vec<&TimelineItem> = tl.items.iter().filter(|i| i.source_asset_id.as_deref() == Some("music")).collect();
        bgm.sort_by_key(|i| i.start_frame);
        assert_eq!(bgm.iter().map(|i| i.duration_in_frames).collect::<Vec<_>>(), vec![120, 120, 60], "4s 素材循环铺满 10s");
        assert_eq!(bgm[0].track_id, "A2", "选中空闲的音频轨");
        assert!(bgm[0].fade_in_frames > 0 && bgm[2].fade_out_frames > 0);
        assert!(tl.tracks["A2"].ducking);

        let res = call("normalize_loudness", serde_json::json!({}));
        assert!(res.get("isError").is_none(), "{res}");
        let tl = store.load_project(&saved.id).unwrap().unwrap().timelines[0].clone();
        let voice = tl.items.iter().find(|i| i.id == "voice").unwrap();
        let measured = opencut_media_io::measure_integrated_loudness(&speech).unwrap();
        let expected = 10f64.powf((-16.0 - measured) / 20.0) as f32;
        assert!((voice.volume - expected).abs() < 1e-3, "人声音量应把响度调到 -16 LUFS: {} vs {expected}", voice.volume);
        let music_vol = tl.items.iter().find(|i| i.source_asset_id.as_deref() == Some("music")).unwrap().volume;
        assert!(music_vol < voice.volume, "闪避轨（背景音乐）按 -28 LUFS 更低");

        assert!(call("set_track_ducking", serde_json::json!({ "trackId": "V1", "enabled": true })).get("isError").is_some());
        let _ = std::fs::remove_file(&speech);
        let _ = std::fs::remove_file(&music);
    }

    #[test]
    fn clean_script_follows_the_pacing_preference_unless_told_otherwise() {
        use crate::tools::handle_tool_call;
        use crate::McpServerState;
        use std::sync::{Arc, Mutex};
        let (doc, store) = seed_demo_project_and_store();
        let store = Arc::new(store);
        let saved = store.save_project(doc, None).unwrap();
        let (tx, _rx) = tokio::sync::broadcast::channel(4);
        let state = McpServerState {
            store: Arc::clone(&store),
            compositor: Arc::new(Mutex::new(None)),
            token: "t".into(),
            skills_dir: std::env::temp_dir(),
            bound_port: Arc::new(Mutex::new(0)),
            active_project_id: Arc::new(Mutex::new(Some(saved.id.clone()))),
            caller: Default::default(),
            change_tx: tx,
        };
        let longest = |args: Value| {
            let res = handle_tool_call(&state, "clean_script", &args);
            assert!(res.get("isError").is_none(), "{res}");
            let body: Value = serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
            body["pauseRule"]["intraMs"][1].as_u64()
        };
        crate::pacing::save(&store, "relaxed").unwrap();
        assert_eq!(longest(serde_json::json!({})), Some(240));
        crate::pacing::save(&store, "tight").unwrap();
        assert_eq!(longest(serde_json::json!({ "only": "silence" })), Some(96));
        assert_eq!(longest(serde_json::json!({ "silence": "compress:200" })), Some(160), "本次明确指定的优先");
        assert_eq!(longest(serde_json::json!({ "only": "fillers" })), None, "只删语气词时不动停顿");
    }

    #[test]
    fn set_caption_style_tool_applies_preset_and_overrides() {
        use crate::tools::handle_tool_call;
        use crate::McpServerState;
        use std::sync::{Arc, Mutex};
        let (doc, store) = seed_demo_project_and_store();
        let store = Arc::new(store);
        let saved = store.save_project(doc, None).unwrap();
        let (tx, _rx) = tokio::sync::broadcast::channel(4);
        let state = McpServerState {
            store: Arc::clone(&store),
            compositor: Arc::new(Mutex::new(None)),
            token: "t".into(),
            skills_dir: std::env::temp_dir(),
            bound_port: Arc::new(Mutex::new(0)),
            active_project_id: Arc::new(Mutex::new(Some(saved.id.clone()))),
            caller: Default::default(),
            change_tx: tx,
        };
        let res = handle_tool_call(&state, "set_caption_style", &serde_json::json!({ "preset": "big-center", "color": "#FFD400", "background": null }));
        assert!(res.get("isError").is_none(), "{res}");
        let style = store.load_project(&saved.id).unwrap().unwrap().timelines[0].caption_style.clone();
        assert_eq!((style.preset.as_str(), style.color.as_str()), ("big-center", "#FFD400"));
        assert!((style.position_y - 0.72).abs() < 1e-6 && style.background.is_none());
        assert!(handle_tool_call(&state, "set_caption_style", &serde_json::json!({ "color": "yellow" })).get("isError").is_some());
        assert!(handle_tool_call(&state, "set_caption_style", &serde_json::json!({ "preset": "comic" })).get("isError").is_some());
    }

    #[test]
    fn find_highlights_and_create_highlight_timeline_tools() {
        use crate::tools::handle_tool_call;
        use crate::McpServerState;
        use std::sync::{Arc, Mutex};
        let (doc, store) = seed_demo_project_and_store();
        let store = Arc::new(store);
        let saved = store.save_project(doc, None).unwrap();
        let (tx, _rx) = tokio::sync::broadcast::channel(4);
        let state = McpServerState {
            store: Arc::clone(&store),
            compositor: Arc::new(Mutex::new(None)),
            token: "t".into(),
            skills_dir: std::env::temp_dir(),
            bound_port: Arc::new(Mutex::new(0)),
            active_project_id: Arc::new(Mutex::new(Some(saved.id.clone()))),
            caller: Default::default(),
            change_tx: tx,
        };
        let res = handle_tool_call(&state, "find_highlights", &serde_json::json!({ "minSec": 2, "maxSec": 6, "count": 2 }));
        assert!(res.get("isError").is_none(), "{res}");
        let body: Value = serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
        let cands = body["candidates"].as_array().unwrap();
        assert!(!cands.is_empty());
        assert!(cands[0]["text"].as_str().unwrap().contains("干货") || cands[0]["text"].as_str().unwrap().contains("欢迎"));

        let res = handle_tool_call(&state, "create_highlight_timeline", &serde_json::json!({ "startSec": 9.0, "endSec": 13.0, "name": "干货切片" }));
        assert!(res.get("isError").is_none(), "{res}");
        let doc = store.load_project(&saved.id).unwrap().unwrap();
        assert_eq!(doc.timelines.len(), 2);
        let tl = doc.timelines.iter().find(|t| t.id == doc.active_timeline_id).unwrap();
        assert_eq!(tl.name, "干货切片");
        let clip = tl.items.iter().find(|i| i.kind == ClipKind::Video).unwrap();
        assert!((clip.src_in_frame - 270).abs() <= 2, "src_in {}", clip.src_in_frame);
        assert!(tl.items.iter().any(|i| i.track_id == "C1" && i.text.as_deref().unwrap_or("").contains("干货")));
        // 原时间轴保持不变
        assert_eq!(doc.timelines[0].items.len(), 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn diarize_tool_labels_transcript_segments() {
        use crate::tools::handle_tool_call;
        use crate::McpServerState;
        use std::sync::{Arc, Mutex};
        let dir = std::env::temp_dir().join(format!("opencut_diar_tool_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let lines = ["大家好，欢迎收听今天的访谈。", "谢谢邀请，很高兴来到这里。", "先介绍一下你最近的工作吧。", "最近主要在做视频剪辑工具。", "这个方向有什么难点？", "难点是让自动剪辑听起来自然。"];
        let voices = ["Eddy (中文（中国大陆）)", "Flo (中文（中国大陆）)"];
        let mut list = String::new();
        for (i, line) in lines.iter().enumerate() {
            let f = dir.join(format!("{i}.aiff"));
            assert!(std::process::Command::new("say").args(["-v", voices[i % 2], "-o"]).arg(&f).arg(line).status().unwrap().success());
            list.push_str(&format!("file '{}'\nfile '{}'\n", f.display(), dir.join("gap.wav").display()));
        }
        assert!(std::process::Command::new(opencut_media_io::resolve_ffmpeg_bin())
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "anullsrc=r=22050:cl=mono", "-t", "0.6"])
            .arg(dir.join("gap.wav")).status().unwrap().success());
        std::fs::write(dir.join("list.txt"), list).unwrap();
        let wav = dir.join("dialog.wav");
        assert!(std::process::Command::new(opencut_media_io::resolve_ffmpeg_bin())
            .args(["-v", "error", "-y", "-f", "concat", "-safe", "0", "-i"]).arg(dir.join("list.txt"))
            .args(["-ar", "16000", "-ac", "1"]).arg(&wav).status().unwrap().success());
        // 用各句实际时长构造逐字稿分段
        let mut segments = Vec::new();
        let mut t = 0u64;
        for (i, line) in lines.iter().enumerate() {
            let d = (opencut_media_io::probe_media_file(&dir.join(format!("{i}.aiff"))).unwrap().duration_sec.unwrap() * 1000.0) as u64;
            segments.push(TranscriptSegment { id: format!("s{i}"), start_ms: t, end_ms: t + d, text: line.to_string(), words: vec![] });
            t += d + 600;
        }
        let store = Arc::new(ProjectStore::open_in_memory().unwrap());
        let mut doc = ProjectDoc::new("访谈");
        doc.assets.push(MediaAsset { id: "a".into(), name: "dialog.wav".into(), kind: MediaKind::Audio, src: wav.to_string_lossy().into(), original_file_path: Some(wav.to_string_lossy().into()), duration_sec: Some(t as f64 / 1000.0), width: None, height: None, fps: None, source_content_hash: None });
        doc.timelines[0].items.push(TimelineItem { id: "c".into(), kind: ClipKind::Audio, track_id: "A1".into(), start_frame: 0, duration_in_frames: (t as f64 / 1000.0 * 30.0) as i64, src_in_frame: 0, playback_rate: 1.0, source_asset_id: Some("a".into()), text: None, transform: ClipTransform::default(), filters: ClipFilters::default(), volume: 1.0, fade_in_frames: 0, fade_out_frames: 0, disabled: false, label: None, link_group: None, audio_detached: false, preserve_pitch: true, reversed_from: None, caption_source: None });
        let tr = LocalTranscribeResponse { used_backend: "test".into(), model_path: "mock".into(), segments, cues: vec![] };
        store.set_kv("transcript:v2:a", &serde_json::to_string(&tr).unwrap()).unwrap();
        let saved = store.save_project(doc, None).unwrap();
        let (tx, _rx) = tokio::sync::broadcast::channel(4);
        let state = McpServerState { store: Arc::clone(&store), compositor: Arc::new(Mutex::new(None)), token: "t".into(), skills_dir: std::env::temp_dir(), bound_port: Arc::new(Mutex::new(0)), active_project_id: Arc::new(Mutex::new(Some(saved.id.clone()))), caller: Default::default(), change_tx: tx };

        let res = handle_tool_call(&state, "diarize_speakers", &serde_json::json!({ "numSpeakers": 2 }));
        assert!(res.get("isError").is_none(), "{res}");
        let res = handle_tool_call(&state, "read_transcript", &serde_json::json!({}));
        let body: Value = serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
        let who: Vec<String> = body["segments"].as_array().unwrap().iter().map(|s| s["speaker"].as_str().unwrap_or("").to_string()).collect();
        assert_eq!(who, vec!["S1", "S2", "S1", "S2", "S1", "S2"], "交替的两个声音应被正确标注");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reframe_timeline_tool_follows_cached_face_track() {
        use crate::tools::handle_tool_call;
        use crate::McpServerState;
        use opencut_media_io::{FaceBox, FaceSample};
        use std::sync::{Arc, Mutex};
        let id = uuid::Uuid::new_v4().simple().to_string();
        let src = std::env::temp_dir().join(format!("opencut_reframe_{id}.mp4"));
        assert!(std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=30:d=20", "-pix_fmt", "yuv420p"])
            .arg(&src).status().unwrap().success());
        let store = Arc::new(ProjectStore::open_in_memory().unwrap());
        let mut doc = ProjectDoc::new("转竖屏");
        doc.assets.push(MediaAsset { id: "v".into(), name: "talk.mp4".into(), kind: MediaKind::Video, src: src.to_string_lossy().into(), original_file_path: Some(src.to_string_lossy().into()), duration_sec: Some(20.0), width: Some(1920), height: Some(1080), fps: Some(30.0), source_content_hash: None });
        let clip = |cid: &str, start: i64, src_in: i64| TimelineItem { id: cid.into(), kind: ClipKind::Video, track_id: "V1".into(), start_frame: start, duration_in_frames: 300, src_in_frame: src_in, playback_rate: 1.0, source_asset_id: Some("v".into()), text: None, transform: ClipTransform::default(), filters: ClipFilters::default(), volume: 1.0, fade_in_frames: 0, fade_out_frames: 0, disabled: false, label: None, link_group: None, audio_detached: false, preserve_pitch: true, reversed_from: None, caption_source: None };
        doc.timelines[0].items.push(clip("a", 0, 0));
        doc.timelines[0].items.push(clip("b", 300, 300));
        doc.timelines[0].transitions.push(opencut_core::TransitionItem { id: "t".into(), r#type: "crossfade".into(), duration_in_frames: 10, outgoing_item_id: "a".into(), incoming_item_id: "b".into(), track_id: "V1".into(), enabled: true });
        // 预置人脸轨迹：主讲人（宽 0.2）从左 0.25 走到右 0.75
        let track: Vec<FaceSample> = (0..10).map(|i| FaceSample { time_sec: i as f64 * 2.0, faces: vec![FaceBox { x: 0.15 + 0.055 * i as f32, y: 0.2, w: 0.2, h: 0.35 }] }).collect();
        let meta = std::fs::metadata(&src).unwrap();
        let mtime = meta.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        store.set_kv(&format!("facetrack:v1:v:{}:{}", meta.len(), mtime), &serde_json::to_string(&track).unwrap()).unwrap();
        let saved = store.save_project(doc, None).unwrap();
        let (tx, _rx) = tokio::sync::broadcast::channel(4);
        let state = McpServerState { store: Arc::clone(&store), compositor: Arc::new(Mutex::new(None)), token: "t".into(), skills_dir: std::env::temp_dir(), bound_port: Arc::new(Mutex::new(0)), active_project_id: Arc::new(Mutex::new(Some(saved.id.clone()))), caller: Default::default(), change_tx: tx };

        let res = handle_tool_call(&state, "reframe_timeline", &serde_json::json!({ "aspect": "9:16" }));
        assert!(res.get("isError").is_none(), "{res}");
        let doc = store.load_project(&saved.id).unwrap().unwrap();
        assert_eq!(doc.timelines.len(), 2);
        let tl = doc.timelines.iter().find(|t| t.id == doc.active_timeline_id).unwrap();
        assert_eq!((tl.width, tl.height), (1080, 1920));
        assert_eq!(tl.caption_style.preset, "big-center");
        let vids: Vec<&TimelineItem> = tl.items.iter().filter(|i| i.kind == ClipKind::Video).collect();
        assert!(vids.iter().all(|v| (v.transform.scale_x - 3.1605).abs() < 1e-2), "填满竖屏");
        assert!(vids.iter().all(|v| v.id != "a" && v.id != "b"), "新时间轴片段换新 ID");
        assert!(vids.iter().any(|v| v.transform.keyframes.iter().any(|k| k.prop == "x")), "人脸移动时生成跟随关键帧");
        // 第一段开头人脸在左（中心 0.25）→ 画面向右平移（x > 0）
        let first = vids.iter().min_by_key(|v| v.start_frame).unwrap();
        assert!(first.transform.at(0.0).x > 0.0);
        // 转场引用随新 ID 更新且仍有效
        assert_eq!(tl.resolved_transitions().len(), 1);
        // 原时间轴不变
        assert_eq!(doc.timelines[0].width, 1920);
        assert!(doc.timelines[0].items.iter().all(|i| i.transform.scale_x == 1.0));
        let _ = std::fs::remove_file(&src);
    }

    #[test]
    fn segment_plan_preview_keep_hook_drop_and_timed_script() {
        let store = ProjectStore::open_in_memory().unwrap();
        let mut doc = ProjectDoc::new("内容提炼测试");
        doc.assets.push(MediaAsset {
            id: "a1".into(),
            name: "live.mp4".into(),
            kind: MediaKind::Video,
            src: "live.mp4".into(),
            original_file_path: None,
            duration_sec: Some(20.0),
            width: Some(1920),
            height: Some(1080),
            fps: Some(30.0),
            source_content_hash: None,
        });
        doc.timelines[0].items.push(TimelineItem {
            id: "v1".into(),
            kind: ClipKind::Video,
            track_id: "V1".into(),
            start_frame: 0,
            duration_in_frames: 600,
            src_in_frame: 0,
            playback_rate: 1.0,
            source_asset_id: Some("a1".into()),
            text: None,
            transform: ClipTransform::default(),
            filters: ClipFilters::default(),
            volume: 1.0,
            fade_in_frames: 0,
            fade_out_frames: 0,
            disabled: false,
            label: Some("连麦原片".into()),
            link_group: None,
            audio_detached: false,
            preserve_pitch: true,
            reversed_from: None,
            caption_source: None,
        });
        let resp = LocalTranscribeResponse {
            used_backend: "test".into(),
            model_path: "test".into(),
            segments: vec![
                opencut_inference::TranscriptSegment {
                    id: "seg_1".into(),
                    start_ms: 0,
                    end_ms: 2000,
                    text: "寒暄测试。".into(),
                    words: vec![
                        TranscriptWord { text: "寒暄".into(), start_ms: 0, end_ms: 900 },
                        TranscriptWord { text: "测试。".into(), start_ms: 950, end_ms: 2000 },
                    ],
                },
                opencut_inference::TranscriptSegment {
                    id: "seg_2".into(),
                    start_ms: 4000,
                    end_ms: 7000,
                    text: "核心方法第一步。".into(),
                    words: vec![
                        TranscriptWord { text: "核心方法".into(), start_ms: 4000, end_ms: 5500 },
                        TranscriptWord { text: "第一步。".into(), start_ms: 5550, end_ms: 7000 },
                    ],
                },
                opencut_inference::TranscriptSegment {
                    id: "seg_3".into(),
                    start_ms: 9000,
                    end_ms: 12000,
                    text: "水话跑题。".into(),
                    words: vec![
                        TranscriptWord { text: "水话".into(), start_ms: 9000, end_ms: 10500 },
                        TranscriptWord { text: "跑题。".into(), start_ms: 10550, end_ms: 12000 },
                    ],
                },
                opencut_inference::TranscriptSegment {
                    id: "seg_4".into(),
                    start_ms: 14000,
                    end_ms: 16500,
                    text: "爆款金句结论。".into(),
                    words: vec![
                        TranscriptWord { text: "爆款金句".into(), start_ms: 14000, end_ms: 15200 },
                        TranscriptWord { text: "结论。".into(), start_ms: 15250, end_ms: 16500 },
                    ],
                },
            ],
            cues: vec![],
        };
        store
            .set_kv("transcript:v2:a1", &serde_json::to_string(&resp).unwrap())
            .unwrap();

        let built = build_timeline_script(&doc, &doc.timelines[0], &store, None, false).unwrap();
        assert_eq!(built.rows.len(), 4);
        let timed = render_timed_script_markdown(&built);
        assert!(timed.contains("[s1 00:00-00:02] 寒暄测试。"), "{timed}");
        assert!(timed.contains("[s4 00:14-00:17] 爆款金句结论。"), "{timed}");
        // 带时间码的 timelineMd 也能直接被 parse_script_markdown 兼容解析
        let (st, _, _, lines) = parse_script_markdown(&timed).unwrap();
        assert_eq!(st.as_deref(), Some(built.stamp.as_str()));
        assert_eq!(lines.len(), 4);

        // 干跑预览：把 s4 金句前置，保留 s2，砍掉 s1/s3，不改动工程
        let prev = apply_segment_plan(
            &mut doc,
            &store,
            None,
            Some(&built.stamp),
            Some(&["s4".into(), "s2..s3".into()]),
            Some(&["s3".into()]),
            true, // preview
            true,
            60,
            true,
            false,
        )
        .unwrap();
        assert_eq!(prev["preview"], true);
        assert_eq!(prev["keptSegmentCount"], 2);
        assert_eq!(prev["removedSegmentCount"], 2);
        assert_eq!(doc.timelines[0].items.len(), 1, "preview 不得修改原时间轴");

        // 真正落刀：s4 前置 + s2 跟进
        let applied = apply_segment_plan(
            &mut doc,
            &store,
            None,
            Some(&built.stamp),
            Some(&["s4".into(), "s2".into()]),
            None,
            false,
            true,
            60,
            true,
            false,
        )
        .unwrap();
        assert_eq!(applied["applied"], true);
        assert_eq!(applied["keptSegmentCount"], 2);
        assert_eq!(applied["removedSegmentCount"], 2);
        assert_eq!(prev["estimatedNewDurationSec"], applied["newDurationSec"], "预计时长要与实际一致");

        let after = build_timeline_script(&doc, &doc.timelines[0], &store, None, false).unwrap();
        assert_eq!(after.rows.len(), 2);
        assert!(after.rows[0].text.contains("爆款金句结论"), "金句应被前置到第 1 段");
        assert!(after.rows[1].text.contains("核心方法第一步"), "核心方法应跟在第 2 段");
    }
}
