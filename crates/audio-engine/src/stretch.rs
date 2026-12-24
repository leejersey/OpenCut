//! 变速不变调（WSOLA）：倍速播放时保持原音调，避免 2 倍速声音变尖、0.5 倍速变粗。
//!
//! 输出按固定步长 `HOP` 切成 50% 重叠的汉宁窗片段，第 k 片取源上 `src_in + k·HOP·rate + δk` 处的声音；
//! δk 在 ±`SEARCH` 内搜索，使本片开头与上一片的自然延续最相似（波形对齐，避免相位抵消的「机器人声」）。
//!
//! 确定性：每 `BLOCK` 片为一组，组内逐片链式对齐、组首对齐到理想位置的延续。任一片段的 δ 只取决于所在组，
//! 因此预览按窗口分块混音与导出整段混音结果一致。

use crate::DecodedAudioSource;
use std::collections::HashMap;

/// 输出步长（48kHz 下 20ms）
const HOP: usize = 960;
/// 对齐搜索范围（±10ms）
const SEARCH: i64 = 480;
/// 每组片段数（约 0.5 秒）
const BLOCK: i64 = 25;
/// 相关计算的降采样步长
const CORR_STEP: usize = 4;

/// 片段内第 j 个采样（0..2·HOP）的汉宁窗权重：相邻片段 50% 重叠时权重和恒为 1
fn window(j: f64) -> f32 {
    (0.5 - 0.5 * (std::f64::consts::PI * j / HOP as f64).cos()) as f32
}

pub struct Stretcher<'a> {
    source: &'a DecodedAudioSource,
    /// 片段起点（逻辑源采样）
    src_in: f64,
    /// 输出采样（相对片段开头）→ 源采样偏移：匀速时为线性，速度曲线时为积分映射
    map: Box<dyn Fn(f64) -> f64 + 'a>,
    /// 源采样率 / 输出采样率
    sr_ratio: f64,
    deltas: HashMap<i64, Vec<f64>>,
}

impl<'a> Stretcher<'a> {
    pub fn new(source: &'a DecodedAudioSource, src_in: f64, rate_ratio: f64, sr_ratio: f64) -> Self {
        Self::with_map(source, src_in, Box::new(move |n| n * rate_ratio), sr_ratio)
    }

    /// 任意单调映射（速度曲线）：每片的理想源位置按映射取，片内仍按原速读取（保持音调）
    pub fn with_map(source: &'a DecodedAudioSource, src_in: f64, map: Box<dyn Fn(f64) -> f64 + 'a>, sr_ratio: f64) -> Self {
        Self { source, src_in, map, sr_ratio, deltas: HashMap::new() }
    }

    /// 第 k 片的理想源起点：片段正中（权重最大处）对准应有位置。
    /// 若用片段开头对准，慢放时声音会整体偏早、快放时偏晚（0.5 倍速平均 20 毫秒）
    fn ideal(&self, k: i64) -> f64 {
        self.src_in + (self.map)((k + 1) as f64 * HOP as f64) - HOP as f64 * self.sr_ratio
    }

    fn mono_run(&self, start: f64, len: usize) -> Vec<f32> {
        (0..len)
            .step_by(CORR_STEP)
            .map(|i| {
                let (l, r) = self.source.sample_stereo(start + i as f64 * self.sr_ratio);
                (l + r) * 0.5
            })
            .collect()
    }

    /// 在 [ideal-SEARCH, ideal+SEARCH] 内找与参考波形最相似的起点偏移
    fn best_delta(&self, ideal: f64, reference_start: f64) -> f64 {
        let reference = self.mono_run(reference_start, HOP);
        let ref_energy: f32 = reference.iter().map(|v| v * v).sum();
        if ref_energy < 1e-7 {
            return 0.0; // 静音段：不必对齐
        }
        let span = HOP + 2 * SEARCH as usize;
        let candidates = self.mono_run(ideal - SEARCH as f64 * self.sr_ratio, span);
        let n = reference.len();
        let mut best = (f32::MIN, 0_i64);
        let mut offset = 0;
        while offset + n <= candidates.len() {
            let seg = &candidates[offset..offset + n];
            let dot: f32 = seg.iter().zip(&reference).map(|(a, b)| a * b).sum();
            let energy: f32 = seg.iter().map(|v| v * v).sum::<f32>().max(1e-9);
            let score = dot / energy.sqrt();
            if score > best.0 {
                best = (score, offset as i64);
            }
            offset += 1;
        }
        (best.1 * CORR_STEP as i64 - SEARCH) as f64 * self.sr_ratio
    }

    /// 第 k 片的源起点偏移（组内链式计算并缓存）
    fn delta(&mut self, k: i64) -> f64 {
        let block = k.div_euclid(BLOCK);
        if !self.deltas.contains_key(&block) {
            let first = block * BLOCK;
            let mut ds: Vec<f64> = Vec::with_capacity(BLOCK as usize);
            for i in 0..BLOCK {
                let kk = first + i;
                let ideal = self.ideal(kk);
                // 上一片的实际位置（组首用理想位置）向后推进一个步长，就是本片应接上的声音
                let prev_start = if i == 0 { self.ideal(kk - 1) } else { self.ideal(kk - 1) + ds[(i - 1) as usize] };
                let reference = prev_start + HOP as f64 * self.sr_ratio;
                ds.push(self.best_delta(ideal, reference));
            }
            self.deltas.insert(block, ds);
        }
        self.deltas[&block][k.rem_euclid(BLOCK) as usize]
    }

