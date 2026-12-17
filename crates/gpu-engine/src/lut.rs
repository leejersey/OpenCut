//! Adobe `.cube` 3D LUT 解析与 `wgpu` 4 通道适配
//!
//! 注意：`wgpu` 不支持 3 通道 `RGB32F` 纹理，因此本模块在解析 `.cube` 时统一补齐 Alpha 通道，
//! 输出可直接上传为 `wgpu::TextureDimension::D3` (`Rgba8Unorm`) 的线性滤波查找表。

use crate::{GpuEngineError, GpuResult};

#[derive(Debug, Clone)]
pub struct CubeLut3D {
    pub size: u32,
    /// `size * size * size * 4` 字节的 RGBA8 数据（R 变化最快，G 次之，B 最慢，符合 `.cube` 规范）
    pub rgba8_data: Vec<u8>,
}

impl CubeLut3D {
    /// 生成 2×2×2 恒等 3D LUT（作为默认绑定，使着色器管线无需分支）
    pub fn identity() -> Self {
        let size = 2_u32;
        let mut data = Vec::with_capacity((size * size * size * 4) as usize);
        for b in 0..size {
            for g in 0..size {
                for r in 0..size {
                    data.push(if r == 0 { 0 } else { 255 });
                    data.push(if g == 0 { 0 } else { 255 });
                    data.push(if b == 0 { 0 } else { 255 });
                    data.push(255);
                }
            }
        }
        Self {
            size,
            rgba8_data: data,
        }
    }

    /// 解析 `.cube` 文本内容并转换为 4 通道 RGBA8 3D 纹理缓冲
    pub fn parse_cube(text: &str) -> GpuResult<Self> {
        let mut size: Option<u32> = None;
        let mut domain_min = [0.0_f32; 3];
        let mut domain_max = [1.0_f32; 3];
        let mut entries: Vec<[f32; 3]> = Vec::new();

        for raw_line in text.lines() {
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.is_empty() {
                continue;
            }
            match parts[0].to_ascii_uppercase().as_str() {
                "TITLE" => continue,
                "LUT_3D_SIZE" => {
                    if parts.len() < 2 {
                        return Err(GpuEngineError::Shader("LUT_3D_SIZE 缺少尺寸参数".into()));
                    }
                    let n: u32 = parts[1]
                        .parse()
                        .map_err(|_| GpuEngineError::Shader("非法 LUT_3D_SIZE".into()))?;
                    if !(2..=65).contains(&n) {
                        return Err(GpuEngineError::Shader(format!(
                            "不支持的 LUT_3D_SIZE: {n}（需在 2..=65）"
                        )));
                    }
                    size = Some(n);
                }
                "DOMAIN_MIN" if parts.len() >= 4 => {
                    for i in 0..3 {
                        if let Ok(v) = parts[i + 1].parse::<f32>() {
                            domain_min[i] = v;
                        }
                    }
                }
                "DOMAIN_MAX" if parts.len() >= 4 => {
                    for i in 0..3 {
                        if let Ok(v) = parts[i + 1].parse::<f32>() {
                            domain_max[i] = v;
                        }
                    }
                }
                _ if parts.len() >= 3 => {
                    if let (Ok(r), Ok(g), Ok(b)) = (
                        parts[0].parse::<f32>(),
                        parts[1].parse::<f32>(),
                        parts[2].parse::<f32>(),
                    ) {
                        entries.push([r, g, b]);
                    }
                }
                _ => {}
            }
        }

        let size = size.ok_or_else(|| GpuEngineError::Shader("缺少 LUT_3D_SIZE 声明".into()))?;
        let expected = (size as usize) * (size as usize) * (size as usize);
        if entries.len() != expected {
            return Err(GpuEngineError::Shader(format!(
                "LUT 条目数不匹配（期望 {expected}，实际 {}）",
                entries.len()
            )));
        }

        let mut rgba8_data = Vec::with_capacity(expected * 4);
        for [r, g, b] in entries {
            let norm = |v: f32, i: usize| -> u8 {
                let span = (domain_max[i] - domain_min[i]).max(1e-6);
                let t = ((v - domain_min[i]) / span).clamp(0.0, 1.0);
                (t * 255.0).round() as u8
            };
            rgba8_data.push(norm(r, 0));
            rgba8_data.push(norm(g, 1));
            rgba8_data.push(norm(b, 2));
            rgba8_data.push(255);
        }

        Ok(Self { size, rgba8_data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cube_and_pads_alpha_for_wgpu() {
        let sample = r#"
# Mini 2x2x2 inverted-red LUT
TITLE "Test"
LUT_3D_SIZE 2
0.0 0.0 0.0
1.0 0.0 0.0
0.0 1.0 0.0
1.0 1.0 0.0
0.0 0.0 1.0
1.0 0.0 1.0
0.0 1.0 1.0
1.0 1.0 1.0
"#;
        let lut = CubeLut3D::parse_cube(sample).expect("parse cube");
        assert_eq!(lut.size, 2);
        assert_eq!(lut.rgba8_data.len(), 2 * 2 * 2 * 4);
        assert_eq!(&lut.rgba8_data[0..4], &[0, 0, 0, 255]);
        assert_eq!(&lut.rgba8_data[28..32], &[255, 255, 255, 255]);
    }
}
