//! 剪辑切点吸附到真实静音。
//!
//! ASR（尤其 Whisper 系列）的逐字时间戳普遍偏早：字的尾音常常比 `end_ms` 多出 40~220ms。
//! 直接按时间戳切会吞掉字尾，衔接处听起来像「卡一下」。这里用源音频的能量包络修正切点：
//! - 片段结尾：从 ASR 结束时间往后找，直到声音真正停下（持续静音），再留少量余量；
//! - 片段开头：从 ASR 开始时间往前找，到真正起音之前；
//! - 搜索都不越过相邻字（含被删掉的字）的边界，避免把删掉的口癖又带回来；
//!   找不到持续静音时取窗口内能量最低点（两字之间的谷底）。

use opencut_media_io::compute_energy_envelope;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const BIN_MS: u64 = 10;
/// 结尾向后最多搜索的时长
const MAX_TAIL_SEARCH_MS: u64 = 300;
/// 开头向前最多搜索的时长
const MAX_HEAD_SEARCH_MS: u64 = 300;
/// 认定为「声音已停」所需的连续静音时长
const QUIET_RUN_MS: u64 = 30;
/// 吸附到静音后保留的呼吸余量
pub const SNAP_PAD_MS: u64 = 60;
/// 比说话声低这么多就听不出在说话了：句尾余音、换气、环境声都在这条线以下
const SPEECH_GATE_DB: f32 = 20.0;
/// 允许越过相邻字 ASR 边界的容差（相邻字的时间戳同样可能偏早）
pub const NEIGHBOR_SLACK_MS: u64 = 60;

pub struct EnergyEnvelope {
    db: Vec<f32>,
    floor_db: f32,
    speech_db: f32,
}

fn envelope_cache() -> &'static Mutex<HashMap<PathBuf, Arc<EnergyEnvelope>>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Arc<EnergyEnvelope>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 音量包络的磁盘缓存位置：文件大小或修改时间变了就是另一份
fn saved_envelope_path(path: &Path) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    let meta = std::fs::metadata(path).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (path, meta.len(), meta.modified().ok()?, BIN_MS, "energy-v2").hash(&mut h);
    Some(crate::tools::data_dir().join("cache").join("energy").join(format!("{:016x}.bin", h.finish())))
}

/// 每格存成 0.01 dB 精度的 i16
fn read_saved_envelope(path: &Path) -> Option<Vec<f32>> {
    let bytes = std::fs::read(path).ok()?;
    (!bytes.is_empty() && bytes.len() % 2 == 0)
        .then(|| bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 100.0).collect())
}

fn save_envelope(path: &Path, db: &[f32]) {
    let bytes: Vec<u8> = db.iter().flat_map(|v| ((v * 100.0).round() as i16).to_le_bytes()).collect();
    // 先写临时文件再改名，中途退出不会留下半份；写不成也只是下次重新计算
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let _ = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| std::fs::write(&tmp, bytes))
        .and_then(|_| opencut_pal::replace_file(&tmp, path));
}

impl EnergyEnvelope {
    pub fn from_db(db: Vec<f32>) -> Self {
        let mut sorted: Vec<f32> = db.iter().copied().filter(|v| v.is_finite()).collect();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let floor_db = sorted
            .get(sorted.len() / 10)
            .copied()
            .unwrap_or(-60.0);
        let speech_db = sorted
            .get(sorted.len() * 9 / 10)
            .copied()
            .unwrap_or(floor_db);
        Self {
            db,
            floor_db,
            speech_db,
        }
    }

    /// 全局静音门限（避免超长死寂段中局部 ±2s 窗口全是底噪导致阈值失效）；
    /// 当整条音频动态范围过小（<12dB）时返回 None 保守不切。
    pub fn silence_threshold(&self) -> Option<f32> {
        if self.speech_db - self.floor_db < 12.0 {
            return None;
        }
        Some((self.floor_db + 8.0).max(self.speech_db - SPEECH_GATE_DB).min(self.speech_db - 15.0))
    }

