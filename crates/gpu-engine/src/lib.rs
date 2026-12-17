//! Rust `wgpu` GPU 实时合成引擎
//!
//! 跨平台统一基于 `wgpu`（macOS Metal / Windows DX12-Vulkan），
//! 完整支持多轨叠层、2D 仿射变换、基础调色、`.cube` 3D LUT、双输入转场与源帧 LRU 缓存。

pub mod compositor;
pub mod lut;
pub mod shaders;
pub mod text_raster;

pub use compositor::{CompositeLayerInput, GpuCompositor, RenderedTimelineFrame};
pub use lut::CubeLut3D;
pub use shaders::{inspect_openchatcut_glsl, GlslShaderReflection, GlslUniformDecl};
pub use text_raster::rasterize_text_overlay;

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
                frame: red.clone(),
                transform: ClipTransform::default(),
                filters: ClipFilters::default(),
                lut_strength: 0.0,
            },
            CompositeLayerInput {
                frame: green.clone(),
                transform: ClipTransform {
                    opacity: 0.5,
                    ..ClipTransform::default()
                },
                filters: ClipFilters::default(),
                lut_strength: 0.0,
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
