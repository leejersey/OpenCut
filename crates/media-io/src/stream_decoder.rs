//! 常驻流式视频解码器：每个解码会话只启动一次 ffmpeg，按时间轴帧网格顺序吐出 RGBA 帧。
//!
//! 相比 `decode_frame_rgba`（每帧一次 `-ss` seek + 进程启动），顺序播放 / 导出时
//! 后续帧只是从管道读取下一帧；只有向后跳、或向前跳过 `MAX_FORWARD_SEC` 以上时才重启会话。
//! 后台读线程通过有界通道预读若干帧，使解码与 GPU 合成并行。

use crate::{resolve_ffmpeg_bin, MediaIoError, MediaIoResult, RgbaFrame};
use std::io::Read;
use std::path::{Path, PathBuf};
use opencut_pal::command;
use std::process::{Child, Stdio};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::Arc;
use std::thread::JoinHandle;

/// 向前跳转不超过该秒数时顺序读帧丢弃，超过则重新 seek 重启会话
const MAX_FORWARD_SEC: f64 = 2.0;
/// 后台预读帧数（1080p RGBA 每帧约 8MB）
const PREFETCH_FRAMES: usize = 4;

struct Session {
    child: Child,
    /// Option：Drop 时必须先释放接收端，读线程若正阻塞在「预读队列已满」的 send 上才能返回
    rx: Option<Receiver<Vec<u8>>>,
    reader: Option<JoinHandle<()>>,
    /// 下一次 `recv` 将得到的网格帧序号
    next_index: i64,
    eof: bool,
}

impl Drop for Session {
    fn drop(&mut self) {
        // 顺序很重要：先丢弃接收端（解除读线程在满队列上的阻塞），再结束进程，最后等读线程退出。
        // 反过来会死锁：读线程卡在 send，join 永远等不到。
        drop(self.rx.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
    }
}

/// 判定「文件中途断了」时距离标称末尾的最小余量（秒）
const EARLY_EOF_TOLERANCE_SEC: f64 = 1.5;

pub struct VideoStreamDecoder {
    path: PathBuf,
    width: u32,
    height: u32,
    grid_fps: f64,
    session: Option<Session>,
    last: Option<(i64, Arc<RgbaFrame>)>,
    restarts: u64,
    /// 素材标称时长：在它之前就读到文件末尾说明文件损坏 / 不完整（报错而不是定格最后一帧）
    expected_duration: Option<f64>,
}

impl VideoStreamDecoder {
    /// `grid_fps` 为输出帧网格（通常为时间轴 fps）；输出帧等比缩放并透明填充至 width x height
    pub fn new(path: &Path, width: u32, height: u32, grid_fps: f64) -> Self {
        Self {
            path: path.to_path_buf(),
            width: width.max(2),
            height: height.max(2),
            grid_fps: if grid_fps.is_finite() && grid_fps > 0.0 { grid_fps } else { 30.0 },
            session: None,
            last: None,
            restarts: 0,
            expected_duration: None,
        }
    }

    /// 告知素材标称时长（导入时探测到的）；用于区分「正常读到末尾」与「文件中途断了」
    pub fn with_expected_duration(mut self, duration_sec: Option<f64>) -> Self {
        self.expected_duration = duration_sec.filter(|d| d.is_finite() && *d > 0.0);
        self
    }

    /// 会话（ffmpeg 进程）启动次数，用于测试与性能观测
    pub fn restart_count(&self) -> u64 {
        self.restarts
    }

    pub fn grid_index(&self, time_sec: f64) -> i64 {
        (time_sec.max(0.0) * self.grid_fps).round() as i64
    }

