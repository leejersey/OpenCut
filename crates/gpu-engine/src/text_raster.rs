//! 基于 `cosmic-text` 的跨平台单一真值文字/字幕光栅化器
//!
//! macOS 自动使用 CoreText/系统字体（含 PingFang SC、Hiragino Sans、SF Pro），
//! Windows 自动使用 DirectWrite 字体，输出带 Alpha 通道的 `RgbaFrame` 直接送入 `wgpu` 合成树，
//! 确保实时预览与最终导出 100% 像素级一致。

use cosmic_text::{Align, Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent, Weight, Wrap};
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
    emoji_family: Option<&'static str>,
}

/// 按「是否要求 emoji 外观」切分：`❤️`、`☀️`、`1️⃣` 这类普通符号 + U+FE0F，中文字体里往往有单色字形，
/// 不单独指定 emoji 字体就会画成单色
fn split_emoji_presentation(text: &str) -> Vec<(&str, bool)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let at = |i: usize| chars.get(i).map_or(text.len(), |c| c.0);
    let (mut out, mut plain, mut i) = (Vec::new(), 0usize, 0usize);
    while i < chars.len() {
        if chars.get(i + 1).map(|c| c.1) != Some('\u{FE0F}') {
            i += 1;
            continue;
        }
        let mut end = i + 2;
        loop {
            match chars.get(end).map(|c| c.1) {
                Some('\u{20E3}' | '\u{FE0F}' | '\u{1F3FB}'..='\u{1F3FF}') => end += 1,
                Some('\u{200D}') if end + 1 < chars.len() => end += 2,
                _ => break,
            }
        }
        if at(i) > plain {
            out.push((&text[plain..at(i)], false));
        }
        out.push((&text[at(i)..at(end)], true));
        plain = at(end);
        i = end;
    }
    if plain < text.len() {
        out.push((&text[plain..], false));
    }
    out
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
        let emoji_family = ["Apple Color Emoji", "Segoe UI Emoji", "Noto Color Emoji"].into_iter().find(|name| {
            font_system.db().faces().any(|f| f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)))
        });
        Mutex::new(TextEngineState {
            emoji_family,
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

/// 行高（字号的倍数）、底框圆角（字号的倍数）；前端无桌面引擎时的 CSS 后备样式与此一致
const LINE_HEIGHT: f32 = 1.32;
const BOX_RADIUS: f32 = 0.2;

/// 抗锯齿圆角矩形；`rect` = [左, 上, 右, 下]
fn fill_round_rect(data: &mut [u8], (w, h): (u32, u32), rect: [f32; 4], radius: f32, color: [u8; 4]) {
    let [x0, y0, x1, y1] = rect;
    let (cx, cy, hw, hh) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0, (x1 - x0) / 2.0, (y1 - y0) / 2.0);
    let radius = radius.min(hw).min(hh).max(0.0);
    for y in (y0.floor().max(0.0) as i32)..(y1.ceil().min(h as f32) as i32) {
        for x in (x0.floor().max(0.0) as i32)..(x1.ceil().min(w as f32) as i32) {
            let dx = (x as f32 + 0.5 - cx).abs() - (hw - radius);
            let dy = (y as f32 + 0.5 - cy).abs() - (hh - radius);
            let dist = dx.max(dy).min(0.0) + dx.max(0.0).hypot(dy.max(0.0)) - radius;
            let cover = (0.5 - dist).clamp(0.0, 1.0);
            alpha_blend_pixel(data, w, h, x, y, color[0], color[1], color[2], (color[3] as f32 * cover).round() as u8);
        }
    }
}

/// 裁掉四周全透明的部分，返回 (左, 上, 裁剪后的图)；整张透明时返回 None
pub fn crop_to_visible(frame: &RgbaFrame) -> Option<(u32, u32, RgbaFrame)> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for y in 0..h {
        let row = &frame.data[y * w * 4..(y + 1) * w * 4];
        let Some(first) = row.chunks_exact(4).position(|p| p[3] > 0) else { continue };
        let last = row.chunks_exact(4).rposition(|p| p[3] > 0).unwrap_or(first);
        (x0, x1, y0, y1) = (x0.min(first), x1.max(last + 1), y0.min(y), y + 1);
    }
    if x1 <= x0 {
        return None;
    }
    let mut data = Vec::with_capacity((x1 - x0) * (y1 - y0) * 4);
    for y in y0..y1 {
        data.extend_from_slice(&frame.data[(y * w + x0) * 4..(y * w + x1) * 4]);
    }
    Some((x0 as u32, y0 as u32, RgbaFrame { width: (x1 - x0) as u32, height: (y1 - y0) as u32, data }))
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

    let fill = parse_hex_color(&style.color).unwrap_or([255, 255, 255, 255]);
    let stroke = parse_hex_color(&style.stroke_color).unwrap_or([0, 0, 0, 255]);
    let background = style.background.as_deref().and_then(parse_hex_color);
    let stroke_ratio = style.stroke_width.clamp(0.0, 0.3);
    let (pad_x_ratio, pad_y_ratio) = if background.is_some() { (0.55_f32, 0.28_f32) } else { (0.0, 0.0) };
    let edge = (h as f32) * 0.02;

    let mut guard = global_text_engine().lock().expect("text engine mutex poisoned");
    let TextEngineState {
        ref mut font_system,
        ref mut swash_cache,
        ref primary_family,
        regular_weight,
        bold_weight,
        emoji_family,
    } = *guard;
    let base_attrs = match primary_family.as_deref() {
        Some(fam) => Attrs::new().family(Family::Name(fam)),
        None => Attrs::new().family(Family::SansSerif),
    };
    let attrs = base_attrs.weight(if style.bold { bold_weight } else { regular_weight });

    // 1. 排版：只按比例换算，不设像素上下限，任何分辨率下换行都一致。
    //    文字多到画面放不下时缩小字号，保证每一行都在
    let mut font_size = ((h as f32) * style.font_scale.clamp(0.02, 0.2)).max(2.0);
    let mut fits = 0;
    let (buffer, text_box_w, block_h, block_w) = loop {
        let line_height = font_size * LINE_HEIGHT;
        let side = (pad_x_ratio + stroke_ratio) * font_size + edge;
        let text_box_w = ((w as f32) * style.max_width.clamp(0.3, 1.0)).min(w as f32 - 2.0 * side).max(font_size * 1.1);
        let mut buffer = Buffer::new(font_system, Metrics::new(font_size, line_height));
        buffer.set_wrap(font_system, Wrap::WordOrGlyph);
        buffer.set_size(font_system, Some(text_box_w), None);
        let spans = split_emoji_presentation(trimmed).into_iter().map(|(part, emoji)| {
            let a = match emoji_family.filter(|_| emoji) {
                Some(fam) => Attrs::new().family(Family::Name(fam)),
                None => attrs.clone(),
            };
            (part, a)
        });
        buffer.set_rich_text(font_system, spans, &attrs, Shaping::Advanced, Some(Align::Center));
        for line in buffer.lines.iter_mut() {
            line.set_align(Some(Align::Center));
        }
        buffer.shape_until_scroll(font_system, false);
        let (lines, widest) = buffer.layout_runs().fold((0usize, 0.0_f32), |(n, m), run| (n + 1, m.max(run.line_w)));
        let block_h = lines as f32 * line_height;
        let needed = block_h + 2.0 * ((pad_y_ratio + stroke_ratio) * font_size + edge);
        if needed <= h as f32 || fits >= 12 {
            break (buffer, text_box_w, block_h, widest);
        }
        fits += 1;
        font_size *= ((h as f32) / needed).sqrt().min(0.97);
    };
    let stroke_r = (stroke_ratio * font_size).round() as usize;

    // 2. 位置：文字块（按行高计）水平居中、垂直中心落在 position_y，且不出画。
    //    不按字形墨迹居中，否则「一」和「国」这样高矮不同的字会让字幕上下跳
    let pad_x = pad_x_ratio * font_size;
    let pad_y = pad_y_ratio * font_size;
    let margin = stroke_r as f32 + pad_y + edge;
    let top = ((h as f32) * style.position_y.clamp(0.0, 1.0) - block_h / 2.0)
        .clamp(margin, (h as f32 - margin - block_h).max(margin));
    let origin_x = (((w as f32) - text_box_w) / 2.0).round() as i32;
    let origin_y = top.round() as i32;

    let (mut min_x, mut min_y, mut max_x, mut max_y) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    let mut glyph_pixels: Vec<(i32, i32, u8)> = Vec::new();
    // 彩色字形（emoji）保留自己的颜色
    let mut color_pixels: Vec<(i32, i32, [u8; 4])> = Vec::new();
    for run in buffer.layout_runs() {
        for glyph in run.glyphs.iter() {
            let g = glyph.physical((0.0, 0.0), 1.0);
            let colored = matches!(
                swash_cache.get_image(font_system, g.cache_key).as_ref().map(|i| i.content),
                Some(SwashContent::Color)
            );
            swash_cache.with_pixels(font_system, g.cache_key, Color::rgb(255, 255, 255), |x, y, color| {
                let [cr, cg, cb, a] = color.as_rgba();
                if a == 0 {
                    return;
                }
                let (px, py) = (g.x + x, run.line_y as i32 + g.y + y);
                min_x = min_x.min(px);
                min_y = min_y.min(py);
                max_x = max_x.max(px);
                max_y = max_y.max(py);
                glyph_pixels.push((px, py, a));
                if colored {
                    color_pixels.push((px, py, [cr, cg, cb, a]));
                }
            });
        }
    }
    drop(guard);
    if glyph_pixels.is_empty() || min_x > max_x || min_y > max_y {
        return empty(data);
    }
    let text_w = max_x - min_x + 1;
    let text_h = max_y - min_y + 1;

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
    // 投影 / 描边用完整轮廓；填充时彩色字形不再盖上文字颜色
    let mut fill_mask = mask.clone();
    for &(gx, gy, _) in &color_pixels {
        fill_mask[(gy + origin_y - my0) as usize * mw + (gx + origin_x - mx0) as usize] = 0;
    }
    let outline = (stroke_r > 0).then(|| dilate_disc(&mask, mw, mh, stroke_r));

    // 4. 背景框
    if let Some(bg) = background {
        let cx = (w as f32) / 2.0;
        fill_round_rect(
            &mut data,
            (w, h),
            [cx - block_w / 2.0 - pad_x, top - pad_y, cx + block_w / 2.0 + pad_x, top + block_h + pad_y],
            font_size * BOX_RADIUS,
            bg,
        );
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
            let a = fill_mask[ly * mw + lx];
            if a > 0 {
                alpha_blend_pixel(&mut data, w, h, mx0 + lx as i32, my0 + ly as i32, fill[0], fill[1], fill[2], scaled(a, fill[3]));
            }
        }
    }
    for &(gx, gy, c) in &color_pixels {
        alpha_blend_pixel(&mut data, w, h, gx + origin_x, gy + origin_y, c[0], c[1], c[2], scaled(c[3], fill[3]));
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

    fn visible_rows(f: &RgbaFrame, solid: impl Fn(&[u8]) -> bool) -> Vec<(usize, usize)> {
        let mut out: Vec<(usize, usize)> = Vec::new();
        for y in 0..f.height as usize {
            let w = f.width as usize;
            if f.data[y * w * 4..(y + 1) * w * 4].chunks_exact(4).any(&solid) {
                match out.last_mut() {
                    Some(l) if l.1 == y => l.1 = y + 1,
                    _ => out.push((y, y + 1)),
                }
            }
        }
        out
    }

    #[test]
    fn long_vertical_captions_keep_every_line_on_screen() {
        for (preset, n) in [("big-center", 50), ("boxed", 120), ("clean", 400)] {
            let style = opencut_core::caption_preset(preset).unwrap();
            // 每个字都是「国」：填充像素数与字数成正比，丢行就会变少
            let f = rasterize_caption(540, 960, &"国".repeat(n), &style);
            let rows = visible_rows(&f, |p| p[3] > 0);
            assert!(rows.first().unwrap().0 > 0 && rows.last().unwrap().1 < 960, "{preset} 出画");
            let fill = |f: &RgbaFrame| f.data.chunks_exact(4).filter(|p| p[0] > 200 && p[3] > 200).count() as f64;
            let one = rasterize_caption(540, 960, "国", &style);
            let shrink = {
                // 用单字行高推算实际字号
                let lines = visible_rows(&f, |p| p[0] > 200 && p[3] > 200);
                let single = visible_rows(&one, |p| p[0] > 200 && p[3] > 200);
                let h = |r: &[(usize, usize)]| r.iter().map(|x| x.1 - x.0).max().unwrap() as f64;
                h(&lines) / h(&single)
            };
            let ratio = fill(&f) / (fill(&one) * shrink * shrink * n as f64);
            assert!((0.75..1.3).contains(&ratio), "{preset} {n} 字：画出的字量只有 {ratio:.2}");
        }
    }

    #[test]
    fn caption_layout_scales_with_resolution() {
        let text = "这是一条用来检查不同分辨率下换行是否一致的字幕 with English words";
        for scale in [0.02_f32, 0.058, 0.2] {
            let style = CaptionStyle { font_scale: scale, ..CaptionStyle::default() };
            let area = |w: u32, h: u32| {
                let (x, y, c) = crop_to_visible(&rasterize_caption(w, h, text, &style)).unwrap();
                [x as f32 / w as f32, y as f32 / h as f32, c.width as f32 / w as f32, c.height as f32 / h as f32]
            };
            let (a, b) = (area(480, 270), area(1920, 1080));
            for (p, q) in a.iter().zip(b) {
                assert!((p - q).abs() < 0.012, "字号 {scale}: {a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn box_height_does_not_depend_on_which_characters_are_shown() {
        let style = CaptionStyle::default();
        let span = |t: &str| {
            let (_, y, c) = crop_to_visible(&rasterize_caption(960, 540, t, &style)).unwrap();
            (y, c.height)
        };
        assert_eq!(span("一一"), span("国g"));
        // 四角是圆的
        let (_, _, c) = crop_to_visible(&rasterize_caption(960, 540, "圆角", &style)).unwrap();
        assert!(c.data[3] < 60, "左上角应透明，实际 {}", c.data[3]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn emoji_keep_their_own_colors() {
        let yellow = opencut_core::caption_preset("bold-yellow").unwrap();
        let f = rasterize_caption(640, 360, "❤️", &yellow);
        let red = f.data.chunks_exact(4).filter(|p| p[0] > 180 && p[1] < 90 && p[2] < 100 && p[3] > 200).count();
        assert!(red > 50, "红心应是红色，实际红色像素 {red}");
        assert_eq!(split_emoji_presentation("a❤️‍🔥b1️⃣"), vec![("a", false), ("❤️‍🔥", true), ("b", false), ("1️⃣", true)]);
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
