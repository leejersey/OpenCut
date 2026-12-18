//! 轻量说话人识别（无神经网络模型）：按 ASR 分段提取 MFCC 统计特征（均值 + 标准差），
//! 标准化后用 k-means++ 聚类；说话人数可指定，未指定时按轮廓系数在 2~6 中自动选择（都很低则判为 1 人）。
//!
//! 适用于音色差异明显的场景（男女声 / 不同麦克风 / 不同距离）；音色非常接近的两个人可能被合并。

use serde::{Deserialize, Serialize};

const SR: usize = 16_000;
const FRAME: usize = 400; // 25ms
const HOP: usize = 160; // 10ms
const NFFT: usize = 512;
const NMEL: usize = 26;
const NCEP: usize = 13;
/// 自动估计人数时，最佳轮廓系数低于该值判为单人
const SINGLE_SPEAKER_SILHOUETTE: f32 = 0.28;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerSpan {
    pub start_ms: u64,
    pub end_ms: u64,
    /// S1 / S2 …（按首次出现顺序编号）
    pub speaker: String,
}

fn fft_in_place(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = -2.0 * std::f32::consts::PI / len as f32;
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (wr, wi) = ((ang * k as f32).cos(), (ang * k as f32).sin());
                let (a, b) = (start + k, start + k + len / 2);
                let (xr, xi) = (re[b] * wr - im[b] * wi, re[b] * wi + im[b] * wr);
                re[b] = re[a] - xr;
                im[b] = im[a] - xi;
                re[a] += xr;
                im[a] += xi;
            }
        }
        len <<= 1;
    }
}

fn mel_filterbank() -> Vec<Vec<f32>> {
    let hz_to_mel = |f: f32| 2595.0 * (1.0 + f / 700.0).log10();
    let mel_to_hz = |m: f32| 700.0 * (10f32.powf(m / 2595.0) - 1.0);
    let (lo, hi) = (hz_to_mel(80.0), hz_to_mel(7600.0));
    let points: Vec<usize> = (0..NMEL + 2)
        .map(|i| {
            let hz = mel_to_hz(lo + (hi - lo) * i as f32 / (NMEL + 1) as f32);
            ((NFFT + 1) as f32 * hz / SR as f32).floor() as usize
        })
        .collect();
    (0..NMEL)
        .map(|m| {
            let (l, c, r) = (points[m], points[m + 1], points[m + 2]);
            (0..=NFFT / 2)
                .map(|k| {
                    if k >= l && k < c && c > l {
                        (k - l) as f32 / (c - l) as f32
                    } else if k >= c && k < r && r > c {
                        (r - k) as f32 / (r - c) as f32
                    } else {
                        0.0
                    }
                })
                .collect()
        })
        .collect()
}

/// 一段 16kHz 单声道 PCM 的 MFCC 帧序列（每帧 NCEP 维，含 c0 对数能量）
fn mfcc_frames(pcm: &[f32], bank: &[Vec<f32>]) -> Vec<[f32; NCEP]> {
    let window: Vec<f32> = (0..FRAME)
        .map(|i| 0.54 - 0.46 * (2.0 * std::f32::consts::PI * i as f32 / (FRAME - 1) as f32).cos())
        .collect();
    let mut out = Vec::new();
    let mut start = 0;
    while start + FRAME <= pcm.len() {
        let mut re = vec![0f32; NFFT];
        let mut im = vec![0f32; NFFT];
        for i in 0..FRAME {
            let prev = if start + i > 0 { pcm[start + i - 1] } else { 0.0 };
            re[i] = (pcm[start + i] - 0.97 * prev) * window[i];
        }
        fft_in_place(&mut re, &mut im);
        let power: Vec<f32> = (0..=NFFT / 2).map(|k| (re[k] * re[k] + im[k] * im[k]) / NFFT as f32).collect();
        let logmel: Vec<f32> = bank
            .iter()
            .map(|f| f.iter().zip(&power).map(|(w, p)| w * p).sum::<f32>().max(1e-10).ln())
            .collect();
        let mut c = [0f32; NCEP];
        for (n, cn) in c.iter_mut().enumerate() {
            *cn = logmel
                .iter()
                .enumerate()
                .map(|(m, v)| v * (std::f32::consts::PI * n as f32 * (m as f32 + 0.5) / NMEL as f32).cos())
                .sum();
        }
        out.push(c);
        start += HOP;
    }
    out
}

