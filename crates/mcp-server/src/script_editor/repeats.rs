//! 连读口误：「我去我去招 10 个人」这类重复，两遍之间没有停顿，按停顿下刀剪不掉。
//!
//! 两遍说的是同样的字，因此可以从第一遍的字头附近直接跳到第二遍的同一处。做法：
//! 1. 在时间轴的整帧位置里，找两边声音最像的几个接点；
//! 2. 逐个试接，用本机语音识别听一遍，听到的正好少了要删的字才采用；
//! 3. 都听不对就保留原样，不会接坏。
//!
//! 哪些重复算口误由 AI 判断：「通通」「多安静多安静」这类说法从字面上分不出来。

use super::*;
use std::f32::consts::PI;

/// 试听用的采样率（语音识别的输入格式）
const RATE: u32 = 16_000;
/// 比较声音的窗口：50 毫秒
const WINDOW: usize = 800;
/// 接点可以比第一遍字头早 / 晚多少
const BEFORE_MS: f64 = 100.0;
const AFTER_MS: f64 = 250.0;
/// 两遍语速不同，跳过的长度允许差几帧
const DRIFT_FRAMES: i64 = 4;
/// 两边声音差得比这还多，即使字听对了也能听出接痕（频谱均方差，dB）
const MAX_MISMATCH_DB: f32 = 9.0;
/// 没有语音识别可用来核对时，只接非常像的（真实录音中，低于它的接点听写全部正确）
const UNVERIFIED_MISMATCH_DB: f32 = 5.0;
const MAX_TRIES: usize = 6;
/// 试听时前后各带多少内容
const CONTEXT_WORDS: usize = 9;
const CONTEXT_MS: u64 = 4_000;

/// 听一段 16kHz 单声道声音，返回听到的文字
pub type Listen<'a> = &'a (dyn Fn(&[f32]) -> Option<String> + Sync);

/// 一处疑似口误：删掉 `[from, keep)` 这些字，后面接着的就是重说的那一遍
#[derive(Debug, Clone)]
struct Repeat {
    id: String,
    /// 播放顺序里的下标
    from: usize,
    keep: usize,
    /// 两遍一字不差、紧挨着；否则是说到一半改口重说
    exact: bool,
}

fn find_repeats(played: &[&ScriptWord]) -> Vec<Repeat> {
    let text: Vec<String> = played.iter().map(|w| norm_text(&w.text)).collect();
    let chars = |r: std::ops::Range<usize>| text[r].iter().map(|t| t.chars().count()).sum::<usize>();
    let same = |i: usize, j: usize| !text[i].is_empty() && text[i] == text[j];
    let mut out = Vec::new();
    let mut i = 0;
    while i < played.len() {
        // 重说的起点离得越远越可能是正常行文，先看近的；同样近时要求整段一致或至少两个字相同
        let hit = (i + 1..played.len().min(i + 9)).find_map(|j| {
            let one_take = played[j].template_item.id == played[i].template_item.id
                && played[j].start_ms > played[i].start_ms
                && played[j].start_ms - played[i].start_ms <= 3_000;
            if !one_take {
                return None;
            }
            let run = (0..j - i).take_while(|k| j + k < played.len() && same(i + k, j + k)).count();
            let exact = run == j - i;
            (chars(i..i + run) >= 2 && (exact || j - i <= 6)).then_some((j, exact))
        });
        let Some((keep, exact)) = hit else {
            i += 1;
            continue;
        };
        out.push(Repeat { id: format!("r{}", played[i].start_ms), from: i, keep, exact });
        i = keep;
    }
    out
}

fn join_text(words: &[&ScriptWord]) -> String {
    join_words(&words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>())
}

