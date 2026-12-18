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
