//! ProjectDoc V3 强类型领域模型（对齐 OpenChatCut `src/editor/*Types.ts`）

use crate::keyframes::SpeedMap;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

pub const PROJECT_DOC_VERSION: u32 = 3;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDoc {
    pub version: u32,
    pub id: String,
    pub name: String,
    pub revision: u64,
    pub created_at: String,
    pub updated_at: String,
    pub active_timeline_id: String,
    #[serde(default)]
    pub assets: Vec<MediaAsset>,
    #[serde(default)]
    pub timelines: Vec<Timeline>,
}

impl ProjectDoc {
    #[cfg(feature = "runtime")]
    pub fn new(name: impl Into<String>) -> Self {
        let now = chrono::Utc::now().to_rfc3339();
        let timeline_id = format!("tl_{}", uuid::Uuid::new_v4().simple());
        let timeline = Timeline::new_default(timeline_id.clone(), "主时间轴");
        Self {
            version: PROJECT_DOC_VERSION,
            id: format!("proj_{}", uuid::Uuid::new_v4().simple()),
            name: name.into(),
            revision: 1,
            created_at: now.clone(),
            updated_at: now,
            active_timeline_id: timeline_id,
            assets: Vec::new(),
            timelines: vec![timeline],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrashedProject {
    pub id: String,
    pub name: String,
    pub updated_at: String,
    /// 移入回收站的时间
    pub deleted_at: String,
    pub asset_count: usize,
    /// 全部时间轴的片段总数（用于在回收站里区分同名工程）
    pub item_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    pub revision: u64,
    pub updated_at: String,
    pub timeline_count: usize,
    pub asset_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MarkerItem {
    pub id: String,
    pub from_frame: i64,
    #[serde(default)]
    pub duration_frames: i64,
    pub label: String,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ClipFilters {
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub blur: f32,
    /// 3D LUT（.cube）本地路径；为空表示不套 LUT
    #[serde(default)]
    pub lut_path: Option<String>,
    /// LUT 混合强度 0~1
    #[serde(default = "default_lut_strength")]
    pub lut_strength: f32,
}

fn default_lut_strength() -> f32 {
    1.0
}

impl Default for ClipFilters {
    fn default() -> Self {
        Self {
            brightness: 1.0,
            contrast: 1.0,
            saturation: 1.0,
            blur: 0.0,
            lut_path: None,
            lut_strength: 1.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Timeline {
    pub id: String,
    pub name: String,
    pub order: i32,
    pub fps: u32,
    pub width: u32,
    pub height: u32,
    pub track_order: Vec<String>,
    pub tracks: BTreeMap<String, TrackFlags>,
    #[serde(default)]
    pub items: Vec<TimelineItem>,
    #[serde(default)]
    pub transitions: Vec<TransitionItem>,
    /// C1 字幕轨的字幕样式
    #[serde(default)]
    pub caption_style: crate::captions::CaptionStyle,
    #[serde(default)]
    pub markers: Vec<MarkerItem>,
    #[serde(default)]
    pub captions_hidden: bool,
    /// 主轨磁吸：主轨（最底层视频轨）片段首尾相接，其他轨道跟随主轨内容移动（编辑器前端执行）
    #[serde(default = "default_true")]
    pub magnetic: bool,
    /// 复合片段的子时间轴（不在时间轴切换器里显示）
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_compound: bool,
    #[serde(default)]
    pub selected_id: Option<String>,
    #[serde(default)]
    pub selected_ids: Vec<String>,
}

impl Timeline {
    pub fn new_default(id: impl Into<String>, name: impl Into<String>) -> Self {
        let mut tracks = BTreeMap::new();
        tracks.insert("V2".into(), TrackFlags::new(TrackKind::Video));
        tracks.insert("V1".into(), TrackFlags::new(TrackKind::Video));
        tracks.insert("C1".into(), TrackFlags::new(TrackKind::Caption));
        tracks.insert("A1".into(), TrackFlags::new(TrackKind::Audio));
        tracks.insert("A2".into(), TrackFlags::new(TrackKind::Audio));

        Self {
            id: id.into(),
            name: name.into(),
            order: 0,
            fps: 30,
            width: 1920,
            height: 1080,
            track_order: vec![
                "C1".into(),
                "V2".into(),
                "V1".into(),
                "A1".into(),
                "A2".into(),
            ],
            tracks,
            items: Vec::new(),
            transitions: Vec::new(),
            caption_style: crate::captions::CaptionStyle::default(),
            magnetic: true,
            is_compound: false,
            markers: Vec::new(),
            captions_hidden: false,
            selected_id: None,
            selected_ids: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum TrackKind {
    Video,
    Audio,
    Caption,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrackFlags {
    pub kind: TrackKind,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub collapsed: bool,
    /// 自动闪避：其他（非闪避）轨道有人声时压低本轨（通常用于背景音乐轨）
    #[serde(default)]
    pub ducking: bool,
    /// 闪避深度（dB，负数），默认 -12
    #[serde(default = "default_ducking_db")]
    pub ducking_db: f32,
    /// 字幕轨：上面的文字使用时间轴的字幕样式（C1 固定如此，不看这个标记）
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub captions: bool,
}

fn default_ducking_db() -> f32 {
    -12.0
}

impl TrackFlags {
    pub fn new(kind: TrackKind) -> Self {
        Self {
            kind,
            hidden: false,
            muted: false,
            locked: false,
            collapsed: false,
            ducking: false,
            ducking_db: default_ducking_db(),
            captions: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum MediaKind {
    Video,
    Audio,
    Image,
    MotionGraphic,
    Subtitle,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MediaAsset {
    pub id: String,
    pub kind: MediaKind,
    pub name: String,
    pub src: String,
    #[serde(default)]
    pub original_file_path: Option<String>,
    #[serde(default)]
    pub duration_sec: Option<f64>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub fps: Option<f64>,
    #[serde(default)]
    pub source_content_hash: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ClipKind {
    Video,
    Audio,
    Image,
    Text,
    Solid,
    MotionGraphic,
    Sequence,
}

impl ClipKind {
    /// `src_in_frame` 是否表示「从源的第几帧开始播」：视频 / 音频对应素材，复合片段对应子时间轴。
    /// 分割、修剪、滚动编辑等移动入点的操作都要按它换算源时间；图片 / 文字 / 纯色没有源时间
    pub fn has_source_time(&self) -> bool {
        matches!(self, ClipKind::Video | ClipKind::Audio | ClipKind::Sequence)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ClipTransform {
    pub x: f32,
    pub y: f32,
    pub scale_x: f32,
    pub scale_y: f32,
    pub rotation: f32,
    pub opacity: f32,
    /// 变换关键帧（为空表示静态）；求值见 `ClipTransform::at`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keyframes: Vec<crate::keyframes::TransformKeyframe>,
    /// 裁剪：从素材画面四边裁掉的比例（0~0.49）；裁掉部分透明，画面位置与缩放不变
    #[serde(default, skip_serializing_if = "is_zero")]
    pub crop_left: f32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub crop_top: f32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub crop_right: f32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub crop_bottom: f32,
}

fn is_zero(v: &f32) -> bool {
    *v == 0.0
}

impl ClipTransform {
    /// 裁剪后保留的素材区域（x0, y0, x1, y1，0~1，相对素材画面）
    pub fn crop_box(&self) -> [f32; 4] {
        let c = |v: f32| v.clamp(0.0, 0.49);
        [c(self.crop_left), c(self.crop_top), 1.0 - c(self.crop_right), 1.0 - c(self.crop_bottom)]
    }

    pub fn has_crop(&self) -> bool {
        self.crop_left > 0.0 || self.crop_top > 0.0 || self.crop_right > 0.0 || self.crop_bottom > 0.0
    }
}

impl Default for ClipTransform {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            rotation: 0.0,
            opacity: 1.0,
            keyframes: Vec::new(),
            crop_left: 0.0,
            crop_top: 0.0,
            crop_right: 0.0,
            crop_bottom: 0.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TimelineItem {
    pub id: String,
    pub kind: ClipKind,
    pub track_id: String,
    pub start_frame: i64,
    pub duration_in_frames: i64,
    #[serde(default)]
    pub src_in_frame: i64,
    #[serde(default = "default_playback_rate")]
    pub playback_rate: f64,
    #[serde(default)]
    pub source_asset_id: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub transform: ClipTransform,
    #[serde(default)]
    pub filters: ClipFilters,
    #[serde(default = "default_volume")]
    pub volume: f32,
    #[serde(default)]
    pub fade_in_frames: i64,
    #[serde(default)]
    pub fade_out_frames: i64,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub label: Option<String>,
    /// 关联组：同组片段（如视频与分离出的音频）一起移动 / 分割 / 删除
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_group: Option<String>,
    /// 视频片段的原声已分离到音频轨：视频自身不再出声
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub audio_detached: bool,
    /// 变速时保持原音调（默认开启；关闭则随倍速变调，如 2 倍速声音变尖）
    #[serde(default = "default_true")]
    pub preserve_pitch: bool,
    /// 倒放片段：指向生成的倒序文件，这里记住原素材与源区间（取消倒放时恢复）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reversed_from: Option<ReversedFrom>,
    /// 自动生成的字幕：来自哪个素材、识别原文。文字与原文不同即视为人工校对过，重新生成字幕时保留；
    /// 素材为空表示人工添加（手动加字、导入 SRT），始终保留
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption_source: Option<CaptionSource>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CaptionSource {
    pub asset_id: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReversedFrom {
    pub asset_id: String,
    /// 倒序文件开头对应的原素材源帧
    pub src_in_frame: i64,
    /// 倒序文件覆盖的原素材源长度（源帧）
    pub src_length_frames: f64,
}

impl TimelineItem {
    /// 该片段是否向混音输出声音（音频片段，或未分离原声的视频片段）
    pub fn emits_audio(&self) -> bool {
        !self.disabled
            && match self.kind {
                ClipKind::Audio => true,
                ClipKind::Video => !self.audio_detached,
                _ => false,
            }
    }
}

fn default_playback_rate() -> f64 {
    1.0
}

fn default_volume() -> f32 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TransitionItem {
    pub id: String,
    pub r#type: String,
    pub duration_in_frames: i64,
    pub outgoing_item_id: String,
    pub incoming_item_id: String,
    pub track_id: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

/// 支持的转场类型
pub const TRANSITION_TYPES: &[&str] = &["crossfade", "dip-black", "wipe-left", "slide-left", "zoom-in"];

/// 已校验可渲染的转场：两段同轨、首尾相接、均启用；时间窗以切点为中心
#[derive(Debug, Clone)]
pub struct ResolvedTransition<'a> {
    pub transition: &'a TransitionItem,
    pub outgoing: &'a TimelineItem,
    pub incoming: &'a TimelineItem,
    /// 切点帧（outgoing 结束 = incoming 开始）
    pub cut_frame: i64,
    /// 转场时间窗 [start_frame, end_frame)
    pub start_frame: i64,
    pub end_frame: i64,
}

impl ResolvedTransition<'_> {
    /// 时间窗内的进度 0~1（帧中心采样）
    pub fn progress(&self, frame: i64) -> f32 {
        let len = (self.end_frame - self.start_frame).max(1) as f32;
        (((frame - self.start_frame) as f32 + 0.5) / len).clamp(0.0, 1.0)
    }

    pub fn contains(&self, frame: i64) -> bool {
        frame >= self.start_frame && frame < self.end_frame
    }
}

impl Timeline {
    /// AI 改写主轨后重建分离出的音频：删除主轨视频的旧关联音频，
    /// 再为每个已分离原声的主轨视频生成一条与之对齐的音频。
    /// 传入改写前的时间轴 `before` 时，切点两侧都保留下来的 J/L 错位会恢复（允许 ±2 帧误差）。
    /// 返回重建的音频片段数。
    pub fn rebuild_linked_audio(&mut self, main_track: &str, before: Option<&Timeline>) -> usize {
        let is_main_video = |i: &TimelineItem| i.track_id == main_track && i.kind == ClipKind::Video;
        let main_groups: std::collections::HashSet<String> = self
            .items
            .iter()
            .filter(|i| is_main_video(i))
            .filter_map(|i| i.link_group.clone())
            .collect();
        if main_groups.is_empty() && !self.items.iter().any(|i| is_main_video(i) && i.audio_detached) {
            return 0;
        }
        // 改写前每个切点的 J/L 错位：(左段素材, 左段源出点, 右段素材, 右段源入点) → (左音频尾部偏移, 右音频头部偏移)
        let boundaries = before.map(|b| jl_boundaries(b, main_track)).unwrap_or_default();
        // 记住旧音频所在轨道与音量，删掉它们
        let mut template: Option<(String, f32)> = None;
        self.items.retain(|i| {
            let partner = i.kind == ClipKind::Audio && i.link_group.as_ref().is_some_and(|g| main_groups.contains(g));
            if partner && template.is_none() {
                template = Some((i.track_id.clone(), i.volume));
            }
            !partner
        });
        let (audio_track, volume) = template.unwrap_or_else(|| {
            let track = self
                .track_order
                .iter()
                .find(|id| self.tracks.get(*id).is_some_and(|t| t.kind == TrackKind::Audio))
                .cloned()
                .unwrap_or_else(|| "A1".into());
            (track, 1.0)
        });
        let mut rebuilt = Vec::new();
        for v in self.items.iter_mut().filter(|i| is_main_video(i)) {
            if !v.audio_detached {
                v.link_group = None;
                continue;
            }
            let group = format!("lnk_{}", v.id);
            v.link_group = Some(group.clone());
            let mut a = v.clone();
            a.id = format!("{}_a", v.id);
            a.kind = ClipKind::Audio;
            a.track_id = audio_track.clone();
            a.volume = volume;
            a.audio_detached = false;
            a.transform = ClipTransform::default();
            // 变速曲线必须与画面一致；音量与音量动画取自原来对应这段内容的音频
            a.transform.keyframes = v.transform.keyframes.iter().filter(|k| k.prop == "speed").cloned().collect();
            let src_frames = (src_end(v) - v.src_in_frame).max(1);
            if let Some(old) = before.and_then(|b| old_linked_audio(b, main_track, v, src_frames)) {
                a.volume = old.volume;
                let (part, _) = crate::clip_ops::slice_source(old, v.src_in_frame, src_frames);
                a.transform.keyframes.extend(part.transform.keyframes.into_iter().filter(|k| k.prop == "volume"));
            }
            a.filters = ClipFilters::default();
            rebuilt.push(a);
        }
        // 恢复保留下来的切点上的 J/L 错位
        if !boundaries.is_empty() {
            let mut mains: Vec<&TimelineItem> = self.items.iter().filter(|i| is_main_video(i) && i.audio_detached).collect();
            mains.sort_by_key(|i| i.start_frame);
            let mut adjust: Vec<(String, i64, i64)> = Vec::new(); // (音频 ID, 头部偏移, 尾部偏移)
            for w in mains.windows(2) {
                let (l, r) = (w[0], w[1]);
                if l.start_frame + l.duration_in_frames != r.start_frame {
                    continue;
                }
                let hit = boundaries.iter().find(|b| {
                    b.left_asset.as_deref() == l.source_asset_id.as_deref()
                        && b.right_asset.as_deref() == r.source_asset_id.as_deref()
                        && (b.left_src_end - src_end(l)).abs() <= 2
                        && (b.right_src_in - r.src_in_frame).abs() <= 2
                });
                if let Some(b) = hit {
                    adjust.push((format!("{}_a", l.id), 0, b.left_tail));
                    adjust.push((format!("{}_a", r.id), b.right_head, 0));
                }
            }
            for (id, head, tail) in adjust {
                if let Some(a) = rebuilt.iter_mut().find(|a| a.id == id) {
                    let new_src_in = a.src_in_frame as f64 + SpeedMap::new(a).src_offset(head as f64);
                    let new_dur = a.duration_in_frames - head + tail;
                    if new_src_in >= 0.0 && new_dur >= 1 && a.start_frame + head >= 0 {
                        a.start_frame += head;
                        a.src_in_frame = new_src_in.round() as i64;
                        a.duration_in_frames = new_dur;
                        a.transform.keyframes =
                            crate::keyframes::window_keyframes(&a.transform.keyframes, head, head + new_dur);
                    }
                }
            }
        }
        let n = rebuilt.len();
        self.items.extend(rebuilt);
        n
    }

    fn free_audio_track(&mut self, start: i64, end: i64) -> String {
        for id in &self.track_order {
            let Some(t) = self.tracks.get(id) else { continue };
            if t.kind != TrackKind::Audio || t.locked {
                continue;
            }
            let busy = self
                .items
                .iter()
                .any(|i| &i.track_id == id && i.start_frame < end && i.start_frame + i.duration_in_frames > start);
            if !busy {
                return id.clone();
            }
        }
        let mut n = 1;
        while self.tracks.contains_key(&format!("A{n}")) {
            n += 1;
        }
        let id = format!("A{n}");
        self.tracks.insert(id.clone(), TrackFlags::new(TrackKind::Audio));
        self.track_order.push(id.clone());
        id
    }

    fn track_locked(&self, track_id: &str) -> bool {
        self.tracks.get(track_id).is_some_and(|t| t.locked)
    }

    /// 分离音频（与前端 `detachAudio` 一致）：视频原声复制到空闲音频轨上对齐的音频片段并关联，视频静音。
    /// 返回新建的音频片段 ID。
    pub fn detach_audio(&mut self, item_ids: &[String]) -> Vec<String> {
        let targets: Vec<TimelineItem> = self
            .items
            .iter()
            .filter(|i| {
                item_ids.contains(&i.id)
                    && i.kind == ClipKind::Video
                    && i.source_asset_id.is_some()
                    && !i.audio_detached
                    && !self.track_locked(&i.track_id)
            })
            .cloned()
            .collect();
        let mut created = Vec::new();
        for v in targets {
            let group = v.link_group.clone().unwrap_or_else(|| format!("lnk_{}", v.id));
            let track = self.free_audio_track(v.start_frame, v.start_frame + v.duration_in_frames);
            let mut audio_id = format!("{}_a", v.id);
            while self.items.iter().any(|i| i.id == audio_id) {
                audio_id.push('_');
            }
            let mut a = v.clone();
            a.id = audio_id.clone();
            a.kind = ClipKind::Audio;
            a.track_id = track;
            a.transform = ClipTransform::default();
            a.filters = ClipFilters::default();
            a.link_group = Some(group.clone());
            a.audio_detached = false;
            a.label = Some(format!("音频 · {}", v.label.as_deref().unwrap_or("视频原声")));
            if let Some(vm) = self.items.iter_mut().find(|i| i.id == v.id) {
                vm.audio_detached = true;
                vm.link_group = Some(group);
            }
            self.items.push(a);
            created.push(audio_id);
        }
        created
    }

    /// 恢复原声：删除视频关联的音频片段，视频重新出声。返回恢复的视频数。
    pub fn reattach_audio(&mut self, item_ids: &[String]) -> usize {
        let videos: Vec<(String, Option<String>, Option<String>)> = self
            .items
            .iter()
            .filter(|i| item_ids.contains(&i.id) && i.kind == ClipKind::Video && i.audio_detached && !self.track_locked(&i.track_id))
            .map(|i| (i.id.clone(), i.link_group.clone(), i.source_asset_id.clone()))
            .collect();
        for (vid, group, asset) in &videos {
            if let Some(g) = group {
                let locked: Vec<bool> = self.items.iter().map(|i| self.track_locked(&i.track_id)).collect();
                let mut idx = 0;
                self.items.retain(|i| {
                    let keep = !(i.kind == ClipKind::Audio
                        && i.link_group.as_ref() == Some(g)
                        && &i.source_asset_id == asset
                        && !locked[idx]);
                    idx += 1;
                    keep
                });
            }
            if let Some(v) = self.items.iter_mut().find(|i| &i.id == vid) {
                v.audio_detached = false;
            }
        }
        // 只剩一个成员的关联组没有意义
        let mut count: HashMap<String, usize> = HashMap::new();
        for i in &self.items {
            if let Some(g) = &i.link_group {
                *count.entry(g.clone()).or_default() += 1;
            }
        }
        for i in self.items.iter_mut() {
            if i.link_group.as_ref().is_some_and(|g| count.get(g).copied().unwrap_or(0) < 2) {
                i.link_group = None;
            }
        }
        videos.len()
    }

    /// 滚动编辑可移动的帧数（与前端 `clampRoll` 一致）：左段向后延长受素材剩余长度限制，右段向前延长受入点前素材限制，
    /// 两段至少各留 1 帧；有速度曲线时按切点处的瞬时倍速换算。`left_src_frames` 为左段素材总长（帧，未知传 None）
    pub fn clamp_roll(left: &TimelineItem, right: &TimelineItem, delta: i64, left_src_frames: Option<f64>) -> i64 {
        if delta == 0 {
            return 0;
        }
        let media = |i: &TimelineItem| i.kind.has_source_time();
        let left_rate = SpeedMap::new(left).rate_at((left.duration_in_frames - 1) as f64).max(0.05);
        let right_rate = SpeedMap::new(right).rate_at(0.0).max(0.05);
        if delta > 0 {
            let room = match left_src_frames.filter(|_| media(left)) {
                Some(total) => {
                    let used = left.src_in_frame as f64 + SpeedMap::new(left).src_offset(left.duration_in_frames as f64);
                    ((total - used) / left_rate).floor() as i64
                }
                None => i64::MAX,
            };
            delta.min(room).min(right.duration_in_frames - 1).max(0)
        } else {
            let room = if media(right) { (right.src_in_frame as f64 / right_rate).floor() as i64 } else { i64::MAX };
            -((-delta).min(room).min(left.duration_in_frames - 1).max(0))
        }
    }

    /// 滚动编辑（与前端 `rollCut` 一致）：移动相邻两段之间的切点，总时长不变；只动这两段（在视频上做就是 J/L 剪辑）。
    /// 返回实际移动的帧数。
    pub fn roll_cut(&mut self, left_id: &str, right_id: &str, delta: i64, left_src_frames: Option<f64>) -> i64 {
        let (Some(left), Some(right)) = (
            self.items.iter().find(|i| i.id == left_id).cloned(),
            self.items.iter().find(|i| i.id == right_id).cloned(),
        ) else {
            return 0;
        };
        if left.track_id != right.track_id
            || left.start_frame + left.duration_in_frames != right.start_frame
            || self.track_locked(&left.track_id)
            || self.track_locked(&right.track_id)
        {
            return 0;
        }
        let shift = Self::clamp_roll(&left, &right, delta, left_src_frames);
        if shift == 0 {
            return 0;
        }
        let right_src_in = (right.src_in_frame as f64 + SpeedMap::new(&right).src_offset(shift as f64) + 0.5).floor().max(0.0) as i64;
        for i in self.items.iter_mut() {
            if i.id == left.id {
                i.duration_in_frames += shift;
                i.fade_out_frames = i.fade_out_frames.min(i.duration_in_frames);
            } else if i.id == right.id {
                i.start_frame += shift;
                i.duration_in_frames -= shift;
                if i.kind.has_source_time() {
                    i.src_in_frame = right_src_in;
                }
                i.fade_in_frames = i.fade_in_frames.min(i.duration_in_frames);
                for k in i.transform.keyframes.iter_mut() {
                    k.frame -= shift;
                }
            }
        }
        shift
    }

    /// J/L 剪辑：`right_id` 为切点右侧的视频。J = 下一段声音先进（视频切点后移），L = 上一段声音延续（视频切点前移）。
    /// 两段视频会先自动分离原声，音频切点不动。返回实际移动的帧数（正数 J，负数 L）。
    pub fn jl_cut(&mut self, right_id: &str, j_cut: bool, frames: i64, left_src_frames: Option<f64>) -> Result<i64, String> {
        let right = self
            .items
            .iter()
            .find(|i| i.id == right_id && i.kind == ClipKind::Video)
            .cloned()
            .ok_or_else(|| format!("找不到视频片段 {right_id}"))?;
        let left = self
            .items
            .iter()
            .find(|i| i.track_id == right.track_id && i.kind == ClipKind::Video && i.start_frame + i.duration_in_frames == right.start_frame)
            .cloned()
            .ok_or_else(|| "该片段左边没有紧挨着的视频片段（需要两段首尾相接）".to_string())?;
        if self.track_locked(&right.track_id) {
            return Err("片段所在轨道已锁定".into());
        }
        // 先试算，滚不动就不分离
        let mut probe = self.clone();
        let want = frames.max(1) * if j_cut { 1 } else { -1 };
        if probe.roll_cut(&left.id, &right.id, want, left_src_frames) == 0 {
            return Err("切点两侧没有可用的素材余量".into());
        }
        self.detach_audio(&[left.id.clone(), right.id.clone()]);
        Ok(self.roll_cut(&left.id, &right.id, want, left_src_frames))
    }

    /// 解析全部可渲染的转场。    /// 解析全部可渲染的转场。时长被限制在两侧片段可承受的范围内（每侧最多占用自身时长）
    pub fn resolved_transitions(&self) -> Vec<ResolvedTransition<'_>> {
        let by_id: std::collections::HashMap<&str, &TimelineItem> =
            self.items.iter().map(|i| (i.id.as_str(), i)).collect();
        self.transitions
            .iter()
            .filter(|t| t.enabled && t.duration_in_frames > 0)
            .filter_map(|t| {
                let outgoing = *by_id.get(t.outgoing_item_id.as_str())?;
                let incoming = *by_id.get(t.incoming_item_id.as_str())?;
                let cut = outgoing.start_frame + outgoing.duration_in_frames;
                if outgoing.disabled
                    || incoming.disabled
                    || outgoing.track_id != incoming.track_id
                    || incoming.start_frame != cut
                {
                    return None;
                }
                let max_len = 2 * outgoing.duration_in_frames.min(incoming.duration_in_frames);
                let len = t.duration_in_frames.min(max_len).max(1);
                let half = len / 2;
                Some(ResolvedTransition {
                    transition: t,
                    outgoing,
                    incoming,
                    cut_frame: cut,
                    start_frame: cut - half,
                    end_frame: cut + (len - half),
                })
            })
            .collect()
    }
}

/// 供一期事务回放与二期多 Agent 并发合并使用的原子操作封装
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineTransaction {
    pub tx_id: String,
    pub actor_id: String,
    pub base_revision: u64,
    pub summary: String,
    pub actions: Vec<serde_json::Value>,
}


fn src_end(i: &TimelineItem) -> i64 {
    (i.src_in_frame as f64 + crate::clip_ops::src_length(i)).round() as i64
}

/// 改写前时间轴上，与新片段 `v` 播放同一段内容的主轨视频所关联的音频
fn old_linked_audio<'a>(before: &'a Timeline, main_track: &str, v: &TimelineItem, src_frames: i64) -> Option<&'a TimelineItem> {
    let mid = v.src_in_frame + src_frames / 2;
    let old = before.items.iter().find(|i| {
        i.track_id == main_track
            && i.kind == ClipKind::Video
            && i.audio_detached
            && i.source_asset_id == v.source_asset_id
            && i.src_in_frame <= mid
            && src_end(i) > mid
    })?;
    let group = old.link_group.as_ref()?;
    before.items.iter().find(|a| a.kind == ClipKind::Audio && a.link_group.as_ref() == Some(group))
}

struct JlBoundary {
    left_asset: Option<String>,
    left_src_end: i64,
    right_asset: Option<String>,
    right_src_in: i64,
    /// 左段音频结尾 − 左段视频结尾
    left_tail: i64,
    /// 右段音频开头 − 右段视频开头
    right_head: i64,
}

/// 时间轴主轨上所有带 J/L 错位的切点
fn jl_boundaries(tl: &Timeline, main_track: &str) -> Vec<JlBoundary> {
    let partner = |v: &TimelineItem| {
        v.link_group.as_ref().and_then(|g| {
            tl.items.iter().find(|a| a.kind == ClipKind::Audio && a.link_group.as_ref() == Some(g))
        })
    };
    let mut mains: Vec<&TimelineItem> = tl
        .items
        .iter()
        .filter(|i| i.track_id == main_track && i.kind == ClipKind::Video && i.audio_detached)
        .collect();
    mains.sort_by_key(|i| i.start_frame);
    let mut out = Vec::new();
    for w in mains.windows(2) {
        let (l, r) = (w[0], w[1]);
        if l.start_frame + l.duration_in_frames != r.start_frame {
            continue;
        }
        let (Some(la), Some(ra)) = (partner(l), partner(r)) else { continue };
        let left_tail = (la.start_frame + la.duration_in_frames) - (l.start_frame + l.duration_in_frames);
        let right_head = ra.start_frame - r.start_frame;
        if left_tail == 0 && right_head == 0 {
            continue;
        }
        out.push(JlBoundary {
            left_asset: l.source_asset_id.clone(),
            left_src_end: src_end(l),
            right_asset: r.source_asset_id.clone(),
            right_src_in: r.src_in_frame,
            left_tail,
            right_head,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn av(id: &str, kind: ClipKind, track: &str, start: i64, dur: i64, src: i64) -> TimelineItem {
        TimelineItem {
            id: id.into(),
            kind,
            track_id: track.into(),
            start_frame: start,
            duration_in_frames: dur,
            src_in_frame: src,
            playback_rate: 1.0,
            source_asset_id: Some("talk".into()),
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
    fn detach_roll_and_jl_cut_match_the_editor() {
        let mut tl = Timeline::new_default("t", "t");
        let a = av("a", ClipKind::Video, "V1", 0, 300, 0);
        let b = av("b", ClipKind::Video, "V1", 300, 300, 300);
        tl.items = vec![a, b];
        // J：视频切点后移 15 帧，音频切点不动
        let shift = tl.jl_cut("b", true, 15, Some(900.0)).unwrap();
        assert_eq!(shift, 15);
        let get = |tl: &Timeline, id: &str| {
            let i = tl.items.iter().find(|i| i.id == id).unwrap().clone();
            (i.start_frame, i.duration_in_frames, i.src_in_frame)
        };
        assert_eq!(get(&tl, "a"), (0, 315, 0));
        assert_eq!(get(&tl, "b"), (315, 285, 315));
        assert_eq!(get(&tl, "a_a"), (0, 300, 0), "音频切点不动");
        assert_eq!(get(&tl, "b_a"), (300, 300, 300));
        assert!(tl.items.iter().find(|i| i.id == "a").unwrap().audio_detached);
        // 左段素材到头了：不能再往后滚
        assert_eq!(tl.roll_cut("a", "b", 1000, Some(320.0)), 5);
        // 恢复原声
        assert_eq!(tl.reattach_audio(&["a".into()]), 1);
        assert!(tl.items.iter().all(|i| i.id != "a_a"));
        assert!(tl.items.iter().find(|i| i.id == "a").unwrap().link_group.is_none());
        // 没有左邻的片段不能做 J/L
        assert!(tl.jl_cut("a", true, 15, None).is_err());
    }

    #[test]
    fn rebuild_keeps_jl_offsets_at_preserved_cuts() {
        let mut tl = Timeline::new_default("t", "t");
        tl.items = vec![
            av("a", ClipKind::Video, "V1", 0, 300, 0),
            av("b", ClipKind::Video, "V1", 300, 300, 1000),
            av("c", ClipKind::Video, "V1", 600, 300, 2000),
        ];
        tl.jl_cut("b", true, 15, Some(9000.0)).unwrap(); // a|b 处 J 剪辑
        let before = tl.clone();
        // 模拟 AI 改写：删掉 c，a、b 重新生成为新片段（源区间不变）
        let mut a2 = before.items.iter().find(|i| i.id == "a").unwrap().clone();
        a2.id = "a2".into();
        let mut b2 = before.items.iter().find(|i| i.id == "b").unwrap().clone();
        b2.id = "b2".into();
        tl.items.retain(|i| i.kind == ClipKind::Audio);
        tl.items.push(a2);
        tl.items.push(b2);
        tl.rebuild_linked_audio("V1", Some(&before));
        let get = |id: &str| {
            let i = tl.items.iter().find(|i| i.id == id).unwrap();
            (i.start_frame, i.duration_in_frames, i.src_in_frame)
        };
        assert_eq!(get("a2"), (0, 315, 0));
        assert_eq!(get("a2_a"), (0, 300, 0), "左段音频仍在原切点结束");
        assert_eq!(get("b2_a"), (300, 300, 1000), "右段声音仍提前 15 帧进入（源入点回到原音频的位置）");
        // 不传快照：退回完全对齐
        let mut aligned = tl.clone();
        aligned.rebuild_linked_audio("V1", None);
        let b2a = aligned.items.iter().find(|i| i.id == "b2_a").unwrap();
        assert_eq!(b2a.start_frame, 315);
    }

    #[test]
    fn detached_audio_is_rebuilt_aligned_after_main_track_rewrite() {
        let mut tl = Timeline::new_default("t", "t");
        // AI 重剪后：两段新视频（继承了旧片段的分离标记与关联组），旧的关联音频仍是一整段
        let mut v1 = av("v1", ClipKind::Video, "V1", 0, 100, 0);
        v1.audio_detached = true;
        v1.link_group = Some("g".into());
        let mut v2 = v1.clone();
        v2.id = "v2".into();
        v2.start_frame = 100;
        v2.src_in_frame = 160;
        let mut a = av("a", ClipKind::Audio, "A2", 0, 300, 0);
        a.link_group = Some("g".into());
        a.volume = 0.5;
        let music = av("bgm", ClipKind::Audio, "A1", 0, 300, 0);
        tl.items = vec![v1, v2, a, music];

        assert_eq!(tl.rebuild_linked_audio("V1", None), 2);
        let audio: Vec<&TimelineItem> = tl.items.iter().filter(|i| i.track_id == "A2").collect();
        assert_eq!(audio.len(), 2, "旧的整段关联音频被替换");
        for v in tl.items.iter().filter(|i| i.kind == ClipKind::Video) {
            let partner = audio.iter().find(|x| x.link_group == v.link_group).expect("每段视频都有对齐的音频");
            assert_eq!((partner.start_frame, partner.duration_in_frames, partner.src_in_frame),
                (v.start_frame, v.duration_in_frames, v.src_in_frame));
            assert_eq!(partner.volume, 0.5);
            assert!(!v.emits_audio() && partner.emits_audio());
        }
        assert!(tl.items.iter().any(|i| i.id == "bgm"), "无关的背景音乐不受影响");
    }

    #[test]
    fn project_doc_roundtrip_json() {
        let doc = ProjectDoc::new("演示工程");
        assert_eq!(doc.version, PROJECT_DOC_VERSION);
        assert_eq!(doc.timelines.len(), 1);
        let json = serde_json::to_string(&doc).expect("serialize");
        let parsed: ProjectDoc = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(doc, parsed);
    }
}