fn describe(r: &Repeat, played: &[&ScriptWord], fps: f64) -> Value {
    let (lo, hi) = (r.from.saturating_sub(8), (r.keep + (r.keep - r.from) + 8).min(played.len()));
    json!({
        "id": r.id,
        "sec": (played[r.from].tl_start_frame as f64 / fps * 100.0).round() / 100.0,
        "context": format!("{}【{}】{}", join_text(&played[lo..r.from]), join_text(&played[r.from..r.keep]), join_text(&played[r.keep..hi])),
        "deletes": join_text(&played[r.from..r.keep]),
        "kind": if r.exact { "exact" } else { "restart" },
    })
}

/// 列出当前时间轴里疑似的连读口误（只读）
pub fn list_repeats(doc: &ProjectDoc, store: &ProjectStore, track: Option<&str>) -> Result<Value, String> {
    let tl = active(doc)?;
    let built = build_timeline_script(doc, tl, store, track, false)?;
    let played = built.played();
    let found = find_repeats(&played);
    let fps = tl.fps.max(1) as f64;
    Ok(json!({
        "count": found.len(),
        "repeats": found.iter().map(|r| describe(r, &played, fps)).collect::<Vec<_>>(),
        "note": "【】里是会删掉的字。逐条判断是不是口误：叠词（通通、慢慢）、强调、正常行文里的重复不要删；删完后句子要通顺、意思不变。把确认是口误的 id 传给 ids。",
    }))
}

fn active(doc: &ProjectDoc) -> Result<&Timeline, String> {
    doc.timelines.iter().find(|t| t.id == doc.active_timeline_id).ok_or_else(|| "未找到活跃时间轴".to_string())
}

/// 50 毫秒窗口内 80Hz–8kHz 分频段的能量（dB）
struct Bands {
    window: Vec<f32>,
    cos: Vec<f32>,
    edges: Vec<usize>,
}

impl Bands {
    fn new() -> Self {
        let n = WINDOW as f32;
        let mut edges: Vec<usize> = (0..24).map(|k| (4.0 * 100f32.powf(k as f32 / 23.0)) as usize).collect();
        edges.dedup();
        Self {
            window: (0..WINDOW).map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / n).cos()).collect(),
            cos: (0..WINDOW).map(|i| (2.0 * PI * i as f32 / n).cos()).collect(),
            edges,
        }
    }

    fn at(&self, pcm: &[f32], center: i64) -> Option<Vec<f32>> {
        let start = usize::try_from(center - WINDOW as i64 / 2).ok()?;
        let x: Vec<f32> = pcm.get(start..start + WINDOW)?.iter().zip(&self.window).map(|(a, b)| a * b).collect();
        let power = |bin: usize| {
            let (mut re, mut im) = (0.0_f32, 0.0_f32);
            for (i, v) in x.iter().enumerate() {
                let phase = bin * i % WINDOW;
                re += v * self.cos[phase];
                im += v * self.cos[(phase + WINDOW * 3 / 4) % WINDOW];
            }
            re * re + im * im
        };
        let bands = self.edges.windows(2).map(|e| (e[0]..e[1]).map(power).sum::<f32>());
        Some(bands.map(|p| 10.0 * (p + 1e-7).log10()).collect())
    }
}

/// 一段试听范围：源声音与其中的字
struct Take {
    pcm: Vec<f32>,
    start_ms: f64,
    fps: f64,
    words: Vec<TranscriptWord>,
    /// 在 `words` 里要删的 `[from, keep)`
    from: usize,
    keep: usize,
}

impl Take {
    fn sample(&self, frame: i64) -> i64 {
        ((frame as f64 / self.fps * 1000.0 - self.start_ms) * RATE as f64 / 1000.0).round() as i64
    }

    fn text(&self, r: std::ops::Range<usize>) -> String {
        self.words[r].iter().map(|w| norm_text(&w.text)).collect()
    }

