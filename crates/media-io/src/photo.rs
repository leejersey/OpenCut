//! 苹果 HEIC / HEIF 照片：导入时转成 JPEG 工作副本（原文件不动）。
//!
//! HEIC 由几十个小图块拼成，预览、导出、缩略图、人脸检测等各处都直接读它既慢又容易出错；
//! 转换一次后，其余流程与普通照片完全一样。

use crate::{register_local_media, relink, resolve_ffmpeg_bin, MediaIoError, MediaIoResult};
use opencut_core::MediaAsset;
use std::path::{Path, PathBuf};
use opencut_pal::command;

pub fn is_heic(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("heic") || e.eq_ignore_ascii_case("heif"))
}

/// 导入素材：HEIC 先在 `converted_dir` 生成 JPEG 副本，素材名仍显示原文件名；其他格式直接登记原文件
pub fn register_import(path: &Path, converted_dir: &Path) -> MediaIoResult<MediaAsset> {
    if !is_heic(path) || !path.is_file() {
        return register_local_media(path);
    }
    let jpeg = convert_heic(path, converted_dir)?;
    let mut asset = register_local_media(&jpeg)?;
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        asset.name = name.to_string();
    }
    Ok(asset)
}

fn convert_heic(path: &Path, dir: &Path) -> MediaIoResult<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("photo");
    // 同一张照片重复导入时复用已有副本
    let id: String = relink::file_fingerprint(path)
        .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string())
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let out = dir.join(format!("{stem}_{id}.jpg"));
    if out.is_file() {
        return Ok(out);
    }
    let tmp = dir.join(format!("{}.tmp.jpg", uuid::Uuid::new_v4().simple()));
    let done = (cfg!(target_os = "macos") && run_sips(path, &tmp)) || run_ffmpeg(path, &tmp);
    if !done {
        let _ = std::fs::remove_file(&tmp);
        return Err(MediaIoError::Process(format!("无法转换照片「{}」，文件可能已损坏", path.display())));
    }
    crate::deliver(&tmp, &out)?;
    Ok(out)
}

/// 系统自带转换：同时把 iPhone 的广色域（Display P3）换算成 sRGB，颜色不会变淡
fn run_sips(path: &Path, out: &Path) -> bool {
    command("/usr/bin/sips")
        .args(["-s", "format", "jpeg", "-s", "formatOptions", "95"])
        .args(["--matchTo", "/System/Library/ColorSync/Profiles/sRGB Profile.icc"])
        .arg(path)
        .arg("--out")
        .arg(out)
        .output()
        .is_ok_and(|o| o.status.success())
        && out.metadata().is_ok_and(|m| m.len() > 0)
}

fn run_ffmpeg(path: &Path, out: &Path) -> bool {
    command(resolve_ffmpeg_bin())
        .args(["-v", "error", "-nostdin", "-y", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-update", "1", "-q:v", "2"])
        .arg(out)
        .output()
        .is_ok_and(|o| o.status.success())
        && out.metadata().is_ok_and(|m| m.len() > 0)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::process::Command;
    use crate::decode_frame_rgba;

    #[test]
    fn heic_photo_is_imported_as_oriented_jpeg_copy() {
        let dir = std::env::temp_dir().join(format!("opencut_heic_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let (png, heic) = (dir.join("p.png"), dir.join("IMG 0001.HEIC"));
        // 左红右蓝，尺寸大于单个图块
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=red:s=800x1200[a];color=c=blue:s=800x1200[b];[a][b]hstack", "-frames:v", "1"])
            .arg(&png)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let ok = Command::new("/usr/bin/sips").args(["-s", "format", "heic"]).arg(&png).arg("--out").arg(&heic).output().unwrap().status.success();
        assert!(ok);

        let converted = dir.join("converted");
        let a = register_import(&heic, &converted).unwrap();
        assert_eq!(a.name, "IMG 0001.HEIC");
        assert_eq!((a.kind, a.width, a.height), (opencut_core::MediaKind::Image, Some(1600), Some(1200)));
        assert!(a.src.ends_with(".jpg") && heic.is_file(), "原文件保留");
        let f = decode_frame_rgba(Path::new(&a.src), 0.0, 160, 120).unwrap();
        let px = |x: usize| &f.data[(60 * 160 + x) * 4..][..3];
        assert!(px(20)[0] > 200 && px(20)[2] < 60 && px(140)[2] > 200 && px(140)[0] < 60, "{:?} {:?}", px(20), px(140));
        assert_eq!(register_import(&heic, &converted).unwrap().src, a.src, "重复导入复用副本");
        // 不依赖系统工具的转换路径同样可用
        let alt = dir.join("alt.jpg");
        assert!(run_ffmpeg(&heic, &alt));
        let p = crate::probe_media_file(&alt).unwrap();
        assert_eq!((p.width, p.height), (Some(1600), Some(1200)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
