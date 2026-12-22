//! 基于 `cosmic-text` 的跨平台单一真值文字/字幕光栅化器
//!
//! macOS 自动使用 CoreText/系统字体（含 PingFang SC、Hiragino Sans、SF Pro），
//! Windows 自动使用 DirectWrite 字体，输出带 Alpha 通道的 `RgbaFrame` 直接送入 `wgpu` 合成树，
//! 确保实时预览与最终导出 100% 像素级一致。

use cosmic_text::{Align, Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache, Weight, Wrap};
use opencut_core::{parse_hex_color, CaptionStyle};
use opencut_media_io::RgbaFrame;
use std::sync::{Mutex, OnceLock};

struct TextEngineState {
    font_system: FontSystem,
    swash_cache: SwashCache,
    /// 锁定一款字库完整的无衬线中文字体族，避免回退到宋体/韩文字体导致混拼
    primary_family: Option<String>,
    /// 主字体实际存在的常规/粗体字重。
    /// 关键原因：`cosmic-text` 匹配字重优先级高于字体族名，macOS `PingFang SC` 最高只有
    /// `Weight(600)` (Semibold)，若硬传 `Weight::BOLD (700)` 会跳过苹方直接回退到
    /// `Songti SC Bold (700)` + `Apple SD Gothic Neo Bold (700)`，造成一行字幕宋体+黑体混拼！
    regular_weight: Weight,
    bold_weight: Weight,
}

/// 兜底：部分 macOS 环境 `fontdb` 默认未扫描 `/System/Library/AssetsV2`，
/// 若尚未载入 `PingFang SC` 则按版本降序扫描最新一份 `PingFang.ttc`。
#[cfg(target_os = "macos")]
fn ensure_macos_pingfang_loaded(font_system: &mut FontSystem) {
    let has_pingfang = font_system.db().faces().any(|face| {
        face.families
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("PingFang SC"))
    });
    if has_pingfang {
        return;
    }
    let assets_root = std::path::Path::new("/System/Library/AssetsV2");
    let Ok(entries) = std::fs::read_dir(assets_root) else {
        return;
    };
    let mut font_dirs: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("com_apple_MobileAsset_Font"))
        })
        .collect();
    font_dirs.sort_by(|a, b| b.file_name().cmp(&a.file_name()));

    for dir in font_dirs {
        let Ok(sub_entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for sub in sub_entries.flatten() {
            let candidate = sub.path().join("AssetData").join("PingFang.ttc");
            if candidate.is_file() && font_system.db_mut().load_font_file(&candidate).is_ok() {
                return;
            }
        }
    }
}

/// 按平台优先级选择一款字库完整的简体无衬线黑体，确保整句中文字形风格 100% 统一
fn pick_cjk_sans_family(font_system: &FontSystem) -> Option<String> {
    #[cfg(target_os = "macos")]
    const CANDIDATES: &[&str] = &[
        "PingFang SC",
        "Hiragino Sans GB",
        "Heiti SC",
        "STHeiti",
        "Noto Sans CJK SC",
    ];
    #[cfg(target_os = "windows")]
    const CANDIDATES: &[&str] = &[
        "Microsoft YaHei",
        "Microsoft YaHei UI",
        "SimHei",
        "Noto Sans CJK SC",
    ];
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    const CANDIDATES: &[&str] = &[
        "Noto Sans CJK SC",
        "Source Han Sans SC",
        "WenQuanYi Micro Hei",
        "DejaVu Sans",
    ];

    for &candidate in CANDIDATES {
        let found = font_system.db().faces().any(|face| {
            face.families
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case(candidate))
        });
        if found {
            return Some(candidate.to_string());
        }
    }
    None
}

/// 从指定字体族实际存在的常规体（Non-Italic）字面中，挑出最接近 `target` 的真实字重
fn pick_closest_weight(font_system: &FontSystem, family: &str, target: Weight) -> Weight {
    font_system
        .db()
        .faces()
        .filter(|face| {
            face.style == cosmic_text::Style::Normal
                && face
                    .families
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case(family))
        })
        .map(|face| face.weight)
        .min_by_key(|w| {
            let diff = w.0.abs_diff(target.0);
            // 距离相同时略偏更粗（如目标 700 时 600 优于 800 以外不触发；目标 400 时精确 400 胜出）
            (diff, std::cmp::Reverse(w.0))
        })
        .unwrap_or(target)
}