    /// 可用的接点（前段出点帧，后段入点帧，两边声音差多少），最像的在前
    fn joins(&self) -> Vec<(i64, i64, f32)> {
        let bands = Bands::new();
        let mut cache: HashMap<i64, Option<Vec<f32>>> = HashMap::new();
        let mut at = |f: i64| cache.entry(f).or_insert_with(|| bands.at(&self.pcm, self.sample(f))).clone();
        let (a, b) = (self.words[self.from].start_ms as f64, self.words[self.keep].start_ms as f64);
        let frame = |ms: f64| ms / 1000.0 * self.fps;
        let skip = frame(b - a).round() as i64;
        let mut out: Vec<(i64, i64, f32)> = Vec::new();
        for p in frame(a - BEFORE_MS).ceil() as i64..=frame(a + AFTER_MS.min(b - a)).floor() as i64 {
            let best = (skip - DRIFT_FRAMES..=skip + DRIFT_FRAMES)
                .filter(|d| *d >= 2 && self.keeps_right_words(p, p + d))
                .filter_map(|d| {
                    let (x, y) = (at(p)?, at(p + d)?);
                    let mse = x.iter().zip(&y).map(|(a, b)| (a - b).powi(2)).sum::<f32>() / x.len() as f32;
                    Some((p, p + d, mse.sqrt()))
                })
                .min_by(|x, y| x.2.total_cmp(&y.2));
            out.extend(best.filter(|j| j.2 <= MAX_MISMATCH_DB));
        }
        out.sort_by(|x, y| x.2.total_cmp(&y.2));
        out
    }

    /// 字幕与逐字稿按「听得到多少」归属每个字：接点必须让它们也正好少掉要删的字
    fn keeps_right_words(&self, p: i64, q: i64) -> bool {
        let ms = |f: i64| (f.max(0) as f64 / self.fps * 1000.0).round() as u64;
        let (lo, hi) = (self.words[0].start_ms, self.words.last().map_or(0, |w| w.end_ms));
        let heard = heard_words(&[Some((lo, ms(p))), Some((ms(q), hi))], &self.words, self.fps);
        let got: String = heard.iter().map(|h| norm_text(&self.words[h.word].text)).collect();
        got == self.expected()
    }

    fn expected(&self) -> String {
        self.text(0..self.from) + &self.text(self.keep..self.words.len())
    }

    /// 与成片混音相同的 15 毫秒交叉淡化
    fn joined(&self, p: i64, q: i64) -> Option<Vec<f32>> {
        let fade = (opencut_audio_engine::CUT_CROSSFADE_SEC * RATE as f64) as usize;
        let (p, q) = (usize::try_from(self.sample(p)).ok()?.checked_sub(fade / 2)?, usize::try_from(self.sample(q)).ok()?.checked_sub(fade / 2)?);
        let mut out = self.pcm.get(..p)?.to_vec();
        for i in 0..fade {
            let x = (i as f32 + 0.5) / fade as f32 * PI / 2.0;
            out.push(self.pcm.get(p + i)? * x.cos() + self.pcm.get(q + i)? * x.sin());
        }
        out.extend_from_slice(self.pcm.get(q + fade..)?);
        Some(out)
    }

    /// 接好后听到的是否正好少了要删的字。识别会把无关的字也听错，所以与「原声听到的」比，而不是与逐字稿比
    fn sounds_right(&self, original: &str, heard: &str) -> bool {
        let before = self.text(self.from.saturating_sub(2)..self.from);
        let deleted = self.text(self.from..self.keep);
        let after = self.text(self.keep..(self.keep * 2 - self.from + 2).min(self.words.len()));
        let spoken = format!("{before}{deleted}{after}");
        if original.contains(&spoken) {
            let short = format!("{before}{after}");
            let want = original.replacen(&spoken, &short, 1);
            return heard.contains(&short) && edit_distance(&want, heard) <= 1;
        }
        let full = self.text(0..self.words.len());
        heard.contains(&after) && !heard.contains(&format!("{deleted}{after}"))
            && edit_distance(&self.expected(), heard) <= edit_distance(&full, original)
    }

