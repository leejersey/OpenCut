//! ProjectDoc V3 强类型领域模型（对齐 OpenChatCut `src/editor/*Types.ts`）

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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
    /// 再为每个已分离原声的主轨视频生成一条与之完全对齐的音频（J/L 错位在 AI 重排后归零，保证声画同步）。
    /// 返回重建的音频片段数。
    pub fn rebuild_linked_audio(&mut self, main_track: &str) -> usize {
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
        // 记住旧音频所在轨道与音量（按素材），删掉它们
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
            a.filters = ClipFilters::default();
            rebuilt.push(a);
        }
        let n = rebuilt.len();
        self.items.extend(rebuilt);
        n
    }

    /// 解析全部可渲染的转场。时长被限制在两侧片段可承受的范围内（每侧最多占用自身时长）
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
        }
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

        assert_eq!(tl.rebuild_linked_audio("V1"), 2);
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