/// 分段特征：只取能量较高的一半帧（去掉段内停顿），c1..c12 的均值与标准差（24 维）
fn segment_feature(frames: &[[f32; NCEP]]) -> Option<Vec<f32>> {
    if frames.len() < 15 {
        return None;
    }
    let mut energies: Vec<f32> = frames.iter().map(|f| f[0]).collect();
    energies.sort_by(|a, b| a.total_cmp(b));
    let median = energies[energies.len() / 2];
    let voiced: Vec<&[f32; NCEP]> = frames.iter().filter(|f| f[0] >= median).collect();
    let n = voiced.len().max(1) as f32;
    let mut feat = Vec::with_capacity(24);
    for d in 1..NCEP {
        let mean = voiced.iter().map(|f| f[d]).sum::<f32>() / n;
        let var = voiced.iter().map(|f| (f[d] - mean).powi(2)).sum::<f32>() / n;
        feat.push(mean);
        feat.push(var.sqrt());
    }
    Some(feat)
}

fn dist2(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| (x - y).powi(2)).sum()
}

/// 确定性 k-means++（固定种子 + 多次重启取误差最小）
fn kmeans(points: &[Vec<f32>], k: usize) -> Vec<usize> {
    let mut best: (f32, Vec<usize>) = (f32::MAX, vec![0; points.len()]);
    let mut seed: u64 = 0x9E3779B97F4A7C15;
    let mut rand = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % 1_000_000) as f32 / 1_000_000.0
    };
    for _restart in 0..8 {
        let mut centers: Vec<Vec<f32>> = vec![points[(rand() * points.len() as f32) as usize % points.len()].clone()];
        while centers.len() < k {
            let d: Vec<f32> = points
                .iter()
                .map(|p| centers.iter().map(|c| dist2(p, c)).fold(f32::MAX, f32::min))
                .collect();
            let total: f32 = d.iter().sum();
            let mut target = rand() * total;
            let mut idx = 0;
            for (i, v) in d.iter().enumerate() {
                target -= v;
                if target <= 0.0 {
                    idx = i;
                    break;
                }
            }
            centers.push(points[idx].clone());
        }
        let mut labels = vec![0usize; points.len()];
        for _ in 0..50 {
            let mut changed = false;
            for (i, p) in points.iter().enumerate() {
                let l = (0..k)
                    .min_by(|&a, &b| dist2(p, &centers[a]).total_cmp(&dist2(p, &centers[b])))
                    .unwrap_or(0);
                if l != labels[i] {
                    labels[i] = l;
                    changed = true;
                }
            }
            for (c, center) in centers.iter_mut().enumerate() {
                let members: Vec<&Vec<f32>> = points.iter().zip(&labels).filter(|(_, l)| **l == c).map(|(p, _)| p).collect();
                if members.is_empty() {
                    continue;
                }
                for d in 0..center.len() {
                    center[d] = members.iter().map(|m| m[d]).sum::<f32>() / members.len() as f32;
                }
            }
            if !changed {
                break;
            }
        }
        let sse: f32 = points.iter().zip(&labels).map(|(p, &l)| dist2(p, &centers[l])).sum();
        if sse < best.0 {
            best = (sse, labels);
        }
    }
    best.1
}

/// 平均轮廓系数（越接近 1 聚类越清晰）
fn silhouette(points: &[Vec<f32>], labels: &[usize], k: usize) -> f32 {
    let n = points.len();
    if k < 2 || n <= k {
        return -1.0;
    }
    let mut total = 0.0;
    for i in 0..n {
        let mut sums = vec![0f32; k];
        let mut counts = vec![0usize; k];
        for j in 0..n {
            if i != j {
                sums[labels[j]] += dist2(&points[i], &points[j]).sqrt();
                counts[labels[j]] += 1;
            }
        }
        let own = labels[i];
        if counts[own] == 0 {
            continue;
        }
        let a = sums[own] / counts[own] as f32;
        let b = (0..k)
            .filter(|&c| c != own && counts[c] > 0)
            .map(|c| sums[c] / counts[c] as f32)
            .fold(f32::MAX, f32::min);
        if b < f32::MAX {
            total += (b - a) / a.max(b).max(1e-6);
        }
    }
    total / n as f32
}