    fn solve(&self, listen: Option<Listen>) -> Result<(i64, i64), &'static str> {
        let joins = self.joins();
        let Some(best) = joins.first() else {
            return Err("两遍的读法差别太大，接起来会有明显接痕");
        };
        let original = listen.and_then(|l| l(&self.pcm)).map(|t| norm_text(&t)).filter(|t| !t.is_empty());
        let (Some(listen), Some(original)) = (listen, original) else {
            return if best.2 <= UNVERIFIED_MISMATCH_DB { Ok((best.0, best.1)) } else { Err("本机语音识别不可用，无法核对接得对不对") };
        };
        joins
            .iter()
            .take(MAX_TRIES)
            .find(|(p, q, _)| {
                self.joined(*p, *q).and_then(|pcm| listen(&pcm)).is_some_and(|t| self.sounds_right(&original, &norm_text(&t)))
            })
            .map(|(p, q, _)| (*p, *q))
            .ok_or("试接后听起来不对（吞字或仍能听到重复）")
    }
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut diag = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let up = row[j + 1];
            row[j + 1] = (up + 1).min(row[j] + 1).min(diag + (x != *y) as usize);
            diag = up;
        }
    }
    row[b.len()]
}

/// 本机语音识别；不可用时返回 `None`
pub fn local_listener() -> Option<impl Fn(&[f32]) -> Option<String> + Sync> {
    use opencut_inference::{AppleSpeechRuntime, LocalTranscribeRequest};
    AppleSpeechRuntime::status().ready.then_some(|pcm: &[f32]| {
        let path = std::env::temp_dir().join(format!("opencut_join_{}.wav", uuid::Uuid::new_v4().simple()));
        opencut_audio_engine::write_wav_i16(&path, pcm, RATE, 1).ok()?;
        let heard = AppleSpeechRuntime::transcribe_blocking(&LocalTranscribeRequest {
            media_path: path.to_string_lossy().into(),
            language: Some("zh_CN".into()),
            model_path: None,
            max_chars_per_cue: None,
        });
        let _ = std::fs::remove_file(&path);
        Some(heard.ok()?.segments.iter().map(|s| s.text.as_str()).collect())
    })
}

/// 已核对过的接点：切在发音里是有意的，之后的切点修复与质检不再动它
fn join_key(asset: &str, fps: f64, out_frame: i64, in_frame: i64) -> String {
    format!("cutjoin:{asset}:{fps}:{out_frame}:{in_frame}")
}

pub(super) fn is_checked_join(store: &ProjectStore, asset: &str, fps: f64, out_frame: i64, in_frame: i64) -> bool {
    store.get_kv(&join_key(asset, fps, out_frame, in_frame)).ok().flatten().is_some()
}