    /// 扫描 `[start_ms, end_ms)` 内所有真实持续时长 >= `min_silence_ms` 的静音区间。
    /// 容忍静音中 <= 30ms 的极短底噪/键盘毛刺（只要峰值远低于正常说话电平），绝不误切人声。
    pub fn find_silences(&self, start_ms: u64, end_ms: u64, min_silence_ms: u64) -> Vec<(u64, u64)> {
        let Some(thr) = self.silence_threshold() else {
            return Vec::new();
        };
        if end_ms <= start_ms || end_ms - start_ms < min_silence_ms {
            return Vec::new();
        }
        let max_glitch_bins: usize = 3; // 30ms
        let glitch_ceil_db = self.speech_db - 10.0;

        let b_start = (start_ms / BIN_MS) as usize;
        let b_end = ((end_ms + BIN_MS - 1) / BIN_MS).min(self.db.len() as u64) as usize;
        if b_start >= b_end {
            return Vec::new();
        }

        let mut out = Vec::new();
        let mut i = b_start;
        while i < b_end {
            if self.db[i] < thr {
                let run_start = i;
                let mut run_end = i;
                while i < b_end {
                    if self.db[i] < thr {
                        run_end = i + 1;
                        i += 1;
                    } else {
                        // 检查是否为 <=30ms 的微弱噼啪毛刺
                        let mut g = 0;
                        let mut strong = false;
                        while i + g < b_end && g <= max_glitch_bins && self.db[i + g] >= thr {
                            if self.db[i + g] >= glitch_ceil_db {
                                strong = true;
                                break;
                            }
                            g += 1;
                        }
                        if !strong && g <= max_glitch_bins && i + g < b_end && self.db[i + g] < thr {
                            i += g;
                        } else {
                            break;
                        }
                    }
                }
                let s_ms = (run_start as u64 * BIN_MS).max(start_ms);
                let e_ms = (run_end as u64 * BIN_MS).min(end_ms);
                if e_ms.saturating_sub(s_ms) >= min_silence_ms {
                    out.push((s_ms, e_ms));
                }
            } else {
                i += 1;
            }
        }
        out
    }

    /// 加载（并按路径缓存）素材的能量包络；首次需解码整段音频
    pub fn load(path: &Path) -> Option<Arc<Self>> {
        if let Some(env) = envelope_cache().lock().ok()?.get(path) {
            return Some(Arc::clone(env));
        }
        let saved = saved_envelope_path(path);
        let db = match saved.as_deref().and_then(read_saved_envelope) {
            Some(db) => db,
            None => {
                let db = compute_energy_envelope(path, BIN_MS as u32).ok()?;
                // 短素材解码很快，不值得落盘
                if let Some(p) = saved.filter(|_| db.len() as u64 * BIN_MS >= 60_000) {
                    save_envelope(&p, &db);
                }
                db
            }
        };
        let env = Arc::new(Self::from_db(db));
        envelope_cache()
            .lock()
            .ok()?
            .insert(path.to_path_buf(), Arc::clone(&env));
        Some(env)
    }

    /// 全片能量中位数（dB）
    pub fn median_db(&self) -> f32 {
        let mut v: Vec<f32> = self.db.iter().copied().filter(|x| x.is_finite()).collect();
        if v.is_empty() {
            return self.floor_db;
        }
        v.sort_by(|a, b| a.total_cmp(b));
        v[v.len() / 2]
    }

    /// `[lo, hi)` 毫秒内的平均能量（dB，只统计高于底噪的发音部分）
    pub fn mean_db(&self, lo: u64, hi: u64) -> f32 {
        let floor = self.floor_db + 10.0;
        let vals: Vec<f32> = (lo / BIN_MS..hi / BIN_MS)
            .filter_map(|b| self.db.get(b as usize).copied())
            .filter(|v| *v > floor)
            .collect();
        if vals.is_empty() {
            return self.floor_db;
        }
        vals.iter().sum::<f32>() / vals.len() as f32
    }

    fn db_at(&self, ms: u64) -> f32 {
        self.db
            .get((ms / BIN_MS) as usize)
            .copied()
            .unwrap_or(self.floor_db)
    }

