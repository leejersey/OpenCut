//! 人脸检测（macOS Vision 框架）：用于字幕避开人脸等版面决策。
//!
//! 帧由 ffmpeg 解码（支持 MKV 等 AVFoundation 打不开的容器），写成 PNG 后交给一个很小的
//! Swift 辅助程序调用 `VNDetectFaceRectanglesRequest`。辅助程序首次使用时用 `swiftc` 编译并按源码哈希缓存。

use crate::{decode_frame_rgba, encode_rgba_to_png, MediaIoError, MediaIoResult};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;

/// 归一化人脸框（0~1，原点在左上）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct FaceBox {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

const SWIFT_SOURCE: &str = r#"
import Foundation
import Vision
import ImageIO

// 用法: opencut-face <png...>；每张图输出一行 JSON：[[x,y,w,h],...]（归一化，原点左上）
for path in CommandLine.arguments.dropFirst() {
    var faces: [[Double]] = []
    let url = URL(fileURLWithPath: path) as CFURL
    if let src = CGImageSourceCreateWithURL(url, nil),
       let img = CGImageSourceCreateImageAtIndex(src, 0, nil) {
        let req = VNDetectFaceRectanglesRequest()
        let handler = VNImageRequestHandler(cgImage: img, options: [:])
        try? handler.perform([req])
        for obs in req.results ?? [] {
            let b = obs.boundingBox
            faces.append([b.origin.x, 1.0 - b.origin.y - b.size.height, b.size.width, b.size.height])
        }
    }
    let data = try! JSONSerialization.data(withJSONObject: faces)
    print(String(data: data, encoding: .utf8)!)
}
"#;

/// 取得（必要时编译）Swift 人脸检测辅助程序
fn face_helper() -> MediaIoResult<PathBuf> {
    if !cfg!(target_os = "macos") {
        return Err(MediaIoError::Process("人脸检测目前仅支持 macOS（Vision 框架）".into()));
    }
    let mut hasher = DefaultHasher::new();
    SWIFT_SOURCE.hash(&mut hasher);
    let dir = std::env::temp_dir().join("opencut-face-helper");
    std::fs::create_dir_all(&dir)?;
    let bin = dir.join(format!("opencut-face-{:016x}", hasher.finish()));
    if bin.is_file() {
        return Ok(bin);
    }
    let src = dir.join(format!("opencut-face-{}.swift", uuid::Uuid::new_v4().simple()));
    std::fs::write(&src, SWIFT_SOURCE)?;
    let tmp_bin = dir.join(format!("opencut-face-{}.tmp", uuid::Uuid::new_v4().simple()));
    let out = Command::new("swiftc").args(["-O", "-o"]).arg(&tmp_bin).arg(&src).output()?;
    let _ = std::fs::remove_file(&src);
    if !out.status.success() {
        return Err(MediaIoError::Process(format!(
            "编译人脸检测辅助程序失败（需要 Xcode 命令行工具）: {}",
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    std::fs::rename(&tmp_bin, &bin)?;
    Ok(bin)
}

/// 对一组 RGBA 帧做人脸检测，返回每帧的人脸框（坐标相对该帧）
pub fn detect_faces_in_frames(frames: &[crate::RgbaFrame]) -> MediaIoResult<Vec<Vec<FaceBox>>> {
    if frames.is_empty() {
        return Ok(Vec::new());
    }
    let helper = face_helper()?;
    let dir = std::env::temp_dir().join(format!("opencut-face-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir)?;
    let mut paths = Vec::with_capacity(frames.len());
    for (i, f) in frames.iter().enumerate() {
        let p = dir.join(format!("{i:04}.png"));
        std::fs::write(&p, encode_rgba_to_png(f)?)?;
        paths.push(p);
    }
    let out = Command::new(&helper).args(&paths).output();
    let _ = std::fs::remove_dir_all(&dir);
    let out = out?;
    if !out.status.success() {
        return Err(MediaIoError::Process(String::from_utf8_lossy(&out.stderr).to_string()));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let rows: Vec<Vec<FaceBox>> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            serde_json::from_str::<Vec<[f32; 4]>>(l)
                .unwrap_or_default()
                .into_iter()
                .map(|[x, y, w, h]| FaceBox { x, y, w, h })
                .collect()
        })
        .collect();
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
    let out = Command::new(crate::resolve_ffmpeg_bin())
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
        let helper = face_helper()?;
        let mut rows: Vec<Vec<FaceBox>> = Vec::with_capacity(frames.len());
        // 分批调用，避免命令行参数过长
        for chunk in frames.chunks(200) {
            let o = Command::new(&helper).args(chunk).output()?;
            if !o.status.success() {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(MediaIoError::Process(String::from_utf8_lossy(&o.stderr).to_string()));
            }
            for line in String::from_utf8_lossy(&o.stdout).lines().filter(|l| !l.trim().is_empty()) {
                rows.push(
                    serde_json::from_str::<Vec<[f32; 4]>>(line)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|[x, y, w, h]| FaceBox { x, y, w, h })
                        .collect(),
                );
            }
        }
        // fps 滤镜的第 n 帧对应时间 ≈ n × interval（关键帧解码带来的误差在一个 GOP 内，对跟随人脸足够）
        Ok(rows
            .into_iter()
            .enumerate()
            .map(|(n, faces)| FaceSample { time_sec: n as f64 * interval, faces })
            .collect())
    };
    let _ = std::fs::remove_dir_all(&dir);
    result
}