/// 删掉 `ids` 指定的连读口误；接不好的保留原样并说明原因
pub fn remove_repeats(doc: &mut ProjectDoc, store: &ProjectStore, track: Option<&str>, ids: &[String], listen: Option<Listen>) -> Result<Value, String> {
    let sources = snap_sources_for(doc);
    let tl = active(doc)?;
    let fps = tl.fps.max(1) as f64;
    let built = build_timeline_script(doc, tl, store, track, false)?;
    let track_id = built.track_id.clone();
    let played = built.played();
    let found = find_repeats(&played);
    let mut kept: Vec<Value> = ids
        .iter()
        .filter(|id| !found.iter().any(|r| &r.id == *id))
        .map(|id| json!({ "id": id, "reason": "当前时间轴里没有这一处，请重新列出" }))
        .collect();
    let chosen: Vec<&Repeat> = found.iter().filter(|r| ids.contains(&r.id)).collect();

    let solve = |r: &Repeat| -> Result<(i64, i64), &'static str> {
        let (first, asset) = (played[r.from], &played[r.from].asset_id);
        let path = sources.get(asset).ok_or("找不到素材文件")?;
        let take = load_take(path, store, asset, first.start_ms, played[r.keep].start_ms, fps).ok_or("读不出这一段声音")?;
        let (p, q) = take.solve(listen)?;
        let clip = &first.template_item;
        let inside = p > clip.src_in_frame && q < src_out_frame(clip);
        inside.then_some((p, q)).ok_or("离片段边缘太近")
    };
    // 每处要听写几遍，几处一起做
    type Solved = Result<(i64, i64), &'static str>;
    let next = std::sync::atomic::AtomicUsize::new(0);
    let slots: Vec<std::sync::Mutex<Option<Solved>>> = chosen.iter().map(|_| Default::default()).collect();
    std::thread::scope(|s| {
        for _ in 0..chosen.len().min(4) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(r) = chosen.get(i) else { break };
                *slots[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(solve(r));
            });
        }
    });
    let solved = slots.into_iter().map(|m| m.into_inner().unwrap_or_else(|e| e.into_inner()).unwrap_or(Err("处理中断")));

    let mut cuts: HashMap<String, Vec<(i64, i64)>> = HashMap::new();
    let mut removed = Vec::new();
    for (r, res) in chosen.iter().zip(solved) {
        let mut info = describe(r, &played, fps);
        let clip = &played[r.from].template_item;
        let list = cuts.entry(clip.id.clone()).or_default();
        match res {
            // 紧挨着的两处接点不能交错
            Ok((p, q)) if list.last().is_none_or(|l| p > l.1) => {
                list.push((p, q));
                removed.push((info, clip.source_asset_id.clone().unwrap_or_default(), p, q));
            }
            other => {
                info["reason"] = json!(other.err().unwrap_or("与上一处挨得太近，删完上一处后再列一次"));
                kept.push(info);
            }
        }
    }
    let summary = |removed: &[(Value, String, i64, i64)], kept: Vec<Value>| {
        json!({
            "removedCount": removed.len(),
            "removed": removed.iter().map(|r| r.0.clone()).collect::<Vec<_>>(),
            "keptCount": kept.len(),
            "kept": kept,
            "checkedByListening": listen.is_some(),
        })
    };
    if removed.is_empty() {
        return Ok(summary(&removed, kept));
    }

    let active_id = doc.active_timeline_id.clone();
    let tl = doc.timelines.iter_mut().find(|t| t.id == active_id).ok_or("未找到活跃时间轴")?;
    let mut clips: Vec<TimelineItem> =
        tl.items.iter().filter(|i| is_speech_clip(i, &track_id) || is_still_clip(i, &track_id)).cloned().collect();
    clips.sort_by_key(|c| c.start_frame);
    let mut spans = Vec::new();
    for c in &clips {
        if is_still_clip(c, &track_id) {
            spans.push(PlannedSpan::passthrough(c, fps));
            continue;
        }
        let mut from = c.src_in_frame;
        let ends = cuts.get(&c.id).into_iter().flatten().copied().chain([(src_out_frame(c), 0)]);
        for (out, resume) in ends {
            let mut sp = PlannedSpan::passthrough(c, fps);
            sp.passthrough = false;
            let ms = |f: i64| (f.max(0) as f64 / fps * 1000.0).round() as u64;
            (sp.src_start_ms, sp.src_end_ms) = (ms(from), ms(out));
            (sp.first_word_start_ms, sp.last_word_end_ms) = (ms(from), ms(out));
            (sp.fixed_start_frame, sp.fixed_end_frame) = (Some(from), Some(out));
            sp.label = c.label.clone().unwrap_or_else(|| "口播片段".into());
            spans.push(sp);
            from = resume;
        }
    }
    let (clip_count, duration, captions) = write_spans_to_timeline(tl, store, &track_id, spans, true, true, None, None)?;
    for (_, asset, p, q) in &removed {
        store.set_kv(&join_key(asset, fps, *p, *q), "1").map_err(|e| e.to_string())?;
    }
    let mut out = summary(&removed, kept);
    out["clipCount"] = json!(clip_count);
    out["newDurationSec"] = json!(duration);
    out["syncedCaptionCount"] = json!(captions);
    Ok(out)
}