    /// 说话与停顿的分界：以切点附近 ±2s 的局部底噪（房间环境声）为基准 +8dB，且比附近说话电平低 15~20dB。
    /// 安静的录音里只看底噪会把句尾余音和换气都当成说话，停顿量短、留得过长；所以还要看离说话声差多少。
    /// 不用全局底噪：片头片尾的数字静音会把门限拉得过低，导致在有环境声的素材上永远等不到「静音」。
    pub fn threshold_near(&self, ms: u64) -> f32 {
        let lo = ms.saturating_sub(2000) / BIN_MS;
        let hi = ((ms + 2000) / BIN_MS) as usize;
        let mut window: Vec<f32> = self
            .db
            .get(lo as usize..hi.min(self.db.len()))
            .unwrap_or(&[])
            .to_vec();
        if window.is_empty() {
            return self.floor_db + 8.0;
        }
        window.sort_by(|a, b| a.total_cmp(b));
        let local_floor = window[window.len() / 10];
        let speech_level = window[window.len() * 9 / 10];
        // 附近大半是停顿时，局部的「说话电平」会偏低，用全片说话电平兜底
        let speech_level = speech_level.max(self.speech_db - 8.0);
        (local_floor + 8.0).max(speech_level - SPEECH_GATE_DB).min(speech_level - 15.0)
    }

    /// 这一格是不是在发声。环境声起伏大时单格会冒尖，所以还要看前后 50ms 的平均
    fn voiced_at(&self, ms: u64, thr: f32) -> bool {
        if self.db_at(ms) < thr {
            return false;
        }
        let bin = (ms / BIN_MS) as usize;
        let near = self.db.get(bin.saturating_sub(2)..(bin + 3).min(self.db.len())).unwrap_or(&[]);
        near.iter().sum::<f32>() >= thr * near.len() as f32
    }

    fn quiet_run_from(&self, t: u64, thr: f32) -> bool {
        (0..QUIET_RUN_MS / BIN_MS).all(|k| !self.voiced_at(t + k * BIN_MS, thr))
    }

    fn argmin(&self, lo: u64, hi: u64) -> u64 {
        let mut best = (lo, f32::MAX);
        let mut t = lo;
        while t <= hi {
            let v = self.db_at(t);
            if v < best.1 {
                best = (t, v);
            }
            t += BIN_MS;
        }
        best.0
    }

    /// `[lo, hi)` 内是否有发音
    pub fn has_speech(&self, lo: u64, hi: u64) -> bool {
        self.voiced_above(lo, hi, self.threshold_near(lo))
    }

    fn voiced_above(&self, lo: u64, hi: u64, thr: f32) -> bool {
        (lo..hi).step_by(BIN_MS as usize).any(|t| self.voiced_at(t, thr))
    }

    /// 切在这里会不会听出吞字：余音正好落在分界线上下时不算，要明显高出才算
    fn clips_speech(&self, lo: u64, hi: u64) -> bool {
        self.voiced_above(lo, hi, self.threshold_near(lo) + 4.0)
    }

    /// `[lo, hi)` 内的各段发声；间隔短于 `min_gap_ms` 的连成一段，不足 40ms 的杂音忽略
    pub fn voiced_runs(&self, lo: u64, hi: u64, min_gap_ms: u64) -> Vec<(u64, u64)> {
        let thr = self.threshold_near((lo + hi) / 2);
        let mut runs: Vec<(u64, u64)> = Vec::new();
        for t in (lo..hi).step_by(BIN_MS as usize).filter(|t| self.voiced_at(*t, thr)) {
            let end = (t + BIN_MS).min(hi);
            match runs.last_mut() {
                Some(r) if t < r.1 + min_gap_ms => r.1 = end,
                _ => runs.push((t, end)),
            }
        }
        runs.retain(|r| r.1 - r.0 >= 40);
        runs
    }

    /// `[lo, hi)` 内接近说话音量的总时长：比常见底噪、呼吸声高得多，用来认出没被识别成文字的人声
    pub fn loud_ms(&self, lo: u64, hi: u64) -> u64 {
        let thr = (self.speech_db - 14.0).max(self.floor_db + 10.0);
        (lo / BIN_MS..hi / BIN_MS).filter(|b| self.db.get(*b as usize).is_some_and(|v| *v >= thr)).count() as u64 * BIN_MS
    }