fn global_text_engine() -> &'static Mutex<TextEngineState> {
    static ENGINE: OnceLock<Mutex<TextEngineState>> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let mut font_system = FontSystem::new();
        #[cfg(target_os = "macos")]
        ensure_macos_pingfang_loaded(&mut font_system);
        let primary_family = pick_cjk_sans_family(&font_system);
        let (regular_weight, bold_weight) = if let Some(ref fam) = primary_family {
            font_system.db_mut().set_sans_serif_family(fam.clone());
            (
                pick_closest_weight(&font_system, fam, Weight::NORMAL),
                pick_closest_weight(&font_system, fam, Weight::BOLD),
            )
        } else {
            (Weight::NORMAL, Weight::BOLD)
        };
        Mutex::new(TextEngineState {
            font_system,
            swash_cache: SwashCache::new(),
            primary_family,
            regular_weight,
            bold_weight,
        })
    })
}

fn alpha_blend_pixel(buf: &mut [u8], width: u32, height: u32, x: i32, y: i32, r: u8, g: u8, b: u8, a: u8) {
    if a == 0 || x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
        return;
    }
    let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
    let src_a = (a as f32) / 255.0;
    let dst_a = (buf[idx + 3] as f32) / 255.0;
    let out_a = src_a + dst_a * (1.0 - src_a);
    if out_a <= 1e-6 {
        return;
    }
    let blend = |src: u8, dst: u8| -> u8 {
        let s = (src as f32) * src_a;
        let d = (dst as f32) * dst_a * (1.0 - src_a);
        ((s + d) / out_a).clamp(0.0, 255.0).round() as u8
    };
    buf[idx] = blend(r, buf[idx]);
    buf[idx + 1] = blend(g, buf[idx + 1]);
    buf[idx + 2] = blend(b, buf[idx + 2]);
    buf[idx + 3] = (out_a * 255.0).clamp(0.0, 255.0).round() as u8;
}

/// 将文字光栅化为与画布同尺寸的透明 RGBA 纹理（默认「底框」字幕样式，位于底部安全区）
pub fn rasterize_text_overlay(width: u32, height: u32, text: &str) -> RgbaFrame {
    rasterize_caption(width, height, text, &CaptionStyle::default())
}

/// 一行内宽度为 `2k+1` 的滑动窗口最大值（单调队列，O(n)）
fn row_window_max(row: &[u8], k: usize, out: &mut [u8]) {
    let n = row.len();
    let mut dq: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
    let mut next = 0usize;
    for i in 0..n {
        let hi = (i + k).min(n - 1);
        while next <= hi {
            while dq.back().is_some_and(|&j| row[j] <= row[next]) {
                dq.pop_back();
            }
            dq.push_back(next);
            next += 1;
        }
        while dq.front().is_some_and(|&j| j + k < i) {
            dq.pop_front();
        }
        out[i] = dq.front().map(|&j| row[j]).unwrap_or(0);
    }
}

/// 对 alpha 遮罩做半径 r 的圆形膨胀（外描边）
fn dilate_disc(mask: &[u8], w: usize, h: usize, r: usize) -> Vec<u8> {
    let mut out = vec![0u8; w * h];
    let mut tmp = vec![0u8; w];
    // 每个纵向偏移 dy 对应圆盘在该行的半宽；同一半宽的行窗口最大值只算一次
    let mut by_half: std::collections::HashMap<usize, Vec<u8>> = std::collections::HashMap::new();
    for dy in 0..=r {
        let half = (((r * r - dy * dy) as f64).sqrt()).floor() as usize;
        by_half.entry(half).or_insert_with(|| {
            let mut rows = vec![0u8; w * h];
            for y in 0..h {
                row_window_max(&mask[y * w..(y + 1) * w], half, &mut tmp);
                rows[y * w..(y + 1) * w].copy_from_slice(&tmp);
            }
            rows
        });
    }
    for dy in 0..=r {
        let half = (((r * r - dy * dy) as f64).sqrt()).floor() as usize;
        let rows = &by_half[&half];
        for y in 0..h {
            for sy in [y.checked_sub(dy), (y + dy < h).then_some(y + dy)].into_iter().flatten() {
                let (dst, src) = (y * w, sy * w);
                for x in 0..w {
                    let v = rows[src + x];
                    if v > out[dst + x] {
                        out[dst + x] = v;
                    }
                }
            }
        }
    }
    out
}

