//! WGSL 多轨合成着色器、双输入转场着色器与 OpenChatCut GLSL ES 3.00 契约反射

use serde::{Deserialize, Serialize};

/// 主多轨图层合成着色器：
/// - 逆向 2D 仿射变换（位移/缩放/旋转）
/// - 基础调色（亮度/对比度/饱和度）
/// - 3D `.cube` LUT 采样混合
/// - Alpha 不透明度输出（配合硬件 ALPHA_BLENDING 叠层）
pub const COMPOSITE_WGSL: &str = r#"
struct LayerUniforms {
    // x, y (画布百分比，如 0.0 表示居中), scale_x, scale_y
    transform_a: vec4<f32>,
    // rotation_rad, opacity, aspect_ratio, lut_strength
    transform_b: vec4<f32>,
    // brightness, contrast, saturation, blur_sigma（源纹理像素）
    color_grade: vec4<f32>,
    // 输出画面可见矩形 x0, y0, x1, y1（擦除类转场）
    clip_rect: vec4<f32>,
    // 源纹理保留区域 x0, y0, x1, y1（画面裁剪）
    crop_rect: vec4<f32>,
};

@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_sampler: sampler;
@group(0) @binding(2) var lut_tex: texture_3d<f32>;
@group(0) @binding(3) var lut_sampler: sampler;
@group(0) @binding(4) var<uniform> u: LayerUniforms;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>( 3.0,  1.0),
        vec2<f32>(-1.0,  1.0),
    );
    var uvs = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 2.0),
        vec2<f32>(2.0, 0.0),
        vec2<f32>(0.0, 0.0),
    );
    var out: VsOut;
    out.pos = vec4<f32>(positions[idx], 0.0, 1.0);
    out.uv = uvs[idx];
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    if (in.uv.x < u.clip_rect.x || in.uv.x > u.clip_rect.z || in.uv.y < u.clip_rect.y || in.uv.y > u.clip_rect.w) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    let tx = u.transform_a.x / 100.0;
    let ty = u.transform_a.y / 100.0;
    let sx = max(abs(u.transform_a.z), 0.001);
    let sy = max(abs(u.transform_a.w), 0.001);
    let angle = u.transform_b.x;
    let opacity = clamp(u.transform_b.y, 0.0, 1.0);
    let aspect = max(u.transform_b.z, 0.001);
    let lut_strength = clamp(u.transform_b.w, 0.0, 1.0);

    // 逆向变换：先减位移，按画布宽高比修正旋转，再逆缩放
    var centered = in.uv - vec2<f32>(0.5 + tx, 0.5 + ty);
    centered.x *= aspect;
    let c = cos(-angle);
    let s = sin(-angle);
    let rotated = vec2<f32>(
        centered.x * c - centered.y * s,
        centered.x * s + centered.y * c,
    );
    let sample_uv = vec2<f32>(rotated.x / (aspect * sx) + 0.5, rotated.y / sy + 0.5);

    if (sample_uv.x < 0.0 || sample_uv.x > 1.0 || sample_uv.y < 0.0 || sample_uv.y > 1.0) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    if (sample_uv.x < u.crop_rect.x || sample_uv.x > u.crop_rect.z || sample_uv.y < u.crop_rect.y || sample_uv.y > u.crop_rect.w) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }

    var color = textureSampleLevel(src_tex, src_sampler, sample_uv, 0.0);

    // 高斯模糊（与预览 CSS blur 对齐）：7x7 采样，步长 0.75σ 覆盖 ±2.25σ
    let sigma = u.color_grade.w;
    if (sigma > 0.25) {
        let texel = 1.0 / vec2<f32>(textureDimensions(src_tex, 0));
        let step = sigma * 0.75;
        var acc = vec4<f32>(0.0);
        var wsum = 0.0;
        for (var iy: i32 = -3; iy <= 3; iy = iy + 1) {
            for (var ix: i32 = -3; ix <= 3; ix = ix + 1) {
                let d = vec2<f32>(f32(ix), f32(iy)) * step;
                let w = exp(-dot(d, d) / (2.0 * sigma * sigma));
                let uv = clamp(sample_uv + d * texel, vec2<f32>(0.0), vec2<f32>(1.0));
                acc += textureSampleLevel(src_tex, src_sampler, uv, 0.0) * w;
                wsum += w;
            }
        }
        color = acc / max(wsum, 1e-5);
    }

    // 基础调色：亮度 -> 对比度 -> 饱和度
    let brightness = u.color_grade.x;
    let contrast = u.color_grade.y;
    let saturation = u.color_grade.z;

    var rgb = color.rgb * brightness;
    rgb = (rgb - vec3<f32>(0.5)) * contrast + vec3<f32>(0.5);
    let luma = dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    rgb = mix(vec3<f32>(luma), rgb, saturation);
    rgb = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));

    // 可选 3D LUT 采样混合
    if (lut_strength > 0.001) {
        let lut_rgb = textureSample(lut_tex, lut_sampler, rgb).rgb;
        rgb = mix(rgb, lut_rgb, lut_strength);
    }

    return vec4<f32>(rgb, color.a * opacity);
}
"#;