    /// 从 `ms` 往前，到最近一次发音结束之间的静音时长（最多看 `max_ms`）
    pub fn silence_before(&self, ms: u64, max_ms: u64) -> u64 {
        let thr = self.threshold_near(ms);
        let mut t = ms;
        while t >= BIN_MS && ms - t < max_ms {
            if self.voiced_at(t - BIN_MS, thr) {
                break;
            }
            t -= BIN_MS;
        }
        ms - t
    }

    /// 从 `ms` 往后，到下一次发音开始之间的静音时长（最多看 `max_ms`）
    pub fn silence_after(&self, ms: u64, max_ms: u64) -> u64 {
        let thr = self.threshold_near(ms);
        let mut t = ms;
        while t - ms < max_ms {
            if self.voiced_at(t, thr) {
                break;
            }
            t += BIN_MS;
        }
        t - ms
    }

    /// 片段结尾：`asr_end` 之后第一个持续静音处 + 余量；不超过 `hi_limit`
    pub fn snap_end(&self, asr_end: u64, hi_limit: u64) -> u64 {
        let hi = hi_limit.min(asr_end + MAX_TAIL_SEARCH_MS).max(asr_end);
        let thr = self.threshold_near(asr_end);
        let mut t = asr_end;
        while t <= hi {
            if self.quiet_run_from(t, thr) {
                return (t + self.silence_after(t, SNAP_PAD_MS).max(BIN_MS)).min(hi).max(asr_end);
            }
            t += BIN_MS;
        }
        // 尾音直接连到下一个字：切在两字之间的能量谷底
        (self.argmin(asr_end, hi) + BIN_MS / 2).max(asr_end)
    }

    /// 片段开头：`asr_start` 之前最近的持续静音结束处 - 余量；不早于 `lo_limit`
    pub fn snap_start(&self, asr_start: u64, lo_limit: u64) -> u64 {
        let lo = lo_limit.max(asr_start.saturating_sub(MAX_HEAD_SEARCH_MS)).min(asr_start);
        let thr = self.threshold_near(asr_start + 200);
        let mut t = asr_start + 2 * BIN_MS;
        while t >= lo + QUIET_RUN_MS {
            if self.quiet_run_from(t - QUIET_RUN_MS, thr) {
                return (t - self.silence_before(t, SNAP_PAD_MS).max(BIN_MS)).max(lo).min(asr_start);
            }
            t -= BIN_MS;
        }
        self.argmin(lo, asr_start).min(asr_start)
    }
}

/// 源素材上的相邻字边界查询（按开始时间排序的全部 ASR 词，含已删除的）
pub struct WordBounds {
    words: Vec<(u64, u64)>,
}

impl WordBounds {
    pub fn new(mut words: Vec<(u64, u64)>) -> Self {
        words.sort_unstable();
        Self { words }
    }

    /// 源上紧邻 `start_ms` 之前那个字（含已删除的字）的结束时间，无容差
    pub fn prev_word_end(&self, start_ms: u64) -> Option<u64> {
        self.words
            .iter()
            .filter(|w| w.1 <= start_ms && w.0 < start_ms)
            .map(|w| w.1)
            .max()
    }

    /// 源上紧邻 `end_ms` 之后那个字（含已删除的字）的开始时间，无容差
    pub fn next_word_start(&self, end_ms: u64) -> Option<u64> {
        let idx = self.words.partition_point(|w| w.0 < end_ms);
        self.words.get(idx).map(|w| w.0)
    }

    /// 大部分落在 `ms` 之后的第一个字的开始时间：切点已经越过它的开头一点点时仍然算在外面
    fn next_outside(&self, ms: u64) -> Option<u64> {
        self.words.iter().filter(|w| (w.0 + w.1) / 2 >= ms).map(|w| w.0).min()
    }

    /// 大部分落在 `ms` 之前的最后一个字的结束时间
    fn prev_outside(&self, ms: u64) -> Option<u64> {
        self.words.iter().filter(|w| (w.0 + w.1) / 2 < ms).map(|w| w.1).max()
    }