/// 按字幕样式光栅化：字号 / 颜色 / 外描边 / 背景框 / 投影 / 垂直位置均按画面尺寸换算，
/// 输出与画布同尺寸的透明 RGBA，导出与精绘共用
pub fn rasterize_caption(width: u32, height: u32, text: &str, style: &CaptionStyle) -> RgbaFrame {
    let w = width.max(2);
    let h = height.max(2);
    let mut data = vec![0_u8; (w as usize) * (h as usize) * 4];
    let trimmed = text.trim();
    let empty = |data: Vec<u8>| RgbaFrame { width: w, height: h, data };
    if trimmed.is_empty() {
        return empty(data);
    }

    let font_size = ((h as f32) * style.font_scale.clamp(0.02, 0.2)).clamp(10.0, 200.0);
    let line_height = font_size * 1.32;
    let max_box_width = ((w as f32) * style.max_width.clamp(0.3, 1.0)).max(80.0);
    let fill = parse_hex_color(&style.color).unwrap_or([255, 255, 255, 255]);
    let stroke = parse_hex_color(&style.stroke_color).unwrap_or([0, 0, 0, 255]);
    let background = style.background.as_deref().and_then(parse_hex_color);
    let stroke_r = (style.stroke_width.clamp(0.0, 0.3) * font_size).round() as usize;

    let mut guard = global_text_engine().lock().expect("text engine mutex poisoned");
    let TextEngineState {
        ref mut font_system,
        ref mut swash_cache,
        ref primary_family,
        regular_weight,
        bold_weight,
    } = *guard;
    let mut buffer = Buffer::new(font_system, Metrics::new(font_size, line_height));
    buffer.set_wrap(font_system, Wrap::WordOrGlyph);
    buffer.set_size(font_system, Some(max_box_width), Some((h as f32) * 0.5));
    let base_attrs = match primary_family.as_deref() {
        Some(fam) => Attrs::new().family(Family::Name(fam)),
        None => Attrs::new().family(Family::SansSerif),
    };
    let attrs = base_attrs.weight(if style.bold { bold_weight } else { regular_weight });
    buffer.set_text(font_system, trimmed, &attrs, Shaping::Advanced);
    for line in buffer.lines.iter_mut() {
        line.set_align(Some(Align::Center));
    }
    buffer.shape_until_scroll(font_system, false);

    // 1. 收集字形像素与真实边界框
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    let mut glyph_pixels: Vec<(i32, i32, u8)> = Vec::new();
    buffer.draw(font_system, swash_cache, Color::rgb(255, 255, 255), |x, y, pw, ph, color| {
        let alpha = color.a();
        if alpha == 0 {
            return;
        }
        for dy in 0..ph as i32 {
            for dx in 0..pw as i32 {
                let (px, py) = (x + dx, y + dy);
                min_x = min_x.min(px);
                min_y = min_y.min(py);
                max_x = max_x.max(px);
                max_y = max_y.max(py);
                glyph_pixels.push((px, py, alpha));
            }
        }
    });
    drop(guard);
    if glyph_pixels.is_empty() || min_x > max_x || min_y > max_y {
        return empty(data);
    }

    // 2. 布局：水平居中，字幕块垂直中心落在 position_y，且不出画
    let text_w = max_x - min_x + 1;
    let text_h = max_y - min_y + 1;
    let pad_x = if background.is_some() { ((font_size * 0.55).round() as i32).max(8) } else { 0 };
    let pad_y = if background.is_some() { ((font_size * 0.28).round() as i32).max(4) } else { 0 };
    let margin = stroke_r as i32 + pad_y + ((h as f32) * 0.02) as i32;
    let center_y = ((h as f32) * style.position_y.clamp(0.0, 1.0)) as i32;
    let top = (center_y - text_h / 2).clamp(margin, (h as i32 - margin - text_h).max(margin));
    let origin_x = ((w as i32) - text_w) / 2 - min_x;
    let origin_y = top - min_y;

    // 3. 字形遮罩（含描边余量）
    let ext = stroke_r as i32 + 3;
    let (mx0, my0) = (min_x + origin_x - ext, min_y + origin_y - ext);
    let (mw, mh) = ((text_w + 2 * ext) as usize, (text_h + 2 * ext) as usize);
    let mut mask = vec![0u8; mw * mh];
    for &(gx, gy, a) in &glyph_pixels {
        let (lx, ly) = ((gx + origin_x - mx0) as usize, (gy + origin_y - my0) as usize);
        let idx = ly * mw + lx;
        mask[idx] = mask[idx].max(a);
    }
    let outline = (stroke_r > 0).then(|| dilate_disc(&mask, mw, mh, stroke_r));

    // 4. 背景框
    if let Some(bg) = background {
        let (x0, y0) = ((min_x + origin_x - pad_x).max(0), (min_y + origin_y - pad_y).max(0));
        let (x1, y1) = ((max_x + origin_x + pad_x).min(w as i32 - 1), (max_y + origin_y + pad_y).min(h as i32 - 1));
        for y in y0..=y1 {
            for x in x0..=x1 {
                alpha_blend_pixel(&mut data, w, h, x, y, bg[0], bg[1], bg[2], bg[3]);
            }
        }
    }
    let scaled = |a: u8, k: u8| ((a as u16 * k as u16) / 255) as u8;
    // 5. 投影（基于描边后的轮廓，偏移约字号的 4%）
    if style.shadow {
        let src = outline.as_ref().unwrap_or(&mask);
        let off = ((font_size * 0.04).round() as i32).max(1);
        for ly in 0..mh {
            for lx in 0..mw {
                let a = src[ly * mw + lx];
                if a > 0 {
                    alpha_blend_pixel(&mut data, w, h, mx0 + lx as i32 + off, my0 + ly as i32 + off, 0, 0, 0, a / 2);
                }
            }
        }
    }
    // 6. 外描边 + 填充
    if let Some(outline) = &outline {
        for ly in 0..mh {
            for lx in 0..mw {
                let a = outline[ly * mw + lx];
                if a > 0 {
                    alpha_blend_pixel(&mut data, w, h, mx0 + lx as i32, my0 + ly as i32, stroke[0], stroke[1], stroke[2], scaled(a, stroke[3]));
                }
            }
        }
    }
    for ly in 0..mh {
        for lx in 0..mw {
            let a = mask[ly * mw + lx];
            if a > 0 {
                alpha_blend_pixel(&mut data, w, h, mx0 + lx as i32, my0 + ly as i32, fill[0], fill[1], fill[2], scaled(a, fill[3]));
            }
        }
    }
    empty(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterizes_bilingual_caption_into_bottom_safe_zone() {
        let frame = rasterize_text_overlay(640, 360, "OpenCut 本地字幕渲染 2026");
        assert_eq!(frame.data.len(), 640 * 360 * 4);
        let non_empty_bottom = (200..360)
            .flat_map(|y| (0..640).map(move |x| (x, y)))
            .filter(|&(x, y)| frame.data[(y * 640 + x) * 4 + 3] > 200)
            .count();
        assert!(
            non_empty_bottom > 200,
            "expected visible rasterized text pixels in bottom zone, got {non_empty_bottom}"
        );
    }

    #[test]
    fn caption_styles_change_position_color_and_outline() {
        let px = |f: &RgbaFrame, x: usize, y: usize| {
            let i = (y * f.width as usize + x) * 4;
            [f.data[i], f.data[i + 1], f.data[i + 2], f.data[i + 3]]
        };
        let rows_with_ink = |f: &RgbaFrame| -> (usize, usize) {
            let ys: Vec<usize> = (0..f.height as usize)
                .filter(|&y| (0..f.width as usize).any(|x| px(f, x, y)[3] > 200))
                .collect();
            (*ys.first().unwrap(), *ys.last().unwrap())
        };
        let yellow = opencut_core::caption_preset("bold-yellow").unwrap();
        let f = rasterize_caption(640, 360, "醒目黄字字幕", &yellow);
        // 存在黄色填充像素与黑色描边像素
        let all: Vec<[u8; 4]> = (0..360).flat_map(|y| (0..640).map(move |x| (x, y))).map(|(x, y)| px(&f, x, y)).collect();
        assert!(all.iter().any(|p| p[0] > 230 && p[1] > 190 && p[2] < 40 && p[3] > 230), "应有黄色字形");
        assert!(all.iter().any(|p| p[0] < 30 && p[1] < 30 && p[2] < 30 && p[3] > 230), "应有黑色外描边");

        // 位置：big-center 字幕块中心约在 72% 高度，底框预设约在 86%
        let big = rasterize_caption(640, 360, "位置测试", &opencut_core::caption_preset("big-center").unwrap());
        let (t, b) = rows_with_ink(&big);
        let center = (t + b) as f32 / 2.0 / 360.0;
        assert!((center - 0.72).abs() < 0.05, "big-center 中心 {center}");
        let boxed = rasterize_caption(640, 360, "位置测试", &opencut_core::caption_preset("boxed").unwrap());
        let (t2, b2) = rows_with_ink(&boxed);
        assert!(((t2 + b2) as f32 / 2.0 / 360.0) > 0.8);
    }

    #[test]
    fn chinese_caption_uses_single_consistent_font_face() {
        let samples = [
            "说哎不对我想问一个问题啊就是为什么我最之前面",
            "OpenCut 本地字幕 2026 说哎不对啊",
        ];
        let mut guard = global_text_engine().lock().expect("text engine mutex poisoned");
        let TextEngineState {
            ref mut font_system,
            ref primary_family,
            regular_weight,
            bold_weight,
            ..
        } = *guard;
        let primary = primary_family
            .as_deref()
            .expect("should resolve a CJK sans-serif family");

        for sample in samples {
            for bold in [false, true] {
                let mut buffer = Buffer::new(font_system, Metrics::new(42.0, 56.0));
                buffer.set_wrap(font_system, Wrap::WordOrGlyph);
                buffer.set_size(font_system, Some(1600.0), Some(300.0));
                let weight = if bold { bold_weight } else { regular_weight };
                let attrs = Attrs::new().family(Family::Name(primary)).weight(weight);
                buffer.set_text(font_system, sample, &attrs, Shaping::Advanced);
                buffer.shape_until_scroll(font_system, false);

                let mut font_ids = std::collections::HashSet::new();
                let mut glyph_count = 0usize;
                for run in buffer.layout_runs() {
                    for g in run.glyphs.iter() {
                        font_ids.insert(g.font_id);
                        glyph_count += 1;
                    }
                }
                assert_eq!(glyph_count, sample.chars().count(), "每个字符都应正常整形");
                assert_eq!(
                    font_ids.len(),
                    1,
                    "整句字幕应落在同一字体面（primary={primary}, bold={bold}, weight={weight:?}），实际命中 {} 个: {:?}",
                    font_ids.len(),
                    font_ids
                        .iter()
                        .map(|id| font_system.db().face(*id).map(|f| (&f.families, f.weight)))
                        .collect::<Vec<_>>()
                );
                let only_id = *font_ids.iter().next().unwrap();
                let face = font_system.db().face(only_id).unwrap();
                assert!(
                    face.families
                        .iter()
                        .any(|(n, _)| n.eq_ignore_ascii_case(primary)),
                    "实际命中的字体 {:?} 应属于主字体族 {primary}",
                    face.families
                );
            }
        }
    }
}
