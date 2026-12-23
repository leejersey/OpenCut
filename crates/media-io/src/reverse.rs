//! 片段倒放：生成源素材某一段的倒序文件（画面与声音都倒放）。
//!
//! ffmpeg 的 reverse 滤镜要把整段画面缓存在内存里（1 分钟 1080p 就要好几 GB），
//! 因此按小块分别倒放、再按倒序拼接；分块用无损 PCM 声音，最后统一编码一次 AAC，块与块之间没有爆音 / 空隙。

use crate::{probe_media_file, resolve_ffmpeg_bin, MediaIoError, MediaIoResult};
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(cmd: &mut Command) -> MediaIoResult<()> {
    let out = cmd.output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(MediaIoError::Process(String::from_utf8_lossy(&out.stderr).trim().to_string()))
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
        let mut cmd = Command::new(&ffmpeg);
        cmd.args(["-v", "error", "-nostdin", "-y", "-ss", &format!("{cs:.6}"), "-t", &format!("{cd:.6}"), "-i"])
            .arg(src)
            .args(["-map", "0:v:0", "-vf", "reverse,format=yuv420p", "-c:v", "h264_videotoolbox", "-b:v", "20M", "-allow_sw", "1"]);
        if probe.has_audio {
            cmd.args(["-map", "0:a:0", "-af", &audio_filter, "-c:a", "pcm_s16le", "-ar", "48000", "-ac", "2"]);
        }
        cmd.arg(&part);
        if run(&mut cmd).is_err() {
            // 硬件编码失败时回退软件编码
            let mut cmd = Command::new(&ffmpeg);
            cmd.args(["-v", "error", "-nostdin", "-y", "-ss", &format!("{cs:.6}"), "-t", &format!("{cd:.6}"), "-i"])
                .arg(src)
                .args(["-map", "0:v:0", "-vf", "reverse,format=yuv420p"])
                .args(crate::h264_encoder_args(crate::software_h264_encoder(), "20M", &["-preset", "veryfast", "-crf", "18"]));
            if probe.has_audio {
                cmd.args(["-map", "0:a:0", "-af", &audio_filter, "-c:a", "pcm_s16le", "-ar", "48000", "-ac", "2"]);
            }
            cmd.arg(&part);
            run(&mut cmd)?;
        }
        parts.push(part);
        progress(parts.len() as f32 / n as f32 * 0.95);
    }
    let list = work.join("list.txt");
    let body: String = parts
        .iter()
        .map(|p| format!("file '{}'\n", p.to_string_lossy().replace('\'', "'\\''")))
        .collect();
    std::fs::write(&list, body)?;
    let tmp = out.with_extension("tmp.mp4");
    let mut cmd = Command::new(&ffmpeg);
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
    std::fs::rename(&tmp, out)?;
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
}
