//! 字幕同步：素材逐字稿 → 按时间轴上的片段（入点 / 倍速 / 变速曲线 / 复合片段）映射 → C1 字幕。
//!
//! 只替换自动生成且没被人工动过的字幕。自动字幕带 `caption_source`（素材 + 识别原文）：文字与原文不同或被停用
//! 即视为人工校对；手动添加 / 导入 SRT 的来源素材为空，一律视为人工字幕。旧工程里没有来源记录的，文字和所在时间
//! 都与逐字稿对得上才算自动字幕。人工字幕占用的时间段不再生成新字幕。
//!
//! 逐字稿跟着文件内容走：保存时记下文件指纹，原路径上的文件换了内容后，旧逐字稿（及说话人等衍生数据）不再使用。

use crate::ripple::is_caption_item;
use crate::script_editor::{flatten_response_words, load_transcript_words, rebuild_synced_captions};
use opencut_core::{ClipKind, ProjectDoc, SpeedMap, TimelineItem};
use opencut_inference::LocalTranscribeResponse;
use opencut_storage::ProjectStore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 源素材的一段在时间轴上的位置
#[derive(Debug, Clone)]
pub struct CaptionSeg {
    pub start_ms: u64,
    pub end_ms: u64,
    pub dst_frame: i64,
    /// 源时间 ↔ 片段内位置（倍速 / 变速曲线）
    map: SpeedMap,
}

pub type CaptionMapping = HashMap<String, Vec<CaptionSeg>>;

impl CaptionSeg {
    pub fn from_clip(clip: &TimelineItem, fps: f64) -> Self {
        let map = SpeedMap::new(clip);
        let ms = |src_frame: f64| (src_frame / fps * 1000.0).round().max(0.0) as u64;
        let src = clip.src_in_frame as f64;
        Self {
            start_ms: ms(src),
            end_ms: ms(src + map.src_offset(clip.duration_in_frames as f64)),
            dst_frame: clip.start_frame,
            map,
        }
    }

    /// 源时间（毫秒）→ 时间轴帧
    pub fn frame_at(&self, ms: u64, fps: f64) -> i64 {
        let src_frames = ms.saturating_sub(self.start_ms) as f64 / 1000.0 * fps;
        let local = self.map.local_at(src_frames);
        self.dst_frame + local.round() as i64
    }
}

/// 保存刚识别出来的逐字稿：先按真实声音校准每个字的时间
pub fn save_fresh_transcript(
    store: &ProjectStore,
    asset_id: &str,
    media: &std::path::Path,
    resp: &mut LocalTranscribeResponse,
) -> Result<(), String> {
    if let Some(env) = crate::cut_snap::EnergyEnvelope::load(media) {
        crate::word_timing::tighten_word_times(resp, &env);
    }
    let json = serde_json::to_string(resp).map_err(|e| e.to_string())?;
    if !media_unchanged(store, asset_id) {
        // 文件内容换过：旧内容的说话人、核对过的接点、上一份逐字稿都不再适用
        for key in [crate::highlights::speakers_key(asset_id), prev_key(asset_id), transcript_key(asset_id)] {
            store.delete_kv(&key).map_err(|e| e.to_string())?;
        }
        store.delete_kv_prefix(&format!("cutjoin:{asset_id}:")).map_err(|e| e.to_string())?;
    }
    store_transcript(store, asset_id, &json)?;
    if let Some(stamp) = MediaStamp::of(media) {
        stamp.save(store, asset_id);
    }
    Ok(())
}

pub fn transcript_key(asset_id: &str) -> String {
    format!("transcript:v2:{asset_id}")
}

fn prev_key(asset_id: &str) -> String {
    format!("transcript:prev:{asset_id}")
}

/// 转写时的源文件：之后据此判断文件内容有没有换
#[derive(Debug, Clone, Serialize, Deserialize)]
struct MediaStamp {
    path: String,
    size: u64,
    modified_ms: u64,
    fingerprint: Option<String>,
}

impl MediaStamp {
    fn quick(path: &std::path::Path) -> Option<(u64, u64)> {
        let meta = std::fs::metadata(path).ok()?;
        let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
        Some((meta.len(), modified.as_millis() as u64))
    }

