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
use std::process::{Command, Stdio};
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
        self.dir.join(format!("{:016x}_edit{PROXY_SHORT_SIDE}.mp4", hasher.finish()))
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
        let tmp = out.with_extension("tmp.mp4");
        let mut last_err = String::new();
        for encoder in ["h264_videotoolbox", "libx264"] {
            let _ = std::fs::remove_file(&tmp);
            match run_ffmpeg(src, &tmp, encoder, duration_us, cancel, &mut progress) {
                Ok(()) if tmp.is_file() => {
                    std::fs::rename(&tmp, &out)?;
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
            if !meta.is_file() {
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

fn run_ffmpeg(
    src: &Path,
    tmp: &Path,
    encoder: &str,
    duration_us: f64,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(f32),
) -> Result<(), String> {
    let scale = format!(
        "scale='if(gte(iw,ih),-2,min({s},iw))':'if(gte(iw,ih),min({s},ih),-2)',format=yuv420p",
        s = PROXY_SHORT_SIDE
    );
    let gop = PROXY_GOP.to_string();
    let mut cmd = Command::new(resolve_ffmpeg_bin());
    cmd.args(["-v", "error", "-nostdin", "-y", "-i"])
        .arg(src)
        .args(["-map", "0:v:0", "-an", "-sn", "-dn", "-fps_mode", "passthrough", "-vf", &scale, "-c:v", encoder])
        .args(["-g", &gop, "-bf", "0"]);
    if encoder == "h264_videotoolbox" {
        cmd.args(["-b:v", "5M", "-allow_sw", "1"]);
    } else {
        cmd.args(["-preset", "veryfast", "-tune", "fastdecode", "-crf", "23"]);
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
        {
            let (lock, cv) = &*self.state;
            let mut guard = lock.lock().unwrap();
            guard.status.insert(src.to_path_buf(), ProxyStatus::Queued);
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
        self.emit(src, ProxyStatus::Queued);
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
    use crate::resolve_ffprobe_bin;

    fn make_clip(dir: &Path, name: &str, size: &str, secs: u32) -> PathBuf {
        let p = dir.join(name);
        let ok = Command::new(resolve_ffmpeg_bin())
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
        std::thread::sleep(std::time::Duration::from_millis(50));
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