    /// 取源素材 `time_sec` 处（量化到帧网格）的帧；超过素材末尾时保持最后一帧
    pub fn frame_at(&mut self, time_sec: f64) -> MediaIoResult<Arc<RgbaFrame>> {
        let index = self.grid_index(time_sec);
        if let Some((last_index, ref frame)) = self.last {
            if last_index == index {
                return Ok(frame.clone());
            }
        }

        let max_forward = (MAX_FORWARD_SEC * self.grid_fps).ceil() as i64;
        let need_restart = match self.session {
            None => true,
            Some(ref s) => index < s.next_index || index > s.next_index + max_forward,
        };
        if need_restart {
            self.start_session(index)?;
        }

        let frame_len = (self.width as usize) * (self.height as usize) * 4;
        let session = self.session.as_mut().expect("session started");
        let mut latest: Option<Vec<u8>> = None;
        while session.next_index <= index && !session.eof {
            match session.rx.as_ref().map(|rx| rx.recv()) {
                Some(Ok(buf)) => {
                    session.next_index += 1;
                    latest = Some(buf);
                }
                _ => session.eof = true,
            }
        }

        match latest {
            Some(data) if data.len() == frame_len => {
                let frame = Arc::new(RgbaFrame {
                    width: self.width,
                    height: self.height,
                    data,
                });
                self.last = Some((index, frame.clone()));
                Ok(frame)
            }
            _ => {
                // 还没到素材标称末尾就读不出帧：文件损坏或不完整。
                // 留 1.5 秒余量：很多录屏 / 手机视频的画面轨比声音轨短一点，标称时长按较长的轨算
                if let Some(total) = self.expected_duration {
                    if time_sec < total - (2.0 / self.grid_fps).max(EARLY_EOF_TOLERANCE_SEC) {
                        return Err(MediaIoError::Process(format!(
                            "{:.2}s 处读不出画面（素材时长 {total:.2}s，文件可能损坏或不完整）",
                            time_sec
                        )));
                    }
                }
                // 读到素材末尾：沿用最后一帧（与 NLE 末帧定格行为一致）
                if let Some((_, ref frame)) = self.last {
                    return Ok(frame.clone());
                }
                Err(MediaIoError::Process(format!(
                    "流式解码未得到任何帧: {} @ {time_sec:.3}s",
                    self.path.display()
                )))
            }
        }
    }

