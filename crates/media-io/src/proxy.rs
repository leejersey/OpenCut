//! 剪辑代理文件：为拖动播放头不流畅的素材（4K、HEVC、ProRes、高帧率等）生成短 GOP 低分辨率代理。
//!
//! - 代理只含画面（预览声音由 Rust 混音器从原片混出），短边 720p，每 12 帧一个关键帧、无 B 帧，
//!   拖动播放头 / 倒放时每次 seek 最多解码 12 帧；
//! - 保留原始时间戳（`-fps_mode passthrough`），代理与原片逐帧对应，可直接替换预览源；
//! - 独立目录、独立容量上限（LRU），不与缩略图 / 波形缓存互相挤占；导出始终使用原片。

use crate::{probe_media_file, resolve_ffmpeg_bin, MediaIoError, MediaIoResult, MediaProbeInfo};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use opencut_pal::command;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_PROXY_BUDGET_BYTES: u64 = 20 * 1024 * 1024 * 1024; // 20 GiB
/// 代理短边像素
pub const PROXY_SHORT_SIDE: u32 = 720;
/// 关键帧间隔（帧）
pub const PROXY_GOP: u32 = 12;

/// 是否值得为该素材生成剪辑代理：非 H.264、长边超过 1920、或帧率高于 60
pub fn needs_proxy(probe: &MediaProbeInfo) -> bool {
    if !probe.has_video {
        return false;
    }
    let codec = probe.video_codec.as_deref().unwrap_or("").to_ascii_lowercase();
    let long_side = probe.width.unwrap_or(0).max(probe.height.unwrap_or(0));
    codec != "h264" || long_side > 1920 || probe.fps.unwrap_or(0.0) > 60.5
}

#[derive(Debug, Clone)]
pub struct ProxyStore {
    dir: PathBuf,
    budget_bytes: u64,
}

impl ProxyStore {
    pub fn new(dir: PathBuf) -> MediaIoResult<Self> {
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir, budget_bytes: DEFAULT_PROXY_BUDGET_BYTES })
    }

    pub fn with_budget(mut self, budget_bytes: u64) -> Self {
        self.budget_bytes = budget_bytes;
        self
    }

    /// 代理文件路径（源文件路径 + 大小 + 修改时间决定，源文件变化后自动失效）
    pub fn proxy_path(&self, src: &Path) -> PathBuf {
        let mut hasher = DefaultHasher::new();
        src.to_string_lossy().hash(&mut hasher);
        if let Ok(meta) = std::fs::metadata(src) {
            meta.len().hash(&mut hasher);
            if let Ok(dur) = meta.modified().map(|m| m.duration_since(UNIX_EPOCH).unwrap_or_default()) {
                dur.as_secs().hash(&mut hasher);
            }
        }
        // v2：HDR 素材的代理改为色调映射后的 SDR，旧代理自动失效重建
        self.dir.join(format!("{:016x}_edit{PROXY_SHORT_SIDE}_v2.mp4", hasher.finish()))
    }

    /// 已生成的代理（顺便刷新修改时间，LRU 按最近使用保留）
    pub fn ready(&self, src: &Path) -> Option<PathBuf> {
        let p = self.proxy_path(src);
        if !p.is_file() {
            return None;
        }
        if let Ok(f) = std::fs::File::options().write(true).open(&p) {
            let _ = f.set_modified(SystemTime::now());
        }
        Some(p)
    }

    pub fn delete(&self, src: &Path) -> bool {
        std::fs::remove_file(self.proxy_path(src)).is_ok()
    }

    /// 生成代理。`progress` 收到 0..=1 的进度；`cancel` 置位后终止 ffmpeg 并返回错误。
    pub fn build(
        &self,
        src: &Path,
        cancel: &AtomicBool,
        mut progress: impl FnMut(f32),
    ) -> MediaIoResult<PathBuf> {
        let out = self.proxy_path(src);
        if out.is_file() {
            return Ok(out);
        }
        let probe = probe_media_file(src)?;
        if !probe.has_video {
            return Err(MediaIoError::Parse("素材没有视频流，无需代理".into()));
        }
        let duration_us = probe.duration_sec.unwrap_or(0.0) * 1_000_000.0;
        // HDR 素材：生成代理时做色调映射（LUT 放在代理目录，生成一次复用）
        let hdr_lut = hdr_transfer(src).and_then(|k| ensure_hdr_lut(&self.dir, k).ok());
        let tmp = out.with_extension("tmp.mp4");
        let mut last_err = String::new();
        for encoder in [crate::hardware_h264_encoder(), crate::software_h264_encoder()] {
            let _ = std::fs::remove_file(&tmp);
            match run_ffmpeg(src, &tmp, encoder, duration_us, hdr_lut.as_deref(), cancel, &mut progress) {
                Ok(()) if tmp.is_file() => {
                    crate::deliver(&tmp, &out)?;
                    progress(1.0);
                    let _ = self.enforce_budget(&out);
                    return Ok(out);
                }
                Ok(()) => last_err = "ffmpeg 未生成代理文件".into(),
                Err(e) => last_err = e,
            }
            let _ = std::fs::remove_file(&tmp);
            if cancel.load(Ordering::Relaxed) {
                return Err(MediaIoError::Process("已取消".into()));
            }
        }
        Err(MediaIoError::Process(last_err))
    }

    /// 超出容量上限时按最近使用时间删除最旧的代理（保留 `keep`）
    pub fn enforce_budget(&self, keep: &Path) -> MediaIoResult<u64> {
        let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
        let mut total = 0;
        for entry in std::fs::read_dir(&self.dir)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            let is_proxy = entry.path().extension().is_some_and(|e| e == "mp4");
            if !meta.is_file() || !is_proxy {
                continue;
            }
            total += meta.len();
            entries.push((entry.path(), meta.len(), meta.modified().unwrap_or(UNIX_EPOCH)));
        }
        entries.sort_by_key(|e| e.2);
        let mut freed = 0;
        for (path, len, _) in entries {
            if total <= self.budget_bytes {
                break;
            }
            if path == keep {
                continue;
            }
            if std::fs::remove_file(&path).is_ok() {
                total -= len;
                freed += len;
            }
        }
        Ok(freed)
    }
}

