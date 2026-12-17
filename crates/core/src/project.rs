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
}

impl Default for ClipFilters {
    fn default() -> Self {
        Self {
            brightness: 1.0,
            contrast: 1.0,
            saturation: 1.0,
            blur: 0.0,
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
    #[serde(default)]
    pub markers: Vec<MarkerItem>,
    #[serde(default)]
    pub captions_hidden: bool,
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
}

impl TrackFlags {
    pub fn new(kind: TrackKind) -> Self {
        Self {
            kind,
            hidden: false,
            muted: false,
            locked: false,
            collapsed: false,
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