    /// `[lo, hi)` 之间有没有字（按中点算）
    fn any_between(&self, lo: u64, hi: u64) -> bool {
        self.words.iter().any(|w| (lo..hi).contains(&((w.0 + w.1) / 2)))
    }

    /// `end_ms` 之后（含紧接着）的下一个字的开始时间（+容差），作为结尾搜索上限。
    /// 不少识别结果里相邻字首尾相连，紧接着的字也必须算，否则会越过它把删掉的字带回来
    pub fn next_start_after(&self, end_ms: u64) -> Option<u64> {
        self.next_word_start(end_ms).map(|s| s + NEIGHBOR_SLACK_MS)
    }

    /// 严格在 `start_ms` 之前结束的上一个字的结束时间（-容差），作为开头搜索下限
    pub fn prev_end_before(&self, start_ms: u64) -> Option<u64> {
        self.words
            .iter()
            .filter(|w| w.1 <= start_ms && w.0 < start_ms)
            .map(|w| w.1)
            .max()
            .map(|e| e.saturating_sub(NEIGHBOR_SLACK_MS))
    }
}

/// 吸附一个源区间 `[start_ms, end_ms)`：开头只会提前、结尾只会延后，且不越过相邻字
pub fn snap_span(env: &EnergyEnvelope, bounds: Option<&WordBounds>, start_ms: u64, end_ms: u64) -> (u64, u64) {
    let hi = bounds
        .and_then(|b| b.next_start_after(end_ms))
        .unwrap_or(end_ms + MAX_TAIL_SEARCH_MS);
    let lo = bounds
        .and_then(|b| b.prev_end_before(start_ms))
        .unwrap_or(start_ms.saturating_sub(MAX_HEAD_SEARCH_MS));
    let new_end = env.snap_end(end_ms, hi).max(end_ms);
    let new_start = env.snap_start(start_ms, lo).min(start_ms);
    (new_start, new_end)
}

/// 切点一侧所在的素材：声音包络与逐字稿里的字
#[derive(Clone, Copy)]
pub struct CutSide<'a> {
    pub env: &'a EnergyEnvelope,
    pub bounds: Option<&'a WordBounds>,
}

impl CutSide<'_> {
    /// 在 `ms` 结束时，字尾是否被截断
    pub fn tail_cut(&self, ms: u64) -> bool {
        self.env.clips_speech(ms.saturating_sub(20), ms)
    }

    /// 从 `ms` 开始时，字头是否被截断
    pub fn head_cut(&self, ms: u64) -> bool {
        self.env.clips_speech(ms, ms + 20)
    }
}

/// 把切在发音里的切点挪到静音处：前段结尾只往后、后段开头只往前，本来干净的一侧不动。
/// 参数与返回值都是源帧号；挪不到静音处的一侧保持原样。
/// 两侧来自同一素材、中间没有被删的字时，找不到静音就不切（返回首尾相接的位置）
pub fn settle_cut(a: CutSide, end_f: i64, b: CutSide, start_f: i64, same_asset: bool, fps: f64) -> (i64, i64) {
    let ms = |f: i64| (f.max(0) as f64 / fps * 1000.0).round() as u64;
    let (end_ms, start_ms) = (ms(end_f), ms(start_f));
    let forward = same_asset && start_f > end_f;
    let only_pause = forward && a.bounds.is_some_and(|w| !w.any_between(end_ms, start_ms));
    // 只省下一两帧的停顿不值得切一刀
    if only_pause && start_ms - end_ms <= 70 {
        return (start_f, start_f);
    }
    let (tail, head) = (a.tail_cut(end_ms), b.head_cut(start_ms));
    if (!tail && !head) || (same_asset && end_f == start_f) {
        return (end_f, start_f);
    }
    let (hi, lo) = if only_pause {
        (start_ms, end_ms)
    } else {
        // 不越过相邻的字，否则会把删掉的内容带回来
        let hi = a.bounds.and_then(|w| w.next_outside(end_ms)).map_or(u64::MAX, |s| s + NEIGHBOR_SLACK_MS);
        let lo = b.bounds.and_then(|w| w.prev_outside(start_ms)).map_or(0, |e| e.saturating_sub(NEIGHBOR_SLACK_MS));
        (hi.min(end_ms + MAX_TAIL_SEARCH_MS), lo.max(start_ms.saturating_sub(MAX_HEAD_SEARCH_MS)))
    };
    let new_end = if tail { (end_f + 1..).take_while(|f| ms(*f) <= hi).find(|f| !a.tail_cut(ms(*f))) } else { Some(end_f) };
    let new_start = if head { (0..start_f).rev().take_while(|f| ms(*f) >= lo).find(|f| !b.head_cut(ms(*f))) } else { Some(start_f) };
    if only_pause {
        return match (new_end, new_start) {
            (Some(e), Some(s)) if e < s => (e, s),
            _ => (start_f, start_f),
        };
    }
    let (e, s) = (new_end.unwrap_or(end_f), new_start.unwrap_or(start_f));
    if forward && e > s {
        return (end_f, start_f);
    }
    (e, s)
}