/// HDR 传递函数
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdrTransfer {
    Pq,
    Hlg,
}

impl HdrTransfer {
    pub fn from_ffmpeg_name(name: &str) -> Option<Self> {
        match name {
            "smpte2084" => Some(Self::Pq),
            "arib-std-b67" => Some(Self::Hlg),
            _ => None,
        }
    }
}

/// 读取视频流的传递函数，PQ（smpte2084）/ HLG（arib-std-b67）视为 HDR
pub fn hdr_transfer(path: &Path) -> Option<HdrTransfer> {
    let out = command(crate::resolve_ffprobe_bin())
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=color_transfer", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .ok()?;
    HdrTransfer::from_ffmpeg_name(String::from_utf8_lossy(&out.stdout).trim().trim_end_matches(','))
}

/// HDR（BT.2020 PQ / HLG）→ SDR（BT.709）的色调映射：输入 / 输出均为 0~1 的 R'G'B'
pub fn hdr_to_sdr(kind: HdrTransfer, rgb: [f64; 3]) -> [f64; 3] {
    // 1) 解码到线性亮度（尼特）
    let lin: [f64; 3] = match kind {
        HdrTransfer::Pq => {
            let (m1, m2) = (2610.0 / 16384.0, 2523.0 / 4096.0 * 128.0);
            let (c1, c2, c3) = (3424.0 / 4096.0, 2413.0 / 4096.0 * 32.0, 2392.0 / 4096.0 * 32.0);
            rgb.map(|e: f64| {
                let p = e.clamp(0.0, 1.0).powf(1.0 / m2);
                ((p - c1).max(0.0) / (c2 - c3 * p)).powf(1.0 / m1) * 10_000.0
            })
        }
        HdrTransfer::Hlg => {
            let (a, b, c) = (0.178_832_77, 0.284_668_92, 0.559_910_73);
            let scene = rgb.map(|e: f64| {
                let e = e.clamp(0.0, 1.0);
                if e <= 0.5 { e * e / 3.0 } else { (((e - c) / a).exp() + b) / 12.0 }
            });
            // 1000 尼特显示器上的 OOTF（系统 gamma 1.2）
            let ys = 0.2627 * scene[0] + 0.6780 * scene[1] + 0.0593 * scene[2];
            let gain = 1000.0 * ys.max(1e-6).powf(0.2);
            scene.map(|v| v * gain)
        }
    };
    // 2) 以 203 尼特（BT.2408 参考白）为 SDR 白，按亮度做 Reinhard 扩展色调映射（保持色相）
    let white = 203.0;
    let rel = lin.map(|v| v / white);
    let y = 0.2627 * rel[0] + 0.6780 * rel[1] + 0.0593 * rel[2];
    let lw = 1000.0 / white;
    let mapped = if y > 1e-9 { y * (1.0 + y / (lw * lw)) / (1.0 + y) } else { 0.0 };
    let scale = if y > 1e-9 { mapped / y } else { 0.0 };
    let t = rel.map(|v| v * scale);
    // 3) BT.2020 → BT.709 色域
    let m = [
        [1.6605, -0.5876, -0.0728],
        [-0.1246, 1.1329, -0.0083],
        [-0.0182, -0.1006, 1.1187],
    ];
    let c709 = [0, 1, 2].map(|i| (m[i][0] * t[0] + m[i][1] * t[1] + m[i][2] * t[2]).clamp(0.0, 1.0));
    // 4) 按 2.4 gamma 编码（BT.1886 显示）
    c709.map(|v| v.powf(1.0 / 2.4))
}