    fn of(path: &std::path::Path) -> Option<Self> {
        let (size, modified_ms) = Self::quick(path)?;
        let fingerprint = opencut_media_io::file_fingerprint(path);
        Some(Self { path: path.to_string_lossy().into_owned(), size, modified_ms, fingerprint })
    }

    fn key(asset_id: &str) -> String {
        format!("transcript:media:{asset_id}")
    }

    fn load(store: &ProjectStore, asset_id: &str) -> Option<Self> {
        store.get_kv(&Self::key(asset_id)).ok().flatten().and_then(|raw| serde_json::from_str(&raw).ok())
    }

    fn save(&self, store: &ProjectStore, asset_id: &str) {
        if let Ok(raw) = serde_json::to_string(self) {
            let _ = store.set_kv(&Self::key(asset_id), &raw);
        }
    }
}

/// 素材重新链接到别的位置后，改为盯住新位置的文件：下次使用逐字稿时比对它与转写时的内容
pub fn follow_media(store: &ProjectStore, doc: &ProjectDoc) {
    for a in &doc.assets {
        let path = a.original_file_path.as_deref().unwrap_or(a.src.as_str());
        let Some(mut stamp) = MediaStamp::load(store, &a.id) else { continue };
        if stamp.path == path || !std::path::Path::new(path).is_file() {
            continue;
        }
        stamp.path = path.to_string();
        // 修改时间不算数，强制比对内容
        stamp.modified_ms = 0;
        stamp.save(store, &a.id);
    }
}

/// 转写之后源文件的内容没有变。文件不在（离线）或旧数据没有记录时视为没变
pub fn media_unchanged(store: &ProjectStore, asset_id: &str) -> bool {
    let Some(saved) = MediaStamp::load(store, asset_id) else { return true };
    let path = std::path::Path::new(&saved.path);
    match MediaStamp::quick(path) {
        None => true,
        Some(now) if now == (saved.size, saved.modified_ms) => true,
        Some((size, _)) if size != saved.size => false,
        // 只有修改时间变了（复制、同步盘）：比对内容，一致就更新记录，下次不用再读文件
        Some(_) => match MediaStamp::of(path) {
            Some(now) if now.fingerprint == saved.fingerprint => {
                now.save(store, asset_id);
                true
            }
            _ => false,
        },
    }
}

/// 素材当前可用的逐字稿（没转写过、或文件内容已换过时为 `None`）
pub fn load_transcript(store: &ProjectStore, asset_id: &str) -> Option<LocalTranscribeResponse> {
    let raw = store.get_kv(&transcript_key(asset_id)).ok().flatten()?;
    if !media_unchanged(store, asset_id) {
        return None;
    }
    serde_json::from_str(&raw).ok()
}

/// 保存素材逐字稿；旧的一份留作备份，用于识别旧工程里没有来源记录的自动字幕
pub fn store_transcript(store: &ProjectStore, asset_id: &str, json: &str) -> Result<(), String> {
    let key = transcript_key(asset_id);
    if let Ok(Some(old)) = store.get_kv(&key) {
        if old != json {
            store.set_kv(&prev_key(asset_id), &old).map_err(|e| e.to_string())?;
        }
    }
    store.set_kv(&key, json).map_err(|e| e.to_string())
}

