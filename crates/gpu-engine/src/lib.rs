//! Rust `wgpu` GPU 实时合成引擎
//!
//! 跨平台统一基于 `wgpu`（macOS Metal / Windows DX12-Vulkan），
//! 完整支持多轨叠层、2D 仿射变换、基础调色、`.cube` 3D LUT、双输入转场与源帧 LRU 缓存。

pub mod compositor;
pub mod lut;
pub mod shaders;
pub mod text_raster;

pub use compositor::{CompositeLayerInput, GpuCompositor, RenderedTimelineFrame, FULL_CLIP_RECT};
pub use lut::CubeLut3D;
pub use shaders::{inspect_openchatcut_glsl, GlslShaderReflection, GlslUniformDecl};
pub use text_raster::{crop_to_visible, rasterize_caption, rasterize_text_overlay};

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum GpuEngineError {
    #[error("未找到可用的 GPU 适配器（Metal / DX12 / Vulkan）")]
    NoAdapter,
    #[error("请求 GPU 设备失败: {0}")]
    DeviceRequest(String),
    #[error("着色器或 LUT 错误: {0}")]
    Shader(String),
    #[error("GPU 读回失败: {0}")]
    Readback(String),
    #[error("渲染管线错误: {0}")]
    Render(String),
}

pub type GpuResult<T> = Result<T, GpuEngineError>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuAdapterSummary {
    pub name: String,
    pub backend: String,
    pub device_type: String,
    pub vendor_id: u32,
    pub max_texture_dimension_2d: u32,
}