/// 生成（或复用）HDR→SDR 的 33³ 3D LUT（.cube）
pub fn ensure_hdr_lut(dir: &Path, kind: HdrTransfer) -> std::io::Result<PathBuf> {
    let path = dir.join(match kind {
        HdrTransfer::Pq => "hdr_pq_to_bt709_v1.cube",
        HdrTransfer::Hlg => "hdr_hlg_to_bt709_v1.cube",
    });
    if path.is_file() {
        return Ok(path);
    }
    const N: usize = 33;
    let mut out = String::with_capacity(N * N * N * 28);
    out.push_str("TITLE \"OpenCut HDR to SDR\"\nLUT_3D_SIZE 33\n");
    // .cube 约定：R 变化最快，其次 G，最后 B
    for b in 0..N {
        for g in 0..N {
            for r in 0..N {
                let f = |i: usize| i as f64 / (N - 1) as f64;
                let o = hdr_to_sdr(kind, [f(r), f(g), f(b)]);
                out.push_str(&format!("{:.6} {:.6} {:.6}\n", o[0], o[1], o[2]));
            }
        }
    }
    // 多个解码会话可能同时生成：临时文件各用各的，最后原子改名
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    std::fs::write(&tmp, out)?;
    crate::deliver(&tmp, &path)?;
    Ok(path)
}