fn load_take(path: &Path, store: &ProjectStore, asset: &str, first_ms: u64, second_ms: u64, fps: f64) -> Option<Take> {
    let words: Vec<TranscriptWord> =
        flatten_response_words(&load_transcript_words(store, asset)?).into_iter().filter(|w| !norm_text(&w.text).is_empty()).collect();
    let from = words.iter().position(|w| w.start_ms == first_ms)?;
    let keep = words.iter().position(|w| w.start_ms == second_ms)?;
    if keep <= from {
        return None;
    }
    let near = |w: &TranscriptWord| w.start_ms + CONTEXT_MS >= first_ms && w.end_ms <= second_ms + CONTEXT_MS;
    let lo = (from.saturating_sub(CONTEXT_WORDS)..=from).find(|i| near(&words[*i])).unwrap_or(from);
    let last = (keep * 2 - from + CONTEXT_WORDS).min(words.len() - 1);
    let hi = (keep..=last).rev().find(|i| near(&words[*i])).unwrap_or(keep) + 1;
    let start_ms = words[lo].start_ms.saturating_sub(200) as f64;
    let end_ms = words[hi - 1].end_ms as f64 + 200.0;
    let pcm = opencut_media_io::extract_pcm_f32_range(path, RATE, 1, start_ms / 1000.0, Some((end_ms - start_ms) / 1000.0)).ok()?;
    Some(Take { pcm, start_ms, fps, words: words[lo..hi].to_vec(), from: from - lo, keep: keep - lo })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TONES: &[(char, f32)] =
        &[('搞', 300.0), ('定', 500.0), ('了', 900.0), ('我', 1400.0), ('去', 2100.0), ('招', 3000.0), ('十', 4000.0), ('个', 5200.0), ('人', 6500.0)];
    const CHAR_MS: u64 = 200;

    /// 每个字一个音高，连着说，中间没有停顿
    fn speak(text: &str) -> Vec<f32> {
        let n = (CHAR_MS * RATE as u64 / 1000) as usize;
        text.chars()
            .flat_map(|c| {
                let hz = TONES.iter().find(|t| t.0 == c).unwrap().1;
                (0..n).map(move |i| (2.0 * PI * hz * i as f32 / RATE as f32).sin() * 0.4 * (i.min(n - i) as f32 / 160.0).min(1.0))
            })
            .collect()
    }

    /// 按音高听写
    fn hear(pcm: &[f32]) -> Option<String> {
        let mut out: Vec<(char, usize)> = Vec::new();
        for frame in pcm.chunks_exact(160) {
            if frame.iter().all(|v| v.abs() < 0.05) {
                continue;
            }
            let ups = frame.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as f32 * 100.0;
            let c = TONES.iter().min_by(|a, b| (a.1 - ups).abs().total_cmp(&(b.1 - ups).abs()))?.0;
            match out.last_mut().filter(|l| l.0 == c) {
                Some(l) => l.1 += 1,
                None => out.push((c, 1)),
            }
        }
        Some(out.into_iter().filter(|(_, n)| *n >= 8).map(|(c, _)| c).collect())
    }

    fn project(text: &str) -> (ProjectDoc, ProjectStore, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!("opencut_repeat_{}.wav", uuid::Uuid::new_v4().simple()));
        opencut_audio_engine::write_wav_i16(&path, &speak(text), RATE, 1).unwrap();
        let dur = text.chars().count() as u64 * CHAR_MS;
        let words: Vec<Value> = text
            .chars()
            .enumerate()
            .map(|(k, c)| json!({ "text": c.to_string(), "startMs": k as u64 * CHAR_MS, "endMs": (k as u64 + 1) * CHAR_MS }))
            .collect();
        let store = ProjectStore::open_in_memory().unwrap();
        let tr = json!({ "usedBackend": "test", "modelPath": "", "cues": [], "segments": [{ "id": "1", "startMs": 0, "endMs": dur, "text": text, "words": words }] });
        store.set_kv("transcript:v2:a", &tr.to_string()).unwrap();
        let mut doc = ProjectDoc::new("口误");
        doc.assets = serde_json::from_value(json!([{ "id": "a", "kind": "audio", "name": "a.wav", "src": path.to_string_lossy(), "durationSec": dur as f64 / 1000.0 }])).unwrap();
        doc.timelines[0].fps = 30;
        doc.timelines[0].items = vec![serde_json::from_value(json!({
            "id": "c", "kind": "audio", "trackId": "A1", "startFrame": 0, "durationInFrames": dur as i64 * 30 / 1000, "srcInFrame": 0, "sourceAssetId": "a"
        })).unwrap()];
        (doc, store, path)
    }

    fn script(doc: &ProjectDoc, store: &ProjectStore) -> String {
        let built = build_timeline_script(doc, &doc.timelines[0], store, None, false).unwrap();
        built.played().iter().map(|w| w.text.as_str()).collect()
    }

    #[test]
    fn removes_a_run_on_repeat_and_later_passes_leave_the_join_alone() {
        let (mut doc, store, path) = project("搞定了我去我去招十个人");
        let listed = list_repeats(&doc, &store, None).unwrap();
        assert_eq!(listed["count"], 1, "{listed}");
        assert_eq!(listed["repeats"][0]["context"], "搞定了【我去】我去招十个人");
        let ids = vec![listed["repeats"][0]["id"].as_str().unwrap().to_string()];
        let res = remove_repeats(&mut doc, &store, None, &ids, Some(&hear)).unwrap();
        assert_eq!(res["removedCount"], 1, "{res}");
        assert_eq!(script(&doc, &store), "搞定了我去招十个人", "逐字稿正好少一遍");
        let frames: i64 = doc.timelines[0].items.iter().filter(|i| i.kind == ClipKind::Audio).map(|i| i.duration_in_frames).sum();
        assert!((frames - 54).abs() <= 2, "少了两个字的时长: {frames}");

        // 接点切在发音里是有意的：质检不报、修切点与再次清理都不挪它
        let report = validate_active_timeline(&doc, &doc.timelines[0], &store).to_string();
        assert!(!report.contains("CUT_IN_"), "{report}");
        let layout = |d: &ProjectDoc| {
            let mut v: Vec<(i64, i64)> = d.timelines[0].items.iter().filter(|i| i.kind == ClipKind::Audio).map(|i| (i.src_in_frame, i.duration_in_frames)).collect();
            v.sort_unstable();
            v
        };
        let before = layout(&doc);
        refine_timeline_cuts(&mut doc, &store, None, true, true).unwrap();
        assert_eq!(layout(&doc), before);
        clean_timeline_script(&mut doc, &store, None, None, Some("compress:160"), None, None, 40, true, true, true).unwrap();
        let after = layout(&doc);
        assert_eq!((after[0], after[1].0), (before[0], before[1].0), "接点不动");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn keeps_the_repeat_when_no_join_sounds_right() {
        let (mut doc, store, path) = project("搞定了我去我去招十个人");
        let before = serde_json::to_string(&doc.timelines).unwrap();
        // 无论怎么接都听成吞了字
        let deaf = |pcm: &[f32]| if pcm.len() > 34_000 { hear(pcm) } else { Some("搞定了去招十个人".into()) };
        let res = remove_repeats(&mut doc, &store, None, &["r600".into(), "r1".into()], Some(&deaf)).unwrap();
        assert_eq!((res["removedCount"].as_i64(), res["keptCount"].as_i64()), (Some(0), Some(2)), "{res}");
        assert_eq!(serde_json::to_string(&doc.timelines).unwrap(), before, "时间轴不动");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn lists_restarts_but_not_single_character_words() {
        let (doc, store, path) = project("我我去招人了我去招十个人");
        let listed = list_repeats(&doc, &store, None).unwrap();
        let kinds: Vec<&str> = listed["repeats"].as_array().unwrap().iter().map(|r| r["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["restart"], "单个叠字不列: {listed}");
        assert_eq!(listed["repeats"][0]["deletes"], "我去招人了");
        let _ = std::fs::remove_file(path);
    }
}
