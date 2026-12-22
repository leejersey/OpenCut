//! 素材色彩解读：把各种来源的画面统一转换为合成用的 SDR BT.709 RGBA。
//!
//! 预览（代理 / 系统播放器）与导出必须对同一份素材给出同样的颜色，因此：
//! - HDR（PQ / HLG）素材套用与代理相同的色调映射 LUT；
//! - 没有色彩标记的素材按 macOS 播放器的规则推断矩阵（ffmpeg 默认一律按 BT.601，高清素材会偏色）。

use crate::proxy::{ensure_hdr_lut, HdrTransfer};
use crate::MediaIoResult;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SourceColor {
    pub hdr: Option<HdrTransfer>,
    /// 没有矩阵标记、但应按 BT.709 解读的 YUV 素材
    pub assume_bt709: bool,
}

type CacheKey = (PathBuf, u64, Option<SystemTime>);

/// 探测素材的色彩信息（按路径 + 大小 + 修改时间缓存，逐帧解码不会反复启动 ffprobe）
pub fn source_color(path: &Path) -> SourceColor {
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, SourceColor>>> = OnceLock::new();
    let Ok(meta) = std::fs::metadata(path) else { return SourceColor::default() };
    let key = (path.to_path_buf(), meta.len(), meta.modified().ok());
    let cache = CACHE.get_or_init(Default::default);
    if let Some(c) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return *c;
    }
    // 探测失败不写缓存：下次再试
    let Some(color) = probe_color(path) else { return SourceColor::default() };
    cache.lock().unwrap_or_else(|e| e.into_inner()).insert(key, color);
    color
}

fn probe_color(path: &Path) -> Option<SourceColor> {
    let out = Command::new(crate::resolve_ffprobe_bin())
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
        .args(["stream=width,height,pix_fmt,color_space,color_transfer", "-of", "default=nw=1"])
        .arg(path)
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(parse_color(&String::from_utf8_lossy(&out.stdout)))
}

fn parse_color(text: &str) -> SourceColor {
    let get = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key).and_then(|r| r.strip_prefix('=')))
            .map(str::trim)
            .unwrap_or("")
    };
    let hdr = HdrTransfer::from_ffmpeg_name(get("color_transfer"));
    let pix_fmt = get("pix_fmt");
    let is_yuv = ["yuv", "nv", "p0", "p2", "p4", "uyvy"].iter().any(|p| pix_fmt.starts_with(p));
    let untagged = matches!(get("color_space"), "" | "unknown" | "unspecified");
    let (w, h): (u32, u32) = (get("width").parse().unwrap_or(0), get("height").parse().unwrap_or(0));
    SourceColor { hdr, assume_bt709: hdr.is_none() && is_yuv && untagged && !is_sd(w, h) }
}

/// macOS 对无标记视频的推断（实测）：宽 < 720 且高 ≤ 576 按标清 BT.601，其余按 BT.709
fn is_sd(w: u32, h: u32) -> bool {
    w < 720 && h <= 576
}

/// 解码滤镜链：等比缩放并居中透明填充到 `w`×`h`，输出 SDR BT.709 的 RGBA
pub fn rgba_fit_filter(path: &Path, w: u32, h: u32) -> MediaIoResult<String> {
    let scale = format!("scale={w}:{h}:force_original_aspect_ratio=decrease");
    let pad = format!("pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black@0,format=rgba");
    let color = source_color(path);
    Ok(match color.hdr {
        Some(kind) => {
            let dir = std::env::temp_dir().join("opencut-luts");
            std::fs::create_dir_all(&dir)?;
            let lut = lut3d_filter(&ensure_hdr_lut(&dir, kind)?);
            // 先转成带透明通道的 RGBA 再填充，黑边才是透明的
            format!("{scale}:in_color_matrix=bt2020,format=gbrp16le,{lut},format=rgba,{pad}")
        }
        None if color.assume_bt709 => format!("{scale}:in_color_matrix=bt709,format=rgba,{pad}"),
        None => format!("{scale},{pad}"),
    })
}

/// 套用 .cube 的滤镜（转义滤镜语法里的特殊字符）
pub(crate) fn lut3d_filter(lut: &Path) -> String {
    let escaped = lut.to_string_lossy().replace('\\', "\\\\").replace(':', "\\:").replace('\'', "\\'");
    format!("lut3d=file='{escaped}':interp=tetrahedral")
}

/// 编码端：RGB → 带完整标记的 BT.709 YUV 4:2:0（不指定时 ffmpeg 按 BT.601 转换且不写标记，播放器会偏色）
pub const RGB_TO_BT709_FILTER: &str = "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv";

/// 与 [`RGB_TO_BT709_FILTER`] 配套的输出标记参数
pub const BT709_TAG_ARGS: [&str; 8] =
    ["-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709", "-color_range", "tv"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untagged_matrix_follows_macos_size_rule() {
        let c = |w: u32, h: u32, pix: &str, space: &str| {
            parse_color(&format!("width={w}\nheight={h}\npix_fmt={pix}\ncolor_space={space}\ncolor_transfer=unknown\n")).assume_bt709
        };
        assert!(c(1920, 1080, "yuv420p", "unknown") && c(720, 480, "yuv420p", "unknown") && c(480, 854, "nv12", "unknown"));
        assert!(!c(640, 480, "yuv420p", "unknown") && !c(704, 576, "yuv420p", "unknown"));
        assert!(!c(1920, 1080, "yuv420p", "bt709"), "有标记的按标记解读");
        assert!(!c(1920, 1080, "rgba", "unknown"), "RGB 图片不需要矩阵");
    }
}