fn normalized(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// 判断字幕是否为「自动生成且没被人工动过」
pub struct AutoCaptions {
    /// 每份逐字稿里的字在时间轴上的位置：(帧, 文字)，按时间排序
    spoken: Vec<Vec<(i64, String)>>,
    /// 判断旧字幕时允许的时间误差（帧）
    slack: i64,
}

impl AutoCaptions {
    /// `mapping`：字幕所在的（改动前的）时间轴上，各素材的片段
    pub fn load(store: &ProjectStore, mapping: &CaptionMapping, fps: f64) -> Self {
        let mut spoken = Vec::new();
        for (aid, segs) in mapping {
            let prev = store
                .get_kv(&prev_key(aid))
                .ok()
                .flatten()
                .and_then(|raw| serde_json::from_str(&raw).ok());
            for resp in [load_transcript_words(store, aid), prev].into_iter().flatten() {
                let words = flatten_response_words(&resp);
                let mut placed: Vec<(i64, String)> = Vec::new();
                for seg in segs {
                    for w in words.iter().filter(|w| w.end_ms > seg.start_ms && w.start_ms < seg.end_ms) {
                        placed.push((seg.frame_at(w.start_ms, fps), normalized(&w.text)));
                    }
                }
                placed.sort_by_key(|(f, _)| *f);
                spoken.push(placed);
                // 很早的版本直接按素材时间放字幕，没有换算到时间轴
                spoken.push(words.iter().map(|w| ((w.start_ms as f64 / 1000.0 * fps).round() as i64, normalized(&w.text))).collect());
            }
        }
        Self { spoken, slack: (0.5 * fps).round() as i64 }
    }

    pub fn is_auto(&self, item: &TimelineItem) -> bool {
        if !is_caption_item(item) || item.disabled {
            return false;
        }
        let text = item.text.as_deref().unwrap_or("");
        match &item.caption_source {
            Some(src) => !src.asset_id.is_empty() && src.text == text,
            // 旧工程：没有来源记录，这个时间说的正好是这句话的才是自动字幕
            None => {
                let t = normalized(text);
                let from = item.start_frame - self.slack;
                let to = item.start_frame + item.duration_in_frames + self.slack;
                t.chars().count() >= 2
                    && self.spoken.iter().any(|words| {
                        let near: String = words.iter().filter(|(f, _)| (from..to).contains(f)).map(|(_, w)| w.as_str()).collect();
                        near.contains(&t)
                    })
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct SyncReport {
    /// 时间轴上用到相关素材的片段数（0 = 素材还没放到时间轴）
    pub clips: usize,
    pub written: usize,
    /// 保留下来的人工字幕数（与相关片段在时间上重叠的）
    pub kept: usize,
}

/// 按活跃时间轴的当前剪辑重新生成字幕。`asset`：只处理该素材；`track`：只处理该轨道上的片段。
/// 相关素材没有逐字稿时不做任何改动
pub fn sync_captions(doc: &mut ProjectDoc, store: &ProjectStore, asset: Option<&str>, track: Option<&str>) -> Result<SyncReport, String> {
    let active_id = doc.active_timeline_id.clone();
    let tl = doc.timelines.iter().find(|t| t.id == active_id).ok_or("未找到活跃时间轴")?;
    // 展开复合片段：里面的口播也按最终播放位置生成字幕
    let flat = opencut_core::compound::flattened(doc, tl);
    let fps = flat.fps.max(1) as f64;
    let mut clips: Vec<&TimelineItem> = flat
        .items
        .iter()
        .filter(|i| {
            !i.disabled
                && matches!(i.kind, ClipKind::Video | ClipKind::Audio)
                && i.source_asset_id.is_some()
                && asset.is_none_or(|a| i.source_asset_id.as_deref() == Some(a))
                && track.is_none_or(|t| i.track_id == t || i.track_id.starts_with(&format!("{t}{}", opencut_core::compound::VIRTUAL_SEP)))
        })
        .collect();
    // 原声已分离的视频不出声，以关联的音频片段为准（J/L 剪辑时两者位置不同）
    if track.is_none() && clips.iter().any(|i| i.emits_audio()) {
        clips.retain(|i| i.emits_audio());
    }
    let mut report = SyncReport { clips: clips.len(), ..Default::default() };
    let mut mapping = CaptionMapping::new();
    for clip in &clips {
        let aid = clip.source_asset_id.clone().unwrap();
        if load_transcript_words(store, &aid).is_some_and(|r| !flatten_response_words(&r).is_empty()) {
            mapping.entry(aid).or_default().push(CaptionSeg::from_clip(clip, fps));
        }
    }
    let spans: Vec<(i64, i64)> = clips.iter().map(|c| (c.start_frame, c.start_frame + c.duration_in_frames)).collect();
    drop(clips);
    drop(flat);
    if mapping.is_empty() {
        return Ok(report);
    }

    let auto = AutoCaptions::load(store, &mapping, fps);
    let tl = doc.timelines.iter_mut().find(|t| t.id == active_id).ok_or("未找到活跃时间轴")?;
    let overlaps = |i: &TimelineItem| spans.iter().any(|(s, e)| i.start_frame < *e && i.start_frame + i.duration_in_frames > *s);
    tl.items.retain(|i| {
        let ours = match &i.caption_source {
            Some(src) => mapping.contains_key(&src.asset_id),
            None => overlaps(i),
        };
        !(ours && auto.is_auto(i))
    });
    report.kept = tl.items.iter().filter(|i| is_caption_item(i) && overlaps(i)).count();
    report.written = rebuild_synced_captions(tl, store, &mapping);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::handle_tool_call;
    use crate::McpServerState;
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};

    fn video(id: &str, asset: &str, start: i64, dur: i64, src: i64) -> Value {
        json!({ "id": id, "kind": "video", "trackId": "V1", "startFrame": start, "durationInFrames": dur, "srcInFrame": src, "sourceAssetId": asset })
    }
    fn caption(id: &str, start: i64, dur: i64, text: &str) -> Value {
        json!({ "id": id, "kind": "text", "trackId": "C1", "startFrame": start, "durationInFrames": dur, "text": text })
    }

    /// 素材 talk：1~2 秒「今天天气」，5~6 秒「我们出发」（逐字 250ms）
    fn setup(items: Vec<Value>) -> (McpServerState, String) {
        let store = Arc::new(ProjectStore::open_in_memory().unwrap());
        let mut doc = ProjectDoc::new("字幕");
        doc.assets = serde_json::from_value(json!([
            { "id": "talk", "kind": "video", "name": "talk.mp4", "src": "/t.mp4", "durationSec": 20.0 },
            { "id": "other", "kind": "video", "name": "o.mp4", "src": "/o.mp4", "durationSec": 20.0 }
        ]))
        .unwrap();
        doc.timelines[0].fps = 30;
        doc.timelines[0].items = items.into_iter().map(|v| serde_json::from_value(v).unwrap()).collect();
        let doc = store.save_project(doc, None).unwrap();
        let seg = |id: &str, start: u64, text: &str| {
            let words: Vec<Value> = text
                .chars()
                .enumerate()
                .map(|(k, c)| json!({ "text": c.to_string(), "startMs": start + k as u64 * 250, "endMs": start + (k as u64 + 1) * 250 }))
                .collect();
            json!({ "id": id, "startMs": start, "endMs": start + 1000, "text": text, "words": words })
        };
        let tr = json!({ "usedBackend": "test", "modelPath": "", "segments": [seg("1", 1000, "今天天气"), seg("2", 5000, "我们出发")], "cues": [] });
        store.set_kv("transcript:v2:talk", &tr.to_string()).unwrap();
        let (tx, _) = tokio::sync::broadcast::channel(16);
        let state = McpServerState {
            store,
            compositor: Arc::new(Mutex::new(None)),
            token: "t".into(),
            skills_dir: std::env::temp_dir(),
            bound_port: Arc::new(Mutex::new(0)),
            active_project_id: Arc::new(Mutex::new(Some(doc.id.clone()))),
            caller: Default::default(),
            change_tx: tx,
        };
        (state, doc.id)
    }

    fn call(state: &McpServerState, name: &str, args: Value) -> Value {
        let res = handle_tool_call(state, name, &args);
        assert_ne!(res["isError"], true, "{name}: {res}");
        res
    }
    #[test]
    fn added_clips_default_to_the_whole_asset() {
        let (state, id) = setup(vec![]);
        call(&state, "add_clip", json!({ "kind": "video", "startFrame": 0, "sourceAssetId": "talk" }));
        call(&state, "add_clip", json!({ "kind": "video", "startFrame": 600, "sourceAssetId": "other", "durationInFrames": 45 }));
        call(&state, "add_clip", json!({ "kind": "text", "startFrame": 0, "text": "标题" }));
        let doc = state.store.load_project(&id).unwrap().unwrap();
        let durations: Vec<i64> = doc.timelines[0].items.iter().map(|i| i.duration_in_frames).collect();
        assert_eq!(durations, [600, 45, 90]);
    }

    #[test]
    fn first_portrait_clip_turns_the_canvas() {
        let (state, id) = setup(vec![]);
        let mut doc = state.store.load_project(&id).unwrap().unwrap();
        (doc.assets[0].width, doc.assets[0].height) = (Some(1080), Some(1920));
        (doc.assets[1].width, doc.assets[1].height) = (Some(1920), Some(1080));
        let rev = doc.revision;
        state.store.save_project(doc, Some(rev)).unwrap();
        let canvas = || {
            let d = state.store.load_project(&id).unwrap().unwrap();
            (d.timelines[0].width, d.timelines[0].height)
        };
        assert_eq!(canvas(), (1920, 1080));
        call(&state, "add_clip", json!({ "kind": "video", "startFrame": 0, "sourceAssetId": "talk" }));
        assert_eq!(canvas(), (1080, 1920));
        // 之后加入的画面不再改变画布
        call(&state, "add_clip", json!({ "kind": "video", "startFrame": 600, "sourceAssetId": "other" }));
        assert_eq!(canvas(), (1080, 1920));

        // 旧工程里竖拍素材仍用着横屏画布：自查要报，照提示原地改成竖屏后不再报
        let mut doc = state.store.load_project(&id).unwrap().unwrap();
        doc.timelines[0].items.retain(|i| i.source_asset_id.as_deref() == Some("talk"));
        (doc.timelines[0].width, doc.timelines[0].height) = (1920, 1080);
        let rev = doc.revision;
        state.store.save_project(doc, Some(rev)).unwrap();
        let reported = || {
            let d = state.store.load_project(&id).unwrap().unwrap();
            crate::script_editor::validate_active_timeline(&d, &d.timelines[0], &state.store).to_string().contains("CANVAS_ORIENTATION")
        };
        assert!(reported());
        call(&state, "reframe_timeline", json!({ "aspect": "9:16", "inPlace": true }));
        assert_eq!(canvas(), (1080, 1920));
        assert!(!reported());
    }

    #[test]
    fn undo_returns_to_the_state_before_the_edit() {
        let (state, id) = setup(vec![video("a", "talk", 0, 600, 0)]);
        let items = || state.store.load_project(&id).unwrap().unwrap().timelines[0].items.clone();
        let original = items();
        call(&state, "split_clip", json!({ "itemId": "a", "splitFrame": 300 }));
        let split = items();
        assert_eq!(split.len(), 2);
        call(&state, "remove_clip", json!({ "itemId": "a" }));
        call(&state, "undo_edit", json!({}));
        assert_eq!(items(), split);
        call(&state, "undo_edit", json!({ "steps": 5 }));
        assert_eq!(items(), original);
        assert_eq!(handle_tool_call(&state, "undo_edit", &json!({}))["isError"], true, "没有更多可撤销的");
        // 用户在界面里又改过：拒绝，免得盖掉
        call(&state, "split_clip", json!({ "itemId": "a", "splitFrame": 300 }));
        let mut doc = state.store.load_project(&id).unwrap().unwrap();
        doc.timelines[0].items[0].volume = 0.5;
        let rev = doc.revision;
        state.store.save_project(doc, Some(rev)).unwrap();
        assert_eq!(handle_tool_call(&state, "undo_edit", &json!({}))["isError"], true);
        assert_eq!(items().len(), 2);
    }

    #[test]
    fn undo_keeps_a_new_project_name() {
        let (state, id) = setup(vec![video("a", "talk", 0, 600, 0)]);
        call(&state, "split_clip", json!({ "itemId": "a", "splitFrame": 300 }));
        state.store.rename_project(&id, "用户起的新名字").unwrap();
        call(&state, "undo_edit", json!({}));
        let doc = state.store.load_project(&id).unwrap().unwrap();
        assert_eq!((doc.name.as_str(), doc.timelines[0].items.len()), ("用户起的新名字", 1));
    }

    #[test]
    fn edits_that_break_the_project_structure_are_rejected() {
        let (state, id) = setup(vec![video("a", "talk", 0, 600, 0)]);
        let res = handle_tool_call(&state, "add_clip", &json!({ "kind": "video", "startFrame": 600, "sourceAssetId": "不存在" }));
        assert_eq!(res["isError"], true);
        assert!(res.to_string().contains("不在工程里"), "{res}");
        assert_eq!(state.store.load_project(&id).unwrap().unwrap().timelines[0].items.len(), 1);
    }

    fn transcribe(state: &McpServerState) {
        call(state, "transcribe_asset_local", json!({ "assetId": "talk" }));
    }
    /// 字幕：(起始帧, 文字)，按时间排序，并检查互不重叠
    fn captions(state: &McpServerState, id: &str) -> Vec<(i64, String)> {
        let doc = state.store.load_project(id).unwrap().unwrap();
        let mut caps: Vec<_> = doc.timelines[0].items.iter().filter(|i| is_caption_item(i)).collect();
        caps.sort_by_key(|i| i.start_frame);
        for w in caps.windows(2) {
            assert!(w[0].start_frame + w[0].duration_in_frames <= w[1].start_frame, "字幕重叠: {:?} / {:?}", w[0].text, w[1].text);
        }
        caps.iter().map(|i| (i.start_frame, i.text.clone().unwrap())).collect()
    }
    fn edit(state: &McpServerState, id: &str, f: impl Fn(&mut opencut_core::Timeline)) {
        let mut doc = state.store.load_project(id).unwrap().unwrap();
        f(&mut doc.timelines[0]);
        let rev = doc.revision;
        state.store.save_project(doc, Some(rev)).unwrap();
    }
    fn cap(t: &[(i64, &str)]) -> Vec<(i64, String)> {
        t.iter().map(|(f, s)| (*f, s.to_string())).collect()
    }

    #[test]
    fn captions_land_where_the_clip_plays_and_manual_ones_survive() {
        // 素材放在第 10 秒；前面有一条人工字幕
        let (s, id) = setup(vec![video("prev", "other", 0, 300, 0), video("cur", "talk", 300, 300, 0), caption("man", 240, 30, "人工字幕")]);
        transcribe(&s);
        let want = cap(&[(240, "人工字幕"), (330, "今天天气"), (450, "我们出发")]);
        assert_eq!(captions(&s, &id), want);
        // 重复转写不叠加
        transcribe(&s);
        call(&s, "edit_captions", json!({ "action": "sync_from_transcript" }));
        assert_eq!(captions(&s, &id), want);
    }

    #[test]
    fn proofread_and_hidden_captions_are_kept_while_the_rest_updates() {
        let (s, id) = setup(vec![video("cur", "talk", 0, 300, 0)]);
        transcribe(&s);
        edit(&s, &id, |tl| {
            for i in tl.items.iter_mut() {
                if i.text.as_deref() == Some("今天天气") {
                    i.text = Some("今天天气真好".into());
                }
            }
        });
        transcribe(&s);
        assert_eq!(captions(&s, &id), cap(&[(30, "今天天气真好"), (150, "我们出发")]));
        // 人工字幕只占前半句：后半句的字照常生成，不重叠、不漏字
        edit(&s, &id, |tl| {
            tl.items.retain(|i| i.kind == ClipKind::Video);
            tl.items.push(serde_json::from_value(caption("half", 145, 20, "人工")).unwrap());
        });
        transcribe(&s);
        assert_eq!(captions(&s, &id), cap(&[(30, "今天天气"), (145, "人工"), (165, "出发")]));
    }

    #[test]
    fn follows_trim_speed_curve_and_compounds() {
        // 剪掉前 4 秒、2 倍速：第 5 秒的话落在 (5-4)/2 = 0.5 秒
        let mut fast = video("c", "talk", 60, 90, 120);
        fast["playbackRate"] = json!(2.0);
        let (s, id) = setup(vec![fast]);
        transcribe(&s);
        assert_eq!(captions(&s, &id), cap(&[(75, "我们出发")]));

        // 变速曲线：字幕起点对应的源时间就是这句话的开始
        let (s, id) = setup(vec![video("c", "talk", 0, 300, 0)]);
        call(&s, "set_speed", json!({ "itemId": "c", "curve": "hero" }));
        transcribe(&s);
        let clip = s.store.load_project(&id).unwrap().unwrap().timelines[0].items[0].clone();
        let caps = captions(&s, &id);
        let (first, second) = (&caps[0], caps.iter().find(|c| c.1.starts_with('我')).unwrap());
        for (c, sec) in [(first, 1.0), (second, 5.0)] {
            let src = SpeedMap::new(&clip).src_offset(c.0 as f64) / 30.0;
            assert!((src - sec).abs() < 0.1, "{c:?} 对应源 {src:.2}s，应为 {sec}s");
        }

        // 口播打包进复合片段后同样按播放位置生成
        let (s, id) = setup(vec![video("prev", "other", 0, 300, 0), video("cur", "talk", 300, 300, 0)]);
        call(&s, "pack_compound", json!({ "itemIds": ["prev", "cur"] }));
        transcribe(&s);
        assert_eq!(captions(&s, &id), cap(&[(330, "今天天气"), (450, "我们出发")]));
    }

    #[test]
    fn unplaced_asset_and_legacy_projects() {
        // 素材没放到时间轴：不写字幕，也不动已有字幕
        let (s, id) = setup(vec![video("p", "other", 0, 300, 0), caption("man", 10, 30, "人工字幕")]);
        transcribe(&s);
        assert_eq!(captions(&s, &id), cap(&[(10, "人工字幕")]));

        // 旧工程（没有来源记录）：文字和时间都与逐字稿一致的按自动字幕替换，改过的保留
        let (s, id) = setup(vec![video("c", "talk", 0, 300, 0), caption("old", 36, 20, "今天天气"), caption("fix", 150, 30, "我们出发吧")]);
        transcribe(&s);
        assert_eq!(captions(&s, &id), cap(&[(30, "今天天气"), (150, "我们出发吧")]));
    }

    /// 人工字幕的文字恰好在别处说过、甚至和当时说的一样，也不能当成自动字幕删掉
    #[test]
    fn hand_made_captions_matching_the_transcript_are_kept() {
        // 旧工程里的（没有来源记录）：第 5 秒说「我们出发」，第 10 秒手写「出发」
        let (s, id) = setup(vec![video("c", "talk", 0, 600, 0), caption("hand", 300, 60, "出发")]);
        transcribe(&s);
        assert_eq!(captions(&s, &id), cap(&[(30, "今天天气"), (150, "我们出发"), (300, "出发")]));
        let cut = json!({ "itemId": "c", "removeRangesSec": [{ "startSec": 2.5, "endSec": 4.5 }], "padSec": 0, "snapToSilence": false });
        call(&s, "apply_transcript_cuts", cut);
        assert_eq!(captions(&s, &id), cap(&[(30, "今天天气"), (90, "我们出发"), (240, "出发")]));

        // 新加的（导入 SRT、手动加字、AI 加字）带人工标记：同一时间同样的文字也保留用户的分句
        let mut srt = caption("srt", 150, 15, "我们");
        srt["captionSource"] = json!({ "assetId": "", "text": "我们" });
        let (s, id) = setup(vec![video("c", "talk", 0, 600, 0), srt]);
        call(&s, "add_clip", json!({ "kind": "text", "trackId": "C1", "startFrame": 30, "durationInFrames": 30, "text": "今天天气" }));
        for _ in 0..2 {
            transcribe(&s);
            assert_eq!(captions(&s, &id), cap(&[(30, "今天天气"), (150, "我们"), (165, "出发")]));
        }
        let doc = s.store.load_project(&id).unwrap().unwrap();
        assert!(doc.timelines[0].items.iter().any(|i| i.id == "srt"));
    }

    #[test]
    fn transcripts_are_not_reused_after_the_file_content_changes() {
        let (s, _) = setup(vec![]);
        let store = &s.store;
        let dir = std::env::temp_dir().join(format!("opencut_stamp_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let media = dir.join("talk.mp4");
        std::fs::write(&media, b"first take").unwrap();
        let mut resp = load_transcript(store, "talk").expect("旧数据没有文件记录时照常可用");
        save_fresh_transcript(store, "talk", &media, &mut resp).unwrap();
        crate::highlights::save_speakers(store, "talk", &[]).unwrap();
        store.set_kv("cutjoin:talk:30:1:2", "1").unwrap();
        store.set_kv("cutjoin:talk2:30:1:2", "1").unwrap();
        let usable = || (load_transcript(store, "talk").is_some(), crate::highlights::load_speakers(store, "talk").is_some());
        let touch = |secs: u64| {
            let f = std::fs::File::options().write(true).open(&media).unwrap();
            f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)).unwrap();
        };
        // 只是修改时间变了、或文件暂时不在：仍然可用
        touch(1_000_000);
        assert_eq!(usable(), (true, true));
        std::fs::rename(&media, dir.join("moved.mp4")).unwrap();
        assert_eq!(usable(), (true, true));
        // 同一路径换成别的内容（大小相同）：不再使用旧逐字稿，工具如实报告没有转写过
        std::fs::write(&media, b"other take").unwrap();
        touch(2_000_000);
        assert_eq!(usable(), (false, false));
        let res = call(&s, "read_transcript", json!({ "assetId": "talk" }));
        assert!(res["content"][0]["text"].as_str().unwrap().contains("\"hasTranscript\": false"), "{res}");
        // 重新转写后，旧内容留下的衍生数据已清掉，其他素材的不受影响
        save_fresh_transcript(store, "talk", &media, &mut resp).unwrap();
        assert_eq!(usable(), (true, false));
        assert!(store.get_kv("cutjoin:talk:30:1:2").unwrap().is_none() && store.get_kv("cutjoin:talk2:30:1:2").unwrap().is_some());

        // 文件换了位置、素材已重新链接：同内容照常可用；新位置的文件之后被换掉，同样不再使用
        let relinked = dir.join("relinked.mp4");
        std::fs::rename(&media, &relinked).unwrap();
        let mut doc = s.store.list_projects().unwrap().first().and_then(|p| s.store.load_project(&p.id).unwrap()).unwrap();
        let talk = doc.assets.iter_mut().find(|a| a.id == "talk").unwrap();
        talk.original_file_path = Some(relinked.to_string_lossy().into_owned());
        let rev = doc.revision;
        s.store.save_project(doc, Some(rev)).unwrap();
        let has = || !call(&s, "read_transcript", json!({ "assetId": "talk" }))["content"][0]["text"].as_str().unwrap().contains("\"hasTranscript\": false");
        assert!(has(), "移动并重新链接后仍可用");
        std::fs::write(&relinked, b"third take").unwrap();
        assert!(!has(), "新位置的文件被覆盖后不再使用旧逐字稿");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn recut_keeps_proofread_captions_and_moves_them_with_their_words() {
        let (s, id) = setup(vec![video("c", "talk", 0, 300, 0)]);
        transcribe(&s);
        edit(&s, &id, |tl| {
            for i in tl.items.iter_mut().filter(|i| i.text.as_deref() == Some("我们出发")) {
                i.text = Some("我们出发了！".into());
            }
        });
        // 剪掉第 2.5~4.5 秒的停顿：后一句前移 2 秒，校对过的文字保留
        let cut = |a: f64, b: f64| json!({ "itemId": "c", "removeRangesSec": [{ "startSec": a, "endSec": b }], "padSec": 0, "snapToSilence": false });
        call(&s, "apply_transcript_cuts", cut(2.5, 4.5));
        assert_eq!(captions(&s, &id), cap(&[(30, "今天天气"), (90, "我们出发了！")]));

        // 整句话被剪掉时，对应的校对字幕一起删除
        let (s, id) = setup(vec![video("c", "talk", 0, 300, 0), caption("fix", 150, 30, "我们出发了！")]);
        call(&s, "apply_transcript_cuts", cut(4.5, 6.5));
        assert_eq!(captions(&s, &id), cap(&[(30, "今天天气")]));
    }
}