    fn start_session(&mut self, index: i64) -> MediaIoResult<()> {
        self.session = None;
        self.restarts += 1;
        let start_sec = (index as f64) / self.grid_fps;
        let (w, h) = (self.width, self.height);
        // 从前一个关键帧解起，由 fps 滤镜取起点时刻正显示着的画面。精确 seek 会丢掉起点之前的帧，
        // 而可变帧率的录屏在画面静止时几秒才有一帧，那样拿到的是后面才出现的画面
        let vf = format!("fps={}:start_time=0,{}", self.grid_fps, crate::color::rgba_fit_filter(&self.path, w, h)?);
        let file_url = format!("file:{}", self.path.display());

        let mut cmd = command(resolve_ffmpeg_bin());
        cmd.args(["-v", "error", "-nostdin"]);
        if start_sec > 0.0005 {
            cmd.args(["-noaccurate_seek", "-ss", &format!("{start_sec:.6}")]);
        }
        cmd.args([
            "-protocol_whitelist",
            "file",
            "-i",
            &file_url,
            "-an",
            "-sn",
            "-vf",
            &vf,
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

        let mut child = cmd.spawn()?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| MediaIoError::Process("无法打开 ffmpeg stdout 管道".into()))?;
        let frame_len = (w as usize) * (h as usize) * 4;
        let (tx, rx) = sync_channel::<Vec<u8>>(PREFETCH_FRAMES);
        let reader = std::thread::Builder::new()
            .name("opencut-stream-decode".into())
            .spawn(move || loop {
                let mut buf = vec![0u8; frame_len];
                if stdout.read_exact(&mut buf).is_err() {
                    break;
                }
                if tx.send(buf).is_err() {
                    break;
                }
            })?;

        self.session = Some(Session {
            child,
            rx: Some(rx),
            reader: Some(reader),
            next_index: index,
            eof: false,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// 生成每帧亮度递增的 2 秒 30fps 灰度渐变视频：帧 n 的像素值约为 n * 4
    fn synth_ramp(path: &Path) {
        let status = Command::new("ffmpeg")
            .args([
                "-v", "error", "-y", "-f", "lavfi", "-i",
                "color=c=black:s=64x36:r=30:d=2,format=gray,geq=lum='N*4':cb=128:cr=128",
                "-c:v", "libx264", "-g", "15", "-pix_fmt", "yuv420p", "-qp", "0",
            ])
            .arg(path)
            .status()
            .expect("spawn ffmpeg");
        assert!(status.success());
    }

    #[test]
    fn sequential_reads_reuse_one_session_and_follow_grid() {
        let tmp = std::env::temp_dir().join(format!("opencut_stream_{}.mp4", uuid::Uuid::new_v4().simple()));
        synth_ramp(&tmp);
        let mut dec = VideoStreamDecoder::new(&tmp, 64, 36, 30.0);

        let mut lumas = Vec::new();
        for n in 0..30 {
            let f = dec.frame_at(n as f64 / 30.0).expect("frame");
            lumas.push(f.data[(18 * 64 + 32) * 4] as i32);
        }
        assert_eq!(dec.restart_count(), 1, "顺序读帧不应重启 ffmpeg");
        for n in 0..30 {
            assert!((lumas[n] - (n as i32) * 4).abs() <= 3, "帧 {n} 亮度 {} 不符", lumas[n]);
        }

        // 小幅前跳顺序丢帧，不重启
        let f = dec.frame_at(40.0 / 30.0).expect("forward");
        assert!((f.data[(18 * 64 + 32) * 4] as i32 - 160).abs() <= 3);
        assert_eq!(dec.restart_count(), 1);

        // 向后跳必须重启并精确到帧
        let f = dec.frame_at(10.0 / 30.0).expect("backward");
        assert!((f.data[(18 * 64 + 32) * 4] as i32 - 40).abs() <= 3);
        assert_eq!(dec.restart_count(), 2);

        // 超出末尾保持最后一帧
        assert!(dec.frame_at(10.0).is_ok());
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn starting_inside_a_still_stretch_shows_the_frame_on_screen() {
        let tmp = std::env::temp_dir().join(format!("opencut_vfr_{}.mp4", uuid::Uuid::new_v4().simple()));
        crate::testing::synth_vfr(&tmp);
        let shown = |f: &RgbaFrame| (f.data[(18 * 64 + 32) * 4] as i32 + 2) / 4;
        // 第 29 帧从 0.97 秒一直显示到 4 秒
        for (t, want) in [(0.5, 15), (2.0, 29), (3.9, 29), (4.0, 30), (4.5, 45)] {
            let mut dec = VideoStreamDecoder::new(&tmp, 64, 36, 30.0);
            let got = shown(&dec.frame_at(t).unwrap());
            assert!((got - want).abs() <= (t > 4.0) as i32, "从 {t}s 开始读：第 {got} 帧，应为 {want}");
            let still = shown(&crate::decode::decode_frame_rgba(&tmp, t, 64, 36).unwrap());
            assert!((still - want).abs() <= (t > 4.0) as i32, "{t}s 截图：第 {still} 帧，应为 {want}");
        }
        // 从静止段里开始连续读，画面变化的时刻不提前也不推后
        let mut dec = VideoStreamDecoder::new(&tmp, 64, 36, 30.0);
        for n in 60..120 {
            assert_eq!(shown(&dec.frame_at(n as f64 / 30.0).unwrap()), 29, "网格第 {n} 帧");
        }
        assert_eq!(shown(&dec.frame_at(4.0).unwrap()), 30);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn evicting_a_session_with_full_prefetch_does_not_deadlock() {
        let tmp = std::env::temp_dir().join(format!("opencut_stream_evict_{}.mp4", uuid::Uuid::new_v4().simple()));
        synth_ramp(&tmp);
        // 读一帧后后台预读会把队列填满；随后丢弃解码器（触发 Session::drop）必须立即返回
        for _ in 0..3 {
            let mut dec = VideoStreamDecoder::new(&tmp, 64, 36, 30.0);
            dec.frame_at(0.0).expect("frame");
            std::thread::sleep(std::time::Duration::from_millis(200));
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                drop(dec);
                let _ = tx.send(());
            });
            rx.recv_timeout(std::time::Duration::from_secs(5))
                .expect("丢弃解码器时不得死锁");
        }
        let _ = std::fs::remove_file(&tmp);
    }
}
