//! OpenCut 核心领域模型与二期扩展接口契约
//!
//! 对齐 OpenChatCut `ProjectDoc` (V3) 时间轴 Schema，作为前端 TS 与 Rust 渲染/存储层的单一事实源（SSOT）。

pub mod tracks;
pub mod captions;
pub mod clip_ops;
pub mod ext;
pub mod compound;
pub mod edit;
pub mod integrity;
pub mod keyframes;
pub mod magnetic;
pub mod project;
pub mod srt;

pub use captions::{caption_preset, caption_preset_for, parse_hex_color, CaptionStyle, CAPTION_PRESETS};
pub use keyframes::{apply_zoom_preset, SpeedMap, TransformKeyframe, VolumeEnvelope, KEYFRAME_PROPS, ZOOM_PRESETS};
pub use project::*;
pub use srt::{format_srt, parse_srt, CaptionCue};