/// 双输入 GPU 转场着色器（0=crossfade, 1=wipe-left, 2=zoom-in, 3=slide-left）
pub const TRANSITION_WGSL: &str = r#"
struct TransitionUniforms {
    progress: f32,
    kind: u32,
    _pad0: u32,
    _pad1: u32,
};

@group(0) @binding(0) var out_tex: texture_2d<f32>;
@group(0) @binding(1) var in_tex: texture_2d<f32>;
@group(0) @binding(2) var tex_sampler: sampler;
@group(0) @binding(3) var<uniform> u: TransitionUniforms;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>( 3.0,  1.0),
        vec2<f32>(-1.0,  1.0),
    );
    var uvs = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 2.0),
        vec2<f32>(2.0, 0.0),
        vec2<f32>(0.0, 0.0),
    );
    var out: VsOut;
    out.pos = vec4<f32>(positions[idx], 0.0, 1.0);
    out.uv = uvs[idx];
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let p = clamp(u.progress, 0.0, 1.0);
    let a = textureSample(out_tex, tex_sampler, in.uv);
    let b = textureSample(in_tex, tex_sampler, in.uv);

    if (u.kind == 1u) {
        // wipe-left
        let mask = smoothstep(p - 0.03, p + 0.03, in.uv.x);
        return mix(b, a, mask);
    } else if (u.kind == 2u) {
        // zoom-in
        let zoom_uv = (in.uv - vec2<f32>(0.5)) / (1.0 + p * 0.35) + vec2<f32>(0.5);
        let a_zoom = textureSample(out_tex, tex_sampler, clamp(zoom_uv, vec2<f32>(0.0), vec2<f32>(1.0)));
        return mix(a_zoom, b, p);
    } else if (u.kind == 3u) {
        // slide-left
        let uv_out = vec2<f32>(in.uv.x + p, in.uv.y);
        let uv_in = vec2<f32>(in.uv.x - (1.0 - p), in.uv.y);
        if (in.uv.x < 1.0 - p) {
            return textureSample(out_tex, tex_sampler, uv_out);
        }
        return textureSample(in_tex, tex_sampler, uv_in);
    }
    // default: crossfade
    return mix(a, b, p);
}
"#;

/// OpenChatCut GLSL ES 3.00 `.frag` Uniform 反射信息（为自定义 FX/Transition 迁移提供统一契约）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GlslUniformDecl {
    pub ty: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlslShaderReflection {
    pub version_es300: bool,
    pub uniforms: Vec<GlslUniformDecl>,
    pub has_main: bool,
}

/// 解析 OpenChatCut `#version 300 es` 片段着色器的 Uniform 契约与入口校验
pub fn inspect_openchatcut_glsl(source: &str) -> GlslShaderReflection {
    let mut version_es300 = false;
    let mut uniforms = Vec::new();
    for raw in source.lines() {
        let line = raw.trim();
        if line.starts_with("#version 300 es") {
            version_es300 = true;
            continue;
        }
        if let Some(rest) = line.strip_prefix("uniform ") {
            let clean = rest.trim_end_matches(';').trim();
            let mut parts = clean.split_whitespace();
            if let (Some(ty), Some(name)) = (parts.next(), parts.next()) {
                uniforms.push(GlslUniformDecl {
                    ty: ty.to_string(),
                    name: name.to_string(),
                });
            }
        }
    }
    let has_main = source.contains("void main()");
    GlslShaderReflection {
        version_es300,
        uniforms,
        has_main,
    }
}