fn run_ffmpeg(
    src: &Path,
    tmp: &Path,
    encoder: &str,
    duration_us: f64,
    hdr_lut: Option<&Path>,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(f32),
) -> Result<(), String> {
    let dims = format!(
        "scale='if(gte(iw,ih),-2,min({s},iw))':'if(gte(iw,ih),min({s},ih),-2)'",
        s = PROXY_SHORT_SIDE
    );
    let scale = match hdr_lut {
        // HDR：按 BT.2020 转成 RGB → 套色调映射 LUT → 转回 BT.709 YUV（代理在 SDR 预览里色彩正常）
        Some(lut) => {
            let lut = crate::color::lut3d_filter(lut);
            format!(
                "{dims}:in_color_matrix=bt2020:in_range=tv,format=gbrp16le,{lut},scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv"
            )
        }
        None => format!("{dims},format=yuv420p"),
    };
    let gop = PROXY_GOP.to_string();
    let mut cmd = command(resolve_ffmpeg_bin());
    cmd.args(["-v", "error", "-nostdin", "-y", "-i"])
        .arg(src)
        .args(["-map", "0:v:0", "-an", "-sn", "-dn", "-fps_mode", "passthrough", "-vf", &scale])
        .args(crate::h264_encoder_args(encoder, "5M", &["-preset", "veryfast", "-tune", "fastdecode", "-crf", "23"]))
        // 保留可变帧率素材每帧的准确时间；不指定时会取整到标称帧率，相邻两帧挤在一起
        .args(["-g", &gop, "-bf", "0", "-enc_time_base", "1:90000"]);
    if hdr_lut.is_some() {
        cmd.args(["-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709"]);
    }
    cmd.args(["-movflags", "+faststart", "-f", "mp4", "-progress", "pipe:1", "-nostats"])
        .arg(tmp)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let mut stderr = child.stderr.take().expect("stderr piped");
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let stdout = child.stdout.take().expect("stdout piped");
    let mut cancelled = false;
    for line in BufReader::new(stdout).lines() {
        let Ok(line) = line else { break };
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            cancelled = true;
            break;
        }
        if let Some(v) = line.strip_prefix("out_time_us=") {
            if let (Ok(us), true) = (v.trim().parse::<f64>(), duration_us > 0.0) {
                progress((us / duration_us).clamp(0.0, 0.99) as f32);
            }
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let err = err_reader.join().unwrap_or_default();
    if cancelled {
        return Err("已取消".into());
    }
    if status.success() {
        Ok(())
    } else {
        Err(format!("{encoder}: {}", err.trim()))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "state")]
pub enum ProxyStatus {
    /// 没有代理，也不需要（素材本身拖动流畅）
    NotNeeded,
    /// 没有代理
    None,
    Queued,
    Building { progress: f32 },
    Ready { proxy_path: String },
    Failed { error: String },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyEvent {
    pub source_path: String,
    pub status: ProxyStatus,
}

type Listener = Arc<dyn Fn(ProxyEvent) + Send + Sync>;

struct QueueState {
    pending: VecDeque<PathBuf>,
    status: HashMap<PathBuf, ProxyStatus>,
    current: Option<(PathBuf, Arc<AtomicBool>)>,
    worker_started: bool,
}

/// 代理生成队列：后台单线程逐个生成（同时只跑一个 ffmpeg，避免抢占预览解码），状态变化回调通知
#[derive(Clone)]
pub struct ProxyQueue {
    store: Arc<ProxyStore>,
    state: Arc<(Mutex<QueueState>, Condvar)>,
    listener: Listener,
    /// 已知就绪的代理（源路径 → 代理路径），供逐帧预览查询，不触碰文件系统
    known_ready: Arc<Mutex<HashMap<PathBuf, PathBuf>>>,
}

impl ProxyQueue {
    pub fn new(store: ProxyStore, listener: impl Fn(ProxyEvent) + Send + Sync + 'static) -> Self {
        Self {
            store: Arc::new(store),
            state: Arc::new((
                Mutex::new(QueueState {
                    pending: VecDeque::new(),
                    status: HashMap::new(),
                    current: None,
                    worker_started: false,
                }),
                Condvar::new(),
            )),
            listener: Arc::new(listener),
            known_ready: Arc::default(),
        }
    }

    /// 已知就绪的代理路径（只查内存；状态查询 / 生成完成时更新）
    pub fn ready_path_cached(&self, src: &Path) -> Option<PathBuf> {
        self.known_ready.lock().ok()?.get(src).cloned()
    }

    fn remember(&self, src: &Path, proxy: Option<PathBuf>) {
        if let Ok(mut m) = self.known_ready.lock() {
            match proxy {
                Some(p) => {
                    m.insert(src.to_path_buf(), p);
                }
                None => {
                    m.remove(src);
                }
            }
        }
    }

    pub fn store(&self) -> &ProxyStore {
        &self.store
    }

    fn emit(&self, src: &Path, status: ProxyStatus) {
        (self.listener)(ProxyEvent { source_path: src.to_string_lossy().into_owned(), status });
    }

    /// 当前状态（不触发生成）
    pub fn status(&self, src: &Path) -> ProxyStatus {
        if let Some(p) = self.store.ready(src) {
            self.remember(src, Some(p.clone()));
            return ProxyStatus::Ready { proxy_path: p.to_string_lossy().into_owned() };
        }
        self.remember(src, None);
        let guard = self.state.0.lock().unwrap();
        match guard.status.get(src) {
            Some(s @ (ProxyStatus::Queued | ProxyStatus::Building { .. } | ProxyStatus::Failed { .. })) => s.clone(),
            _ => ProxyStatus::None,
        }
    }

    /// 请求生成：已有代理直接返回 Ready；`force = false` 时不需要代理的素材返回 NotNeeded
    pub fn request(&self, src: &Path, force: bool) -> ProxyStatus {
        let current = self.status(src);
        if matches!(current, ProxyStatus::Ready { .. } | ProxyStatus::Queued | ProxyStatus::Building { .. }) {
            return current;
        }
        if !force {
            match probe_media_file(src) {
                Ok(probe) if needs_proxy(&probe) => {}
                Ok(_) => return ProxyStatus::NotNeeded,
                Err(e) => return ProxyStatus::Failed { error: e.to_string() },
            }
        }
        // 先发出「排队中」再交给后台线程：否则后台线程可能先发出「生成中」，界面最后停在「排队中」
        self.state.0.lock().unwrap().status.insert(src.to_path_buf(), ProxyStatus::Queued);
        self.emit(src, ProxyStatus::Queued);
        {
            let (lock, cv) = &*self.state;
            let mut guard = lock.lock().unwrap();
            guard.pending.push_back(src.to_path_buf());
            if !guard.worker_started {
                guard.worker_started = true;
                let me = self.clone();
                std::thread::Builder::new()
                    .name("opencut-proxy".into())
                    .spawn(move || me.worker())
                    .expect("spawn proxy worker");
            }
            cv.notify_one();
        }
        ProxyStatus::Queued
    }

    /// 取消排队或正在生成的代理
    pub fn cancel(&self, src: &Path) {
        let mut guard = self.state.0.lock().unwrap();
        guard.pending.retain(|p| p != src);
        if let Some((cur, flag)) = &guard.current {
            if cur == src {
                flag.store(true, Ordering::Relaxed);
            }
        }
        guard.status.remove(src);
        drop(guard);
        self.emit(src, ProxyStatus::None);
    }

    /// 删除代理（之后预览改回原片）
    pub fn delete(&self, src: &Path) {
        self.cancel(src);
        self.store.delete(src);
        self.remember(src, None);
        self.emit(src, ProxyStatus::None);
    }

    fn worker(&self) {
        loop {
            let (src, flag) = {
                let (lock, cv) = &*self.state;
                let mut guard = lock.lock().unwrap();
                while guard.pending.is_empty() {
                    guard = cv.wait(guard).unwrap();
                }
                let src = guard.pending.pop_front().unwrap();
                let flag = Arc::new(AtomicBool::new(false));
                guard.current = Some((src.clone(), Arc::clone(&flag)));
                guard.status.insert(src.clone(), ProxyStatus::Building { progress: 0.0 });
                (src, flag)
            };
            self.emit(&src, ProxyStatus::Building { progress: 0.0 });
            let mut last_sent = -1.0_f32;
            let result = self.store.build(&src, &flag, |p| {
                // 每 2% 通知一次，避免事件刷屏
                if p - last_sent >= 0.02 {
                    last_sent = p;
                    if let Ok(mut g) = self.state.0.lock() {
                        g.status.insert(src.clone(), ProxyStatus::Building { progress: p });
                    }
                    self.emit(&src, ProxyStatus::Building { progress: p });
                }
            });
            let cancelled = flag.load(Ordering::Relaxed);
            if let Ok(p) = &result {
                self.remember(&src, Some(p.clone()));
            }
            let status = match result {
                Ok(p) => ProxyStatus::Ready { proxy_path: p.to_string_lossy().into_owned() },
                Err(_) if cancelled => ProxyStatus::None,
                Err(e) => ProxyStatus::Failed { error: e.to_string() },
            };
            {
                let mut guard = self.state.0.lock().unwrap();
                guard.current = None;
                match &status {
                    ProxyStatus::Failed { .. } => {
                        guard.status.insert(src.clone(), status.clone());
                    }
                    _ => {
                        guard.status.remove(&src);
                    }
                }
            }
            self.emit(&src, status);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use crate::resolve_ffprobe_bin;

    fn make_clip(dir: &Path, name: &str, size: &str, secs: u32) -> PathBuf {
        let p = dir.join(name);
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!("testsrc2=size={size}:rate=30:duration={secs}"))
            // 长 GOP 的原片（像手机 / 相机素材）
            .args(["-c:v", "libx264", "-preset", "ultrafast", "-g", "300", "-pix_fmt", "yuv420p"])
            .arg(&p)
            .status()
            .expect("ffmpeg")
            .success();
        assert!(ok);
        p
    }

    fn keyframe_times(p: &Path) -> Vec<f64> {
        let out = Command::new(resolve_ffprobe_bin())
            .args(["-v", "error", "-select_streams", "v:0", "-skip_frame", "nokey", "-show_entries", "frame=pts_time", "-of", "csv=p=0"])
            .arg(p)
            .output()
            .expect("ffprobe");
        String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.trim().trim_end_matches(',').parse().ok()).collect()
    }

    #[test]
    fn builds_short_gop_720p_proxy_matching_source_timing() {
        let dir = std::env::temp_dir().join(format!("opencut_proxy_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = make_clip(&dir, "uhd.mp4", "2560x1440", 4);
        let src_probe = probe_media_file(&src).unwrap();
        assert!(needs_proxy(&src_probe), "长边 2560 需要代理");

        let store = ProxyStore::new(dir.join("proxies")).unwrap();
        let mut seen = Vec::new();
        let out = store.build(&src, &AtomicBool::new(false), |p| seen.push(p)).unwrap();
        assert_eq!(store.ready(&src), Some(out.clone()));
        assert_eq!(seen.last().copied(), Some(1.0));

        let probe = probe_media_file(&out).unwrap();
        assert_eq!(probe.height, Some(720));
        assert_eq!(probe.width, Some(1280));
        assert!(!probe.has_audio, "代理只含画面");
        assert!((probe.duration_sec.unwrap() - src_probe.duration_sec.unwrap()).abs() < 0.1, "时长与原片一致");
        let keys = keyframe_times(&out);
        assert!(keys.len() >= 9, "4 秒 30fps、每 12 帧一个关键帧: {keys:?}");
        for w in keys.windows(2) {
            assert!(w[1] - w[0] <= 12.0 / 30.0 + 0.01, "关键帧间隔不超过 12 帧: {keys:?}");
        }

        assert!(store.delete(&src));
        assert!(store.ready(&src).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hdr_tonemap_curve_is_sane() {
        // 黑还是黑；PQ 参考白（203 尼特，约 0.58）落在 SDR 中高亮；越亮越接近 1 但不超过
        assert_eq!(hdr_to_sdr(HdrTransfer::Pq, [0.0; 3]), [0.0; 3]);
        let white = hdr_to_sdr(HdrTransfer::Pq, [0.58; 3])[1];
        assert!((0.6..0.85).contains(&white), "参考白 {white}");
        let peak = hdr_to_sdr(HdrTransfer::Pq, [0.75; 3])[1]; // 约 1000 尼特
        assert!(peak > white && peak <= 1.0, "高光压缩 {peak}");
        let hlg = hdr_to_sdr(HdrTransfer::Hlg, [0.75; 3])[1]; // HLG 75% ≈ 参考白
        assert!((0.55..0.9).contains(&hlg), "HLG 参考白 {hlg}");
        // 纯红在色域转换后不会溢出
        assert!(hdr_to_sdr(HdrTransfer::Pq, [0.6, 0.0, 0.0]).iter().all(|v| (0.0..=1.0).contains(v)));
    }

    #[test]
    fn hdr_source_gets_tonemapped_sdr_proxy() {
        let dir = std::env::temp_dir().join(format!("opencut_proxy_hdr_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let raw = dir.join("raw.mov");
        let src = dir.join("pq.mov");
        let made = Command::new(resolve_ffmpeg_bin())
            // 纯中灰：PQ 信号 0.5 ≈ 92 尼特，色调映射后应明显变亮（约 0.62）
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=gray:size=1280x720:rate=30:duration=1"])
            .args(["-pix_fmt", "p010le", "-c:v", "hevc_videotoolbox", "-profile:v", "main10", "-tag:v", "hvc1"])
            .arg(&raw)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
            && Command::new(resolve_ffmpeg_bin())
                .args(["-v", "error", "-y", "-i"])
                .arg(&raw)
                .args(["-c", "copy", "-bsf:v", "hevc_metadata=colour_primaries=9:transfer_characteristics=16:matrix_coefficients=9"])
                .arg(&src)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
        if !made {
            eprintln!("本机无法生成 HEVC 10bit 测试素材，跳过");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        assert_eq!(hdr_transfer(&src), Some(HdrTransfer::Pq));
        let store = ProxyStore::new(dir.join("proxies")).unwrap();
        let out = store.build(&src, &AtomicBool::new(false), |_| {}).unwrap();
        let tags = Command::new(crate::resolve_ffprobe_bin())
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=color_transfer,pix_fmt", "-of", "csv=p=0"])
            .arg(&out)
            .output()
            .unwrap();
        let tags = String::from_utf8_lossy(&tags.stdout);
        assert!(tags.contains("bt709") && tags.contains("yuv420p"), "{tags}");
        let yavg = |p: &Path| -> f64 {
            let o = Command::new(resolve_ffmpeg_bin())
                .args(["-v", "error", "-i"])
                .arg(p)
                .args(["-vf", "scale=640:-2,format=yuv420p,signalstats,metadata=print:key=lavfi.signalstats.YAVG:file=-", "-frames:v", "1", "-f", "null", "-"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .find_map(|l| l.split("YAVG=").nth(1).and_then(|v| v.trim().parse().ok()))
                .unwrap_or(0.0)
        };
        let (mapped, naive) = (yavg(&out), yavg(&src));
        assert!(mapped > naive + 15.0, "PQ 中灰应被映射得更亮（映射后 {mapped}，直接截 8bit {naive}）");
        assert!(dir.join("proxies/hdr_pq_to_bt709_v1.cube").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plain_1080p_h264_does_not_need_proxy_and_budget_evicts_oldest() {
        let probe = |codec: &str, w: u32, h: u32, fps: f64| MediaProbeInfo {
            duration_sec: Some(10.0),
            width: Some(w),
            height: Some(h),
            fps: Some(fps),
            has_video: true,
            has_audio: true,
            video_codec: Some(codec.into()),
            audio_codec: Some("aac".into()),
            video_duration_sec: None,
            audio_duration_sec: None,
            audio_start_sec: None,
            audio_end_sec: None,
        };
        assert!(!needs_proxy(&probe("h264", 1920, 1080, 30.0)));
        assert!(!needs_proxy(&probe("h264", 1080, 1920, 60.0)), "竖屏 1080p");
        assert!(needs_proxy(&probe("hevc", 1920, 1080, 30.0)));
        assert!(needs_proxy(&probe("prores", 1920, 1080, 25.0)));
        assert!(needs_proxy(&probe("h264", 3840, 2160, 30.0)));
        assert!(needs_proxy(&probe("h264", 1920, 1080, 120.0)));

        let dir = std::env::temp_dir().join(format!("opencut_proxy_budget_{}", uuid::Uuid::new_v4().simple()));
        let store = ProxyStore::new(dir.clone()).unwrap().with_budget(150);
        let old = dir.join("a_edit720.mp4");
        let new = dir.join("b_edit720.mp4");
        std::fs::write(&old, vec![0u8; 100]).unwrap();
        std::fs::File::options().write(true).open(&old).unwrap()
            .set_modified(SystemTime::now() - std::time::Duration::from_secs(3600)).unwrap();
        std::fs::write(&new, vec![0u8; 100]).unwrap();
        assert_eq!(store.enforce_budget(&new).unwrap(), 100);
        assert!(!old.exists() && new.exists(), "删掉最久未用的代理");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn queue_reports_progress_and_ready() {
        let dir = std::env::temp_dir().join(format!("opencut_proxy_q_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = make_clip(&dir, "small.mp4", "640x360", 2);
        let events: Arc<Mutex<Vec<ProxyEvent>>> = Arc::default();
        let sink = Arc::clone(&events);
        let q = ProxyQueue::new(ProxyStore::new(dir.join("proxies")).unwrap(), move |e| sink.lock().unwrap().push(e));
        assert_eq!(q.request(&src, false), ProxyStatus::NotNeeded, "小的 H.264 不需要代理");
        assert_eq!(q.request(&src, true), ProxyStatus::Queued, "手动强制生成");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !matches!(q.status(&src), ProxyStatus::Ready { .. }) {
            assert!(std::time::Instant::now() < deadline, "代理生成超时: {:?}", q.status(&src));
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // 状态变为 Ready 与「完成」事件送达之间有先后，等事件到齐（并行跑测试时可能慢一点）
        while !matches!(events.lock().unwrap().last().map(|e| &e.status), Some(ProxyStatus::Ready { .. })) {
            assert!(std::time::Instant::now() < deadline, "未收到完成事件");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let ev = events.lock().unwrap();
        assert!(matches!(ev.first().map(|e| &e.status), Some(ProxyStatus::Queued)));
        assert!(matches!(ev.last().map(|e| &e.status), Some(ProxyStatus::Ready { .. })));
        drop(ev);
        assert!(q.ready_path_cached(&src).is_some());
        q.delete(&src);
        assert!(q.ready_path_cached(&src).is_none());
        assert_eq!(q.status(&src), ProxyStatus::None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