/// 对一组分段做说话人识别。`pcm` 为 16kHz 单声道；`num_speakers` 为 None 时自动估计。
pub fn diarize_segments(pcm: &[f32], segments: &[(u64, u64)], num_speakers: Option<usize>) -> Vec<SpeakerSpan> {
    let bank = mel_filterbank();
    let feats: Vec<Option<Vec<f32>>> = segments
        .iter()
        .map(|&(s, e)| {
            let a = ((s as usize) * SR / 1000).min(pcm.len());
            let b = ((e as usize) * SR / 1000).min(pcm.len());
            segment_feature(&mfcc_frames(&pcm[a..b], &bank))
        })
        .collect();
    let valid: Vec<usize> = (0..segments.len()).filter(|&i| feats[i].is_some()).collect();
    let mut labels = vec![usize::MAX; segments.len()];

    if valid.len() >= 2 {
        // 逐维 z-score 标准化
        let dims = feats[valid[0]].as_ref().map(|f| f.len()).unwrap_or(0);
        let mut points: Vec<Vec<f32>> = valid.iter().map(|&i| feats[i].clone().unwrap_or_default()).collect();
        for d in 0..dims {
            let mean = points.iter().map(|p| p[d]).sum::<f32>() / points.len() as f32;
            let sd = (points.iter().map(|p| (p[d] - mean).powi(2)).sum::<f32>() / points.len() as f32).sqrt().max(1e-6);
            for p in &mut points {
                p[d] = (p[d] - mean) / sd;
            }
        }
        let max_k = 6.min(points.len() - 1).max(1);
        let assigned = match num_speakers {
            Some(k) => kmeans(&points, k.clamp(1, points.len())),
            None => {
                let mut best: (f32, usize, Vec<usize>) = (f32::MIN, 1, vec![0; points.len()]);
                for k in 2..=max_k {
                    let l = kmeans(&points, k);
                    let s = silhouette(&points, &l, k);
                    if s > best.0 {
                        best = (s, k, l);
                    }
                }
                // 轮廓系数不够高：没有清晰的多人结构，判为 1 人。
                // 实测（合成语音）单人 0.20~0.25，男女声 0.38，三人 0.32；门限取两者之间。
                // 真人录音单人的句间音色差异更大，已知人数时应显式传入 num_speakers。
                if best.0 < SINGLE_SPEAKER_SILHOUETTE {
                    vec![0; points.len()]
                } else {
                    best.2
                }
            }
        };
        for (vi, &i) in valid.iter().enumerate() {
            labels[i] = assigned[vi];
        }
    } else {
        for &i in &valid {
            labels[i] = 0;
        }
    }
    // 过短无法提取特征的分段沿用前一段（或后一段）的说话人
    for i in 0..labels.len() {
        if labels[i] == usize::MAX {
            labels[i] = (0..i).rev().map(|j| labels[j]).find(|&l| l != usize::MAX).unwrap_or(usize::MAX);
        }
    }
    for i in (0..labels.len()).rev() {
        if labels[i] == usize::MAX {
            labels[i] = labels.get(i + 1).copied().unwrap_or(0);
        }
    }
    // 按首次出现顺序重新编号 S1、S2…
    let mut order: Vec<usize> = Vec::new();
    for &l in &labels {
        if !order.contains(&l) {
            order.push(l);
        }
    }
    segments
        .iter()
        .zip(&labels)
        .map(|(&(s, e), l)| SpeakerSpan {
            start_ms: s,
            end_ms: e,
            speaker: format!("S{}", order.iter().position(|o| o == l).unwrap_or(0) + 1),
        })
        .collect()
}

