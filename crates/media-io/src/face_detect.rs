//! 人脸检测：用于字幕避开人脸等版面决策。
//!
//! 帧由 ffmpeg 解码成 PNG，再交给系统自带的检测器：
//! - macOS：一个很小的 Swift 辅助程序调用 Vision 的 `VNDetectFaceRectanglesRequest`。辅助程序在构建期编译并随应用打包，用户电脑上不需要 Xcode；
//! - Windows 10+：直接调用 `Windows.Media.FaceAnalysis.FaceDetector`。

use crate::{decode_frame_rgba, encode_rgba_to_png, MediaIoError, MediaIoResult};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use opencut_pal::command;

/// 归一化人脸框（0~1，原点在左上）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct FaceBox {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// 检测一组 PNG 图片，返回每张图的人脸框
#[cfg(not(windows))]
fn detect_png_files(files: &[PathBuf]) -> MediaIoResult<Vec<Vec<FaceBox>>> {
    if !cfg!(target_os = "macos") {
        return Err(MediaIoError::Process("人脸检测目前仅支持 macOS 与 Windows".into()));
    }
    // 随应用打包的 Swift 助手（源码 `apple-face/main.swift`，构建期编译）
    let helper = crate::find_native_helper("opencut-face", "OPENCUT_FACE_BIN", option_env!("OPENCUT_FACE_BIN"))
        .ok_or_else(|| MediaIoError::Process("应用内缺少人脸检测助手 opencut-face，请重新安装应用".into()))?;
    let mut rows = Vec::with_capacity(files.len());
    // 分批调用，避免命令行参数过长
    for chunk in files.chunks(200) {
        let out = command(&helper).args(chunk).output()?;
        if !out.status.success() {
            return Err(MediaIoError::Process(String::from_utf8_lossy(&out.stderr).to_string()));
        }
        rows.extend(String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.trim().is_empty()).map(|l| {
            serde_json::from_str::<Vec<[f32; 4]>>(l)
                .unwrap_or_default()
                .into_iter()
                .map(|[x, y, w, h]| FaceBox { x, y, w, h })
                .collect()
        }));
    }
    Ok(rows)
}

#[cfg(windows)]
fn detect_png_files(files: &[PathBuf]) -> MediaIoResult<Vec<Vec<FaceBox>>> {
    use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::FaceAnalysis::FaceDetector;
    use windows::Storage::Streams::DataWriter;

    let failed = |e: windows::core::Error| MediaIoError::Process(format!("Windows 人脸检测不可用: {}", e.message()));
    let detector = FaceDetector::CreateAsync().and_then(|op| op.join()).map_err(failed)?;
    files
        .iter()
        .map(|file| {
            let (gray, w, h) = read_png_gray(file)?;
            let faces = (|| {
                let writer = DataWriter::new()?;
                writer.WriteBytes(&gray)?;
                let bitmap = SoftwareBitmap::Create(BitmapPixelFormat::Gray8, w as i32, h as i32)?;
                bitmap.CopyFromBuffer(&writer.DetachBuffer()?)?;
                let found = detector.DetectFacesAsync(&bitmap)?.join()?;
                found
                    .into_iter()
                    .map(|face| {
                        let b = face.FaceBox()?;
                        let (fw, fh) = (w as f32, h as f32);
                        Ok(FaceBox { x: b.X as f32 / fw, y: b.Y as f32 / fh, w: b.Width as f32 / fw, h: b.Height as f32 / fh })
                    })
                    .collect::<windows::core::Result<Vec<_>>>()
            })();
            faces.map_err(failed)
        })
        .collect()
}

/// 读 8 位 PNG 为灰度图，返回（像素, 宽, 高）
#[cfg(any(windows, test))]
fn read_png_gray(file: &Path) -> MediaIoResult<(Vec<u8>, u32, u32)> {
    let bad = |e: png::DecodingError| MediaIoError::Parse(e.to_string());
    let mut decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(file)?));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(bad)?;
    let size = reader.output_buffer_size().ok_or_else(|| MediaIoError::Parse("图片过大".into()))?;
    let mut data = vec![0; size];
    let info = reader.next_frame(&mut data).map_err(bad)?;
    data.truncate(info.buffer_size());
    let channels = info.color_type.samples();
    let gray = data
        .chunks_exact(channels)
        .map(|p| match p {
            [r, g, b, ..] => ((*r as u32 * 299 + *g as u32 * 587 + *b as u32 * 114) / 1000) as u8,
            _ => p[0],
        })
        .collect();
    Ok((gray, info.width, info.height))
}