    /// 片段内第 `local_out` 个输出采样（相对片段开头，可为负 / 小数）
    pub fn sample(&mut self, local_out: f64) -> (f32, f32) {
        let k1 = (local_out / HOP as f64).floor() as i64;
        let mut l = 0.0;
        let mut r = 0.0;
        for k in [k1 - 1, k1] {
            let j = local_out - (k as f64) * HOP as f64;
            if !(0.0..2.0 * HOP as f64).contains(&j) {
                continue;
            }
            let w = window(j);
            let start = self.ideal(k) + self.delta(k);
            let (sl, sr) = self.source.sample_stereo(start + j * self.sr_ratio);
            l += sl * w;
            r += sr * w;
        }
        (l, r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f64, secs: f64) -> DecodedAudioSource {
        let n = (48_000.0 * secs) as usize;
        let mut pcm = Vec::with_capacity(n * 2);
        for i in 0..n {
            let v = (2.0 * std::f64::consts::PI * freq * i as f64 / 48_000.0).sin() as f32 * 0.5;
            pcm.push(v);
            pcm.push(v);
        }
        DecodedAudioSource {
            sample_rate: 48_000,
            channels: 2,
            interleaved: pcm,
            kept_segments: None,
            src_offset_frames: 0,
            extra_spans: Vec::new(),
        }
    }

    /// 过零次数估计频率
    fn estimate_freq(samples: &[f32]) -> f64 {
        let crossings = samples.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        crossings as f64 / (samples.len() as f64 / 48_000.0)
    }

    #[test]
    fn double_speed_keeps_pitch_and_level() {
        let src = tone(220.0, 4.0);
        let mut st = Stretcher::new(&src, 0.0, 2.0, 1.0);
        let out: Vec<f32> = (0..48_000).map(|n| st.sample(n as f64).0).collect();
        let f = estimate_freq(&out[2000..46_000]);
        assert!((f - 220.0).abs() < 8.0, "2 倍速仍是 220Hz（直接重采样会变成 440Hz）: {f}");
        let rms = (out[2000..46_000].iter().map(|v| v * v).sum::<f32>() / 44_000.0).sqrt();
        assert!((rms - 0.5 / 2f32.sqrt()).abs() < 0.04, "音量不因叠加忽大忽小: {rms}");
        // 半速同样保持音调
        let mut slow = Stretcher::new(&src, 0.0, 0.5, 1.0);
        let out: Vec<f32> = (0..48_000).map(|n| slow.sample(n as f64).0).collect();
        assert!((estimate_freq(&out[2000..46_000]) - 220.0).abs() < 8.0);
    }

    /// 变速后每个声音仍在应有的时刻响起，不整体偏早或偏晚
    #[test]
    fn sounds_stay_where_the_speed_puts_them() {
        let mut src = tone(1000.0, 12.0);
        for (i, v) in src.interleaved.iter_mut().enumerate() {
            let at = (i / 2) % 48_000;
            if i / 2 < 48_000 || at >= 2_880 {
                *v = 0.0;
            }
        }
        for rate in [0.5, 0.75, 1.5, 2.0] {
            let mut st = Stretcher::new(&src, 0.0, rate, 1.0);
            let mut offs = Vec::new();
            for s in 1..11 {
                // 声音能量的重心，与「滴」正中应在的时刻比
                let want = (s as f64 + 0.03) * 48_000.0 / rate;
                let (mut sum, mut weight) = (0.0, 0.0);
                for n in (want as i64 - 7_200)..(want as i64 + 7_200) {
                    let e = (st.sample(n as f64).0 as f64).powi(2);
                    sum += e * n as f64;
                    weight += e;
                }
                offs.push((sum / weight - want) / 48.0);
            }
            let mean = offs.iter().sum::<f64>() / offs.len() as f64;
            assert!(mean.abs() < 6.0, "{rate} 倍速平均偏 {mean:.1} 毫秒: {offs:.0?}");
        }
    }

    #[test]
    fn result_does_not_depend_on_window_boundaries() {
        let src = tone(180.0, 6.0);
        // 整段一次算完 vs 从中间某处单独开始算：同一输出位置结果相同（预览分块 = 导出）
        let mut whole = Stretcher::new(&src, 1000.0, 1.5, 1.0);
        let full: Vec<f32> = (0..96_000).map(|n| whole.sample(n as f64).0).collect();
        let mut part = Stretcher::new(&src, 1000.0, 1.5, 1.0);
        for n in 61_234..62_234 {
            assert!((part.sample(n as f64).0 - full[n]).abs() < 1e-6);
        }
    }
}