/// 统计各说话人的分段数与时长
pub fn speaker_stats(spans: &[SpeakerSpan]) -> Vec<(String, usize, f64)> {
    let mut stats: Vec<(String, usize, f64)> = Vec::new();
    for s in spans {
        let dur = s.end_ms.saturating_sub(s.start_ms) as f64 / 1000.0;
        match stats.iter_mut().find(|(sp, _, _)| *sp == s.speaker) {
            Some(e) => {
                e.1 += 1;
                e.2 += dur;
            }
            None => stats.push((s.speaker.clone(), 1, dur)),
        }
    }
    stats
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::process::Command;

    const LINES: &[&str] = &[
        "大家好，欢迎来到今天的节目。",
        "谢谢邀请，很高兴来这里聊聊。",
        "我们先说说你最近在做的项目吧。",
        "最近主要在做视频剪辑相关的工具。",
        "这个方向现在竞争激烈吗？",
        "挺激烈的，但用户的需求变化也很快。",
        "那你觉得最大的机会在哪里？",
        "我觉得是把繁琐的粗剪工作自动化。",
        "听起来很有意思，能举个例子吗？",
        "比如自动删掉口误和长时间的停顿。",
        "最后给观众一句建议吧。",
        "多动手尝试，比看十篇教程都有用。",
    ];

    /// 用 say 合成多人对话（每句之间 0.6s 静音），返回 16kHz PCM 与带真实说话人的分段
    fn synth_dialog(voices: &[&str], n: usize) -> (Vec<f32>, Vec<(u64, u64)>, Vec<usize>) {
        let dir = std::env::temp_dir().join(format!("opencut_diar_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut pcm: Vec<f32> = Vec::new();
        let mut segs = Vec::new();
        let mut truth = Vec::new();
        for i in 0..n {
            let who = i % voices.len();
            let aiff = dir.join(format!("{i}.aiff"));
            let ok = Command::new("say").args(["-v", voices[who], "-o"]).arg(&aiff).arg(LINES[i % LINES.len()]).status().unwrap();
            assert!(ok.success());
            let clip = crate::diarize::tests::decode16k(&aiff);
            let start = pcm.len() as u64 * 1000 / SR as u64;
            pcm.extend_from_slice(&clip);
            let end = pcm.len() as u64 * 1000 / SR as u64;
            segs.push((start, end));
            truth.push(who);
            pcm.extend(std::iter::repeat_n(0.0, SR * 6 / 10));
        }
        let _ = std::fs::remove_dir_all(&dir);
        (pcm, segs, truth)
    }

    pub fn decode16k(path: &std::path::Path) -> Vec<f32> {
        let out = Command::new(opencut_media_io::resolve_ffmpeg_bin())
            .args(["-v", "error", "-i"])
            .arg(path)
            .args(["-ac", "1", "-ar", "16000", "-f", "f32le", "pipe:1"])
            .output()
            .unwrap();
        out.stdout.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
    }

    /// 与编号无关的准确率：枚举标签排列取最优
    fn accuracy(spans: &[SpeakerSpan], truth: &[usize], k: usize) -> f32 {
        let pred: Vec<usize> = spans.iter().map(|s| s.speaker[1..].parse::<usize>().unwrap() - 1).collect();
        let mut perm: Vec<usize> = (0..k.max(pred.iter().max().unwrap() + 1)).collect();
        let mut best = 0usize;
        fn permute(p: &mut Vec<usize>, i: usize, f: &mut dyn FnMut(&[usize])) {
            if i == p.len() {
                f(p);
                return;
            }
            for j in i..p.len() {
                p.swap(i, j);
                permute(p, i + 1, f);
                p.swap(i, j);
            }
        }
        permute(&mut perm, 0, &mut |p| {
            let hits = pred.iter().zip(truth).filter(|(a, b)| p.get(**a) == Some(*b)).count();
            best = best.max(hits);
        });
        best as f32 / truth.len() as f32
    }

    #[test]
    fn separates_distinct_voices_and_keeps_single_speaker_as_one() {
        // 男声 + 女声，自动估计人数
        let (pcm, segs, truth) = synth_dialog(&["Eddy (中文（中国大陆）)", "Flo (中文（中国大陆）)"], 12);
        let spans = diarize_segments(&pcm, &segs, None);
        let k = speaker_stats(&spans).len();
        let acc = accuracy(&spans, &truth, 2);
        eprintln!("DIAR 2-voice auto: k={k} acc={acc:.2}");
        assert_eq!(k, 2, "应自动识别为 2 人");
        assert!(acc >= 0.9, "男女声准确率 {acc}");

        // 三人，指定人数
        let (pcm, segs, truth) = synth_dialog(&["Eddy (中文（中国大陆）)", "Flo (中文（中国大陆）)", "Grandpa (中文（中国大陆）)"], 12);
        let spans = diarize_segments(&pcm, &segs, Some(3));
        let acc = accuracy(&spans, &truth, 3);
        eprintln!("DIAR 3-voice k=3: acc={acc:.2}");
        assert!(acc >= 0.8, "三人准确率 {acc}");

        // 单人：不应被硬拆成多人
        let (pcm, segs, _) = synth_dialog(&["Eddy (中文（中国大陆）)"], 10);
        let spans = diarize_segments(&pcm, &segs, None);
        eprintln!("DIAR 1-voice auto: k={}", speaker_stats(&spans).len());
        assert_eq!(speaker_stats(&spans).len(), 1, "单人口播应判为 1 人");

        // 困难样例：两个男声（只报告，不作硬性要求）
        let (pcm, segs, truth) = synth_dialog(&["Eddy (中文（中国大陆）)", "Reed (中文（中国大陆）)"], 12);
        let spans = diarize_segments(&pcm, &segs, Some(2));
        eprintln!("DIAR 2 male voices k=2: acc={:.2}", accuracy(&spans, &truth, 2));
    }
}