/// 对一组 RGBA 帧做人脸检测，返回每帧的人脸框（坐标相对该帧）
pub fn detect_faces_in_frames(frames: &[crate::RgbaFrame]) -> MediaIoResult<Vec<Vec<FaceBox>>> {
    if frames.is_empty() {
        return Ok(Vec::new());
    }
    let dir = std::env::temp_dir().join(format!("opencut-face-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir)?;
    let mut paths = Vec::with_capacity(frames.len());
    for (i, f) in frames.iter().enumerate() {
        let p = dir.join(format!("{i:04}.png"));
        std::fs::write(&p, encode_rgba_to_png(f)?)?;
        paths.push(p);
    }
    let rows = detect_png_files(&paths);
    let _ = std::fs::remove_dir_all(&dir);
    let rows = rows?;
    if rows.len() != frames.len() {
        return Err(MediaIoError::Parse(format!(
            "人脸检测结果数量不符（{} / {}）",
            rows.len(),
            frames.len()
        )));
    }
    Ok(rows)
}

/// 解码视频在若干时间点的帧（等比缩放并居中填充到 w×h，与合成器解码方式一致）后检测人脸
pub fn detect_faces_at(path: &Path, times_sec: &[f64], w: u32, h: u32) -> MediaIoResult<Vec<Vec<FaceBox>>> {
    let frames: Vec<crate::RgbaFrame> = times_sec
        .iter()
        .map(|&t| decode_frame_rgba(path, t, w, h))
        .collect::<MediaIoResult<_>>()?;
    detect_faces_in_frames(&frames)
}

/// 人脸轨迹的一个采样点：源时间与该帧检测到的人脸（坐标相对源画面，0~1）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FaceSample {
    pub time_sec: f64,
    pub faces: Vec<FaceBox>,
}

/// 整段素材的人脸轨迹：只解码关键帧并按 `interval_sec` 取样（一遍扫描，长视频也很快），批量做人脸检测。
/// 返回帧坐标相对「源画面本身」（不含填充），便于换算到任意画布。
pub fn face_track(path: &Path, interval_sec: f64) -> MediaIoResult<Vec<FaceSample>> {
    let interval = interval_sec.max(0.25);
    let dir = std::env::temp_dir().join(format!("opencut-facetrack-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir)?;
    let pattern = dir.join("f_%06d.png");
    let file_url = format!("file:{}", path.display());
    let out = command(crate::resolve_ffmpeg_bin())
        .args(["-v", "error", "-nostdin", "-skip_frame", "nokey", "-protocol_whitelist", "file", "-i", &file_url])
        .args(["-an", "-sn", "-vf", &format!("fps=1/{interval},scale=480:-2"), "-f", "image2"])
        .arg(&pattern)
        .output()?;
    if !out.status.success() {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(MediaIoError::Process(String::from_utf8_lossy(&out.stderr).to_string()));
    }
    let mut frames: Vec<PathBuf> = std::fs::read_dir(&dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "png"))
        .collect();
    frames.sort();
    let result = if frames.is_empty() {
        Ok(Vec::new())
    } else {
        // fps 滤镜的第 n 帧对应时间 ≈ n × interval（关键帧解码带来的误差在一个 GOP 内，对跟随人脸足够）
        detect_png_files(&frames).map(|rows| {
            rows.into_iter().enumerate().map(|(n, faces)| FaceSample { time_sec: n as f64 * interval, faces }).collect()
        })
    };
    let _ = std::fs::remove_dir_all(&dir);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_is_read_as_gray() {
        let file = std::env::temp_dir().join(format!("oc_gray_{}.png", uuid::Uuid::new_v4().simple()));
        let data = vec![255, 255, 255, 255, 0, 0, 0, 255, 255, 0, 0, 255, 0, 0, 255, 255];
        std::fs::write(&file, encode_rgba_to_png(&crate::RgbaFrame { width: 2, height: 2, data }).unwrap()).unwrap();
        let got = read_png_gray(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert_eq!(got, (vec![255, 0, 76, 29], 2, 2));
    }
}
