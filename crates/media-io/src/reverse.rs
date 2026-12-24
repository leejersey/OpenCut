//! 片段倒放：生成源素材某一段的倒序文件（画面与声音都倒放）。
//!
//! ffmpeg 的 reverse 滤镜要把整段画面缓存在内存里（1 分钟 1080p 就要好几 GB），
//! 因此按小块分别倒放、再按倒序拼接；分块用无损 PCM 声音，最后统一编码一次 AAC，块与块之间没有爆音 / 空隙。

use crate::{probe_media_file, resolve_ffmpeg_bin, MediaIoError, MediaIoResult};
use std::path::{Path, PathBuf};
use opencut_pal::command;
use std::process::Command;

fn run(cmd: &mut Command) -> MediaIoResult<()> {
    let out = cmd.output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(MediaIoError::Process(String::from_utf8_lossy(&out.stderr).trim().to_string()))
    }
}

/// 倒放文件的帧率：固定帧率素材保持原样；可变帧率的平均值会偏低（静止段没有帧），至少取 30
fn steady_fps(src: &Path, average: Option<f64>) -> f64 {
    let average = average.unwrap_or(30.0);
    let nominal = command(crate::resolve_ffprobe_bin())
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=r_frame_rate", "-of", "default=nw=1:nk=1"])
        .arg(src)
        .output()
        .ok()
        .and_then(|o| crate::parse_rational_fps(Some(String::from_utf8_lossy(&o.stdout).trim())));
    match nominal {
        Some(n) if (n - average).abs() < n * 0.01 => average,
        _ => average.clamp(30.0, 60.0),
    }
}