/// 探测本机高性能 GPU 适配器并验证设备可创建
pub fn probe_gpu_adapter() -> GpuResult<GpuAdapterSummary> {
    let comp = GpuCompositor::new()?;
    Ok(comp.adapter_summary().clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencut_core::{ClipFilters, ClipTransform};
    use opencut_media_io::RgbaFrame;

    #[test]
    fn gpu_compositor_blends_layers_and_transitions_on_hardware() {
        let comp = GpuCompositor::new().expect("init Metal/GPU compositor");
        assert!(comp.adapter_summary().max_texture_dimension_2d >= 4096);

        // 底层纯红 + 顶层 50% 透明纯绿 -> 中心像素应为 (~127, ~127, 0, 255)
        let red = RgbaFrame::solid(64, 64, [255, 0, 0, 255]);
        let green = RgbaFrame::solid(64, 64, [0, 255, 0, 255]);

        let layers = vec![
            CompositeLayerInput {
                frame: std::sync::Arc::new(red.clone()),
                transform: ClipTransform::default(),
                filters: ClipFilters::default(),
                lut_strength: 0.0,
                blur_sigma_px: 0.0,
                clip_rect: FULL_CLIP_RECT,
                crop_rect: FULL_CLIP_RECT,
                lut_path: None,
            },
            CompositeLayerInput {
                frame: std::sync::Arc::new(green.clone()),
                transform: ClipTransform {
                    opacity: 0.5,
                    ..ClipTransform::default()
                },
                filters: ClipFilters::default(),
                lut_strength: 0.0,
                blur_sigma_px: 0.0,
                clip_rect: FULL_CLIP_RECT,
                crop_rect: FULL_CLIP_RECT,
                lut_path: None,
            },
        ];

        let out = comp
            .composite_layers(64, 64, &layers, None)
            .expect("composite two layers on GPU");
        let center = (32 * 64 + 32) * 4;
        let r = out.data[center];
        let g = out.data[center + 1];
        let b = out.data[center + 2];
        assert!((r as i32 - 127).abs() <= 4, "unexpected red={r}");
        assert!((g as i32 - 127).abs() <= 4, "unexpected green={g}");
        assert!(b <= 4, "unexpected blue={b}");

        // 验证双输入 GPU 转场（progress=0.5 交叉叠化）
        let trans = comp
            .render_transition(&red, &green, 0.5, "crossfade")
            .expect("render GPU crossfade");
        assert!((trans.data[center] as i32 - 127).abs() <= 4);
        assert!((trans.data[center + 1] as i32 - 127).abs() <= 4);
    }

    #[test]
    fn timeline_render_applies_clip_fades_and_blur() {
        use opencut_core::{ClipKind, ProjectDoc, TimelineItem};
        let mut comp = GpuCompositor::new().expect("init GPU compositor");

        // 纯色片段淡入 10 帧：第 5 帧应约为 50% 亮度（背景为黑）
        let mut doc = ProjectDoc::new("fade");
        let tl = &mut doc.timelines[0];
        tl.width = 64;
        tl.height = 64;
        tl.items.push(TimelineItem {
            id: "s".into(),
            kind: ClipKind::Solid,
            track_id: "V1".into(),
            start_frame: 0,
            duration_in_frames: 30,
            src_in_frame: 0,
            playback_rate: 1.0,
            source_asset_id: None,
            text: None,
            transform: ClipTransform::default(),
            filters: ClipFilters::default(),
            volume: 1.0,
            fade_in_frames: 10,
            fade_out_frames: 0,
            disabled: false,
            label: None,
            link_group: None,
            audio_detached: false,
            preserve_pitch: true,
            reversed_from: None,
            caption_source: None,
        });
        let full = comp.render_timeline_frame(&doc, 20, 64, 64).unwrap().frame;
        let half = comp.render_timeline_frame(&doc, 5, 64, 64).unwrap().frame;
        let center = (32 * 64 + 32) * 4;
        let (f, h) = (full.data[center + 2] as i32, half.data[center + 2] as i32);
        assert!((h - f / 2).abs() <= 4, "淡入中段应约为一半亮度: full={f} half={h}");

        // 左红右绿，模糊后分界处应混色
        let mut data = Vec::with_capacity(64 * 64 * 4);
        for _y in 0..64 {
            for x in 0..64 {
                data.extend_from_slice(if x < 32 { &[255, 0, 0, 255] } else { &[0, 255, 0, 255] });
            }
        }
        let split = std::sync::Arc::new(RgbaFrame { width: 64, height: 64, data });
        let layer = |sigma: f32| CompositeLayerInput {
            frame: split.clone(),
            transform: ClipTransform::default(),
            filters: ClipFilters::default(),
            lut_strength: 0.0,
            blur_sigma_px: sigma,
            clip_rect: FULL_CLIP_RECT,
            crop_rect: FULL_CLIP_RECT,
            lut_path: None,
        };
        let sharp = comp.composite_layers(64, 64, &[layer(0.0)], None).unwrap();
        let blurred = comp.composite_layers(64, 64, &[layer(4.0)], None).unwrap();
        let edge = (32 * 64 + 31) * 4;
        assert!(sharp.data[edge + 1] < 10);
        assert!(blurred.data[edge + 1] > 60, "模糊后分界左侧应混入绿色");
    }

    #[test]
    fn crop_hides_cropped_source_area_without_moving_the_picture() {
        let comp = GpuCompositor::new().expect("init GPU compositor");
        let red = std::sync::Arc::new(RgbaFrame::solid(64, 64, [255, 0, 0, 255]));
        let mut t = ClipTransform::default();
        t.crop_left = 0.5;
        t.crop_bottom = 0.25;
        let layer = CompositeLayerInput {
            frame: red,
            crop_rect: crate::compositor::content_crop_rect(&t, Some(64), Some(64), 64, 64),
            transform: t,
            filters: ClipFilters::default(),
            lut_strength: 0.0,
            blur_sigma_px: 0.0,
            clip_rect: FULL_CLIP_RECT,
            lut_path: None,
        };
        let out = comp.composite_layers(64, 64, &[layer], None).unwrap();
        let px = |x: usize, y: usize| out.data[(y * 64 + x) * 4];
        assert!(px(16, 16) < 10, "左半边被裁掉");
        assert!(px(48, 16) > 240, "右半边保持原位");
        assert!(px(48, 60) < 10, "底部 1/4 被裁掉");

        // 16:9 素材放进方形画布（上下有透明边）：裁剪比例相对素材画面而不是画布
        let wide = ClipTransform { crop_top: 0.25, ..ClipTransform::default() };
        let r = crate::compositor::content_crop_rect(&wide, Some(1920), Some(1080), 64, 64);
        let content_h = 1080.0 / 1920.0;
        assert!((r[1] - ((1.0 - content_h) / 2.0 + 0.25 * content_h)).abs() < 1e-5);
    }

    /// 两张纯色图片做相邻片段（红 → 绿），切点在第 30 帧
    fn two_color_doc(kind: &str, duration: i64) -> (opencut_core::ProjectDoc, Vec<std::path::PathBuf>) {
        use opencut_core::{ClipKind, MediaAsset, MediaKind, ProjectDoc, TimelineItem, TransitionItem};
        let id = uuid::Uuid::new_v4().simple().to_string();
        let mut paths = Vec::new();
        let mut doc = ProjectDoc::new("transition");
        for (name, rgba) in [("red", [255u8, 0, 0, 255]), ("green", [0, 255, 0, 255])] {
            let p = std::env::temp_dir().join(format!("opencut_tr_{id}_{name}.png"));
            let png = opencut_media_io::encode_rgba_to_png(&RgbaFrame::solid(64, 64, rgba)).unwrap();
            std::fs::write(&p, png).unwrap();
            doc.assets.push(MediaAsset {
                id: name.into(),
                kind: MediaKind::Image,
                name: name.into(),
                src: p.to_string_lossy().to_string(),
                original_file_path: Some(p.to_string_lossy().to_string()),
                duration_sec: None,
                width: Some(64),
                height: Some(64),
                fps: None,
                source_content_hash: None,
            });
            paths.push(p);
        }
        let tl = &mut doc.timelines[0];
        tl.fps = 30;
        tl.width = 64;
        tl.height = 64;
        for (cid, asset, start) in [("a", "red", 0), ("b", "green", 30)] {
            tl.items.push(TimelineItem {
                id: cid.into(),
                kind: ClipKind::Image,
                track_id: "V1".into(),
                start_frame: start,
                duration_in_frames: 30,
                src_in_frame: 0,
                playback_rate: 1.0,
                source_asset_id: Some(asset.into()),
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
        }
        tl.transitions.push(TransitionItem {
            id: "t".into(),
            r#type: kind.into(),
            duration_in_frames: duration,
            outgoing_item_id: "a".into(),
            incoming_item_id: "b".into(),
            track_id: "V1".into(),
            enabled: true,
        });
        (doc, paths)
    }

    fn px(frame: &RgbaFrame, x: usize, y: usize) -> (i32, i32, i32) {
        let i = (y * frame.width as usize + x) * 4;
        (frame.data[i] as i32, frame.data[i + 1] as i32, frame.data[i + 2] as i32)
    }

    #[test]
    fn timeline_transitions_render_centered_on_cut() {
        let mut comp = GpuCompositor::new().expect("init GPU compositor");

        // 叠化 20 帧：时间窗 [20, 40)，第 29 帧为窗内第 9 帧，进度 (9+0.5)/20 = 0.475
        let (doc, paths) = two_color_doc("crossfade", 20);
        let before = comp.render_timeline_frame(&doc, 10, 64, 64).unwrap().frame;
        let mid = comp.render_timeline_frame(&doc, 29, 64, 64).unwrap().frame;
        let after = comp.render_timeline_frame(&doc, 45, 64, 64).unwrap().frame;
        assert_eq!(px(&before, 32, 32).0 > 240, true);
        let (r, g, _) = px(&mid, 32, 32);
        assert!((r - 134).abs() <= 6 && (g - 121).abs() <= 6, "叠化进度 0.475: r={r} g={g}");
        assert!(px(&after, 32, 32).1 > 240);
        // 切点前（第 25 帧，窗内）已开始出现绿色：转场以切点为中心
        assert!(px(&comp.render_timeline_frame(&doc, 25, 64, 64).unwrap().frame, 32, 32).1 > 40);
        paths.iter().for_each(|p| { let _ = std::fs::remove_file(p); });

        // 左擦除：窗中点左半仍是红、右半已是绿
        let (doc, paths) = two_color_doc("wipe-left", 20);
        let wipe = comp.render_timeline_frame(&doc, 30, 64, 64).unwrap().frame;
        assert!(px(&wipe, 8, 32).0 > 240 && px(&wipe, 8, 32).1 < 10, "左侧应仍为旧画面");
        assert!(px(&wipe, 60, 32).1 > 240 && px(&wipe, 60, 32).0 < 10, "右侧应已擦出新画面");
        paths.iter().for_each(|p| { let _ = std::fs::remove_file(p); });

        // 闪黑：窗中点接近全黑
        let (doc, paths) = two_color_doc("dip-black", 20);
        let dip = comp.render_timeline_frame(&doc, 29, 64, 64).unwrap().frame;
        let (r, g, _) = px(&dip, 32, 32);
        assert!(r < 30 && g < 30, "闪黑中点应接近黑: r={r} g={g}");
        paths.iter().for_each(|p| { let _ = std::fs::remove_file(p); });

        // 左滑动：窗中点左半为旧画面右半部分、右半为新画面
        let (doc, paths) = two_color_doc("slide-left", 20);
        let slide = comp.render_timeline_frame(&doc, 30, 64, 64).unwrap().frame;
        assert!(px(&slide, 10, 32).0 > 240 && px(&slide, 54, 32).1 > 240);
        paths.iter().for_each(|p| { let _ = std::fs::remove_file(p); });
    }

    #[test]
    fn per_clip_lut_is_applied() {
        let mut comp = GpuCompositor::new().expect("init GPU compositor");
        let (mut doc, paths) = two_color_doc("crossfade", 0);
        // 2x2x2 的「通道交换」LUT：输出 = (g, r, b)，红色输入应变成绿色
        let lut = std::env::temp_dir().join(format!("opencut_swap_{}.cube", uuid::Uuid::new_v4().simple()));
        let mut cube = String::from("LUT_3D_SIZE 2\n");
        for b in 0..2 { for g in 0..2 { for r in 0..2 { cube.push_str(&format!("{} {} {}\n", g, r, b)); } } }
        std::fs::write(&lut, cube).unwrap();
        doc.timelines[0].items[0].filters.lut_path = Some(lut.to_string_lossy().to_string());
        doc.timelines[0].items[0].filters.lut_strength = 1.0;
        let f = comp.render_timeline_frame(&doc, 10, 64, 64).unwrap().frame;
        let (r, g, _) = px(&f, 32, 32);
        assert!(g > 230 && r < 25, "LUT 应把红色映射为绿色: r={r} g={g}");
        let _ = std::fs::remove_file(&lut);
        paths.iter().for_each(|p| { let _ = std::fs::remove_file(p); });
    }

    #[test]
    fn timeline_render_evaluates_transform_keyframes() {
        use opencut_core::TransformKeyframe;
        let mut comp = GpuCompositor::new().expect("init GPU compositor");
        let (mut doc, paths) = two_color_doc("crossfade", 0);
        // 左 30% 红、其余绿的图片替换第一段素材
        let mut data = Vec::with_capacity(64 * 64 * 4);
        for _y in 0..64 {
            for x in 0..64 {
                data.extend_from_slice(if x < 19 { &[255u8, 0, 0, 255] } else { &[0, 255, 0, 255] });
            }
        }
        let png = opencut_media_io::encode_rgba_to_png(&RgbaFrame { width: 64, height: 64, data }).unwrap();
        std::fs::write(&paths[0], png).unwrap();
        doc.timelines[0].items[0].transform.keyframes = vec![
            TransformKeyframe { frame: 0, prop: "scale".into(), value: 1.0, easing: "linear".into() },
            TransformKeyframe { frame: 29, prop: "scale".into(), value: 3.0, easing: "linear".into() },
        ];
        let start = comp.render_timeline_frame(&doc, 0, 64, 64).unwrap().frame;
        let end = comp.render_timeline_frame(&doc, 29, 64, 64).unwrap().frame;
        assert!(px(&start, 3, 32).0 > 240, "未放大时左边缘为红");
        // 放大 3 倍后左边缘采样源 x≈(0.05-0.5)/3+0.5≈0.35 → 绿
        assert!(px(&end, 3, 32).1 > 240, "放大后左边缘应变为绿");
        paths.iter().for_each(|p| { let _ = std::fs::remove_file(p); });
    }

    #[test]
    fn inspects_openchatcut_glsl_es300_contract() {
        let vignette = r#"
#version 300 es
precision highp float;
uniform sampler2D u_input;
uniform float u_amount;
uniform float u_softness;
in vec2 v_texCoord;
out vec4 fragColor;
void main() { fragColor = texture(u_input, v_texCoord); }
"#;
        let info = inspect_openchatcut_glsl(vignette);
        assert!(info.version_es300);
        assert!(info.has_main);
        assert_eq!(info.uniforms.len(), 3);
        assert_eq!(info.uniforms[0].name, "u_input");
    }
}