/// 帧对齐：开头向下取整、结尾向上取整，保证不会因帧网格切进发音
pub fn frames_covering(start_ms: u64, end_ms: u64, fps: f64) -> (i64, i64) {
    let start_f = ((start_ms as f64 / 1000.0) * fps).floor().max(0.0) as i64;
    let end_f = ((end_ms as f64 / 1000.0) * fps).ceil() as i64;
    (start_f, (end_f - start_f).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造包络：语音段 -15dB，静音 -60dB
    fn env_with_speech(spans: &[(u64, u64)], total_ms: u64) -> EnergyEnvelope {
        let db = (0..total_ms / BIN_MS)
            .map(|b| {
                let t = b * BIN_MS;
                if spans.iter().any(|&(s, e)| t >= s && t < e) { -15.0 } else { -60.0 }
            })
            .collect();
        EnergyEnvelope::from_db(db)
    }

    #[test]
    fn extends_early_asr_end_to_real_silence() {
        // 实际发音 1000~1300ms，ASR 说 1000~1180（偏早 120ms）
        let env = env_with_speech(&[(1000, 1300), (2000, 2400)], 4000);
        let end = env.snap_end(1180, 2000);
        assert!((1340..=1370).contains(&end), "尾音应保留到收住后再留一点，实际 {end}");
        let start = env.snap_start(2030, 1300);
        assert!((1930..=1960).contains(&start), "开头应提前到起音前，实际 {start}");
    }

    #[test]
    fn never_crosses_into_next_word_without_pause() {
        // 两个字之间没有静音，但中间有能量低谷 1240ms
        let mut db: Vec<f32> = (0..300).map(|_| -60.0).collect();
        for (b, v) in db.iter_mut().enumerate().take(150).skip(100) {
            let t = b as u64 * BIN_MS;
            *v = if (1230..1260).contains(&t) { -32.0 } else { -14.0 };
        }
        let env = EnergyEnvelope::from_db(db);
        let bounds = WordBounds::new(vec![(1000, 1180), (1250, 1500)]);
        let (_, end) = snap_span(&env, Some(&bounds), 1000, 1180);
        assert!(end <= 1250 + NEIGHBOR_SLACK_MS, "不得越过下一个字，实际 {end}");
        assert!((1230..=1260).contains(&end), "应切在能量谷底，实际 {end}");
    }

    #[test]
    fn snapping_stops_at_a_word_that_follows_without_a_gap() {
        let env = env_with_speech(&[(1000, 1700)], 4000);
        let bounds = WordBounds::new(vec![(1000, 1200), (1200, 1400), (1400, 1700)]);
        let (_, end) = snap_span(&env, Some(&bounds), 1000, 1200);
        assert!(end <= 1200 + NEIGHBOR_SLACK_MS, "实际 {end}");
    }

    #[test]
    fn spiky_room_noise_is_not_speech() {
        // 人声 -18，环境声平均 -44、每 70ms 冒一次尖
        let db: Vec<f32> = (0..600)
            .map(|b| if (100..200).contains(&b) || (300..400).contains(&b) { -18.0 } else if b % 7 == 3 { -33.0 } else { -46.0 })
            .collect();
        let env = EnergyEnvelope::from_db(db);
        assert!(!env.has_speech(2100, 2900));
        assert!(env.has_speech(1980, 2000) && env.has_speech(3000, 3020));
        assert_eq!(env.voiced_runs(500, 4500, 120), [(1000, 2000), (3000, 4000)]);
        assert_eq!(env.silence_after(2000, 2000), 1000);
        assert_eq!(env.silence_before(3000, 2000), 1000);
    }

    #[test]
    fn settling_a_cut_moves_it_to_silence_once() {
        // 发音 1000~1600、2400~3000；切点在 1400 / 2600
        let env = env_with_speech(&[(1000, 1600), (2400, 3000)], 6000);
        let words = WordBounds::new(vec![(1000, 1600), (1900, 2100), (2400, 3000)]);
        let side = CutSide { env: &env, bounds: Some(&words) };
        let (e, s) = settle_cut(side, 42, side, 78, true, 30.0);
        assert!((48..=50).contains(&e) && (70..=72).contains(&s), "{e} {s}");
        assert_eq!(settle_cut(side, e, side, s, true, 30.0), (e, s), "再修一次不应继续变化");
    }

    #[test]
    fn a_pause_without_silence_is_not_cut() {
        // 整段都有人说话，逐字稿里 1500~2400 没有字
        let env = env_with_speech(&[(1000, 4000)], 9000);
        let words = WordBounds::new(vec![(1000, 1500), (2400, 4000)]);
        let side = CutSide { env: &env, bounds: Some(&words) };
        assert_eq!(settle_cut(side, 48, side, 69, true, 30.0), (69, 69));
    }

    #[test]
    fn settling_never_brings_deleted_words_back() {
        // 三个字连读，中间的字被删掉：找不到静音就保持原样
        let env = env_with_speech(&[(1000, 1900)], 6000);
        let words = WordBounds::new(vec![(1000, 1300), (1300, 1600), (1600, 1900)]);
        let side = CutSide { env: &env, bounds: Some(&words) };
        assert_eq!(settle_cut(side, 40, side, 47, true, 30.0), (40, 47));
    }

    #[test]
    fn room_tail_and_breath_count_as_pause() {
        // 说话 -20，底噪 -60；句尾余音 200ms 从 -42 降到 -55，中间一口气 -46
        let db: Vec<f32> = (0..900)
            .map(|b| match b {
                100..300 | 420..700 => -20.0,
                300..320 => -42.0 - (b - 300) as f32 * 0.65,
                360..380 => -46.0,
                _ => -60.0,
            })
            .collect();
        let env = EnergyEnvelope::from_db(db);
        assert_eq!(env.silence_after(3000, 3000), 1200);
        assert_eq!(env.silence_before(4200, 3000), 1200);
        assert_eq!(env.find_silences(1000, 7000, 400), [(3000, 4200)]);
    }

    #[test]
    fn frame_alignment_covers_span() {
        let (s, d) = frames_covering(1010, 1290, 30.0);
        assert!(s as f64 / 30.0 <= 1.010);
        assert!((s + d) as f64 / 30.0 >= 1.290);
    }

    #[test]
    fn finds_real_long_silences_and_ignores_short_glitches() {
        // 0..1s 说话, 1..5.6s 死寂静音(在 3.0s 处混入 20ms 轻键盘声 -35dB), 5.6..7.0s 说话
        let mut db = vec![-60.0_f32; 700];
        for b in 0..100 {
            db[b] = -15.0;
        }
        for b in 560..700 {
            db[b] = -15.0;
        }
        db[300] = -35.0;
        db[301] = -35.0;
        let env = EnergyEnvelope::from_db(db);
        let silences = env.find_silences(0, 7000, 750);
        assert_eq!(silences.len(), 1, "应检出整段 4.6s 静音: {silences:?}");
        assert!((980..=1020).contains(&silences[0].0));
        assert!((5580..=5620).contains(&silences[0].1));
    }
}