/// 把 `src` 的 `[start_sec, start_sec + duration_sec)` 倒放后写到 `out`（MP4，H.264 + AAC）
pub fn reverse_segment(
    src: &Path,
    out: &Path,
    start_sec: f64,
    duration_sec: f64,
    mut progress: impl FnMut(f32),
) -> MediaIoResult<()> {
    if duration_sec <= 0.0 {
        return Err(MediaIoError::Parse("倒放区间为空".into()));
    }
    let probe = probe_media_file(src)?;
    let long_side = probe.width.unwrap_or(1920).max(probe.height.unwrap_or(1080));
    // 每块缓存的画面不超过约 120 帧 1080p
    let chunk = if long_side > 1920 { 2.0 } else { 4.0 };
    let work = out.with_extension("parts");
    std::fs::create_dir_all(&work)?;
    let ffmpeg = resolve_ffmpeg_bin();
    let fps = steady_fps(src, probe.fps);
    let mut parts: Vec<PathBuf> = Vec::new();
    let n = (duration_sec / chunk).ceil().max(1.0) as usize;
    // 从最后一块开始倒放：拼接顺序即倒序
    for i in (0..n).rev() {
        let cs = start_sec + i as f64 * chunk;
        let cd = (start_sec + duration_sec - cs).min(chunk);
        if cd <= 0.0005 {
            continue;
        }
        let part = work.join(format!("part_{:05}.mov", n - 1 - i));
        // 声音先对齐到本块起点并补足到整块时长再倒放，否则首尾缺声音的块倒放后会错位
        let audio_filter = format!("{},apad=whole_dur={cd:.6},atrim=end={cd:.6},areverse", crate::decode::stereo_audio_filter(src, 48_000));
        // 画面先铺成固定帧率、取满整块再倒放：可变帧率素材在静止段里没有帧，直接倒放会缺一截画面
        let frames = (cd * fps).round().max(1.0) as u64;
        let video_filter = format!("fps={fps}:start_time=0,trim=end_frame={frames},reverse,format=yuv420p");
        let encode = |codec: &[String]| {
            let mut cmd = command(&ffmpeg);
            cmd.args(["-v", "error", "-nostdin", "-y", "-noaccurate_seek", "-ss", &format!("{cs:.6}"), "-i"]).arg(src);
            if probe.has_audio {
                cmd.args(["-ss", &format!("{cs:.6}"), "-t", &format!("{cd:.6}"), "-i"]).arg(src);
            }
            cmd.args(["-map", "0:v:0", "-vf", &video_filter]).args(codec);
            if probe.has_audio {
                cmd.args(["-map", "1:a:0", "-af", &audio_filter, "-c:a", "pcm_s16le", "-ar", "48000", "-ac", "2"]);
            }
            run(cmd.arg(&part))
        };
        let mut hardware = crate::h264_encoder_args(crate::hardware_h264_encoder(), "20M", &["-preset", "veryfast", "-crf", "18"]);
        if cfg!(target_os = "macos") {
            hardware.extend(["-allow_sw", "1"].map(String::from));
        }
        if encode(&hardware).is_err() {
            // 硬件编码失败时回退软件编码
            let software = crate::h264_encoder_args(crate::software_h264_encoder(), "20M", &["-preset", "veryfast", "-crf", "18"]);
            encode(&software)?;
        }
        parts.push(part);
        progress(parts.len() as f32 / n as f32 * 0.95);
    }
    let list = work.join("list.txt");
    // 只写文件名（相对清单所在目录），避开路径里的引号、盘符等特殊字符
    let body: String = parts.iter().filter_map(|p| Some(format!("file '{}'\n", p.file_name()?.to_str()?))).collect();
    std::fs::write(&list, body)?;
    let tmp = out.with_extension("tmp.mp4");
    let mut cmd = command(&ffmpeg);
    cmd.args(["-v", "error", "-nostdin", "-y", "-f", "concat", "-safe", "0", "-i"])
        .arg(&list)
        .args(["-c:v", "copy"]);
    if probe.has_audio {
        cmd.args(["-c:a", "aac", "-b:a", "192k"]);
    }
    cmd.args(["-movflags", "+faststart"]).arg(&tmp);
    let result = run(&mut cmd);
    let _ = std::fs::remove_dir_all(&work);
    result?;
    crate::deliver(&tmp, out)?;
    progress(1.0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first_last_luma(p: &Path) -> (f64, f64) {
        let out = Command::new(resolve_ffmpeg_bin())
            .args(["-v", "error", "-i"])
            .arg(p)
            .args(["-vf", "signalstats,metadata=print:key=lavfi.signalstats.YAVG:file=-", "-f", "null", "-"])
            .output()
            .unwrap();
        let vals: Vec<f64> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.split("YAVG=").nth(1).and_then(|v| v.trim().parse().ok()))
            .collect();
        (vals[0], *vals.last().unwrap())
    }

    #[test]
    fn reverses_picture_and_keeps_duration_across_chunks() {
        let dir = std::env::temp_dir().join(format!("opencut_rev_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("ramp.mp4");
        // 画面亮度随时间变亮（10 秒），带声音
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "nullsrc=s=320x180:r=30:d=10,geq=lum='min(235,16+N*0.7)':cb=128:cr=128"])
            .args(["-f", "lavfi", "-i", "sine=frequency=300:duration=10", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-shortest"])
            .arg(&src)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let out = dir.join("rev.mp4");
        // 取 2s~9s 这 7 秒倒放（跨两块）
        let mut last = 0.0;
        reverse_segment(&src, &out, 2.0, 7.0, |p| last = p).unwrap();
        assert_eq!(last, 1.0);
        let probe = probe_media_file(&out).unwrap();
        assert!((probe.duration_sec.unwrap() - 7.0).abs() < 0.15, "时长 {:?}", probe.duration_sec);
        assert!(probe.has_audio);
        let (first, lastv) = first_last_luma(&out);
        assert!(first > lastv + 50.0, "倒放后开头最亮、结尾最暗: {first} → {lastv}");
        // 开头对应源上 9 秒附近：亮度约 16 + 270*0.7
        assert!((first - (16.0 + 269.0 * 0.7)).abs() < 15.0, "开头是区间末尾的画面: {first}");
        assert!(!dir.join("rev.parts").exists(), "中间文件已清理");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reversing_a_still_stretch_keeps_its_picture_and_length() {
        let dir = std::env::temp_dir().join(format!("opencut_rev_vfr_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("vfr.mp4");
        crate::testing::synth_vfr(&src);
        let out = dir.join("rev.mp4");
        // 1.5s~4.5s：前 2.5 秒画面不动（第 29 帧），之后才有新帧
        reverse_segment(&src, &out, 1.5, 3.0, |_| {}).unwrap();
        let probe = probe_media_file(&out).unwrap();
        assert!((probe.video_duration_sec.unwrap() - 3.0).abs() < 0.05, "画面时长 {:?}", probe.video_duration_sec);
        let shown = |t: f64| {
            let f = crate::decode::decode_frame_rgba(&out, t, 64, 36).unwrap();
            (f.data[(18 * 64 + 32) * 4] as i32 + 2) / 4
        };
        assert!(shown(0.1) > 35, "开头是有动作的部分: {}", shown(0.1));
        for t in [0.6, 1.5, 2.9] {
            assert!((shown(t) - 29).abs() <= 1, "{t}s 应是静止画面，得到 {}", shown(t));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
