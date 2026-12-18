/**
 * 时间轴视口相关的纯函数：只渲染可见范围（虚拟化）与按片段源区间切片的波形。
 */

export interface FrameRange {
  from: number;
  to: number;
}

/** 视口可见的帧区间，左右各多渲染 overscan 个视口宽度，滚动时不露白 */
export function visibleFrameRange(
  scrollLeft: number,
  viewportWidth: number,
  pxPerFrame: number,
  overscan = 1
): FrameRange {
  const ppf = Math.max(1e-6, pxPerFrame);
  const w = Math.max(1, viewportWidth);
  return {
    from: Math.max(0, Math.floor((scrollLeft - w * overscan) / ppf)),
    to: Math.ceil((scrollLeft + w * (1 + overscan)) / ppf),
  };
}

export function rangeIntersects(start: number, end: number, range: FrameRange): boolean {
  return end > range.from && start < range.to;
}

/** 波形采样密度：每秒 25 个峰值（40ms），超长素材降低密度以控制数据量 */
export const WAVEFORM_PEAKS_PER_SEC = 25;
export const WAVEFORM_MAX_BUCKETS = 120_000;

export function waveformBucketsFor(durationSec: number | null | undefined): number {
  const d = durationSec && durationSec > 0 ? durationSec : 60;
  return Math.max(64, Math.min(WAVEFORM_MAX_BUCKETS, Math.round(d * WAVEFORM_PEAKS_PER_SEC)));
}

export interface WaveformData {
  peaks: number[];
  /** 峰值数组覆盖的素材总时长（秒） */
  durationSec: number;
}

/**
 * 取素材源区间 [srcStartSec, srcEndSec) 的波形柱，最多 maxBars 根（区间内按最大值合并）。
 * 返回的柱子均匀铺满该源区间。
 */
export function waveformBars(
  data: WaveformData,
  srcStartSec: number,
  srcEndSec: number,
  maxBars: number
): number[] {
  const n = data.peaks.length;
  if (n === 0 || data.durationSec <= 0 || srcEndSec <= srcStartSec) return [];
  const perSec = n / data.durationSec;
  const a = Math.max(0, Math.min(n, srcStartSec * perSec));
  const b = Math.max(0, Math.min(n, srcEndSec * perSec));
  if (b - a <= 0) return [];
  const span = srcEndSec - srcStartSec;
  // 源区间超出素材部分（不应出现，容错）按比例留空
  const bars = Math.max(1, Math.min(Math.round(maxBars), Math.ceil(span * perSec)));
  const out = new Array<number>(bars);
  for (let i = 0; i < bars; i += 1) {
    const lo = (srcStartSec + (span * i) / bars) * perSec;
    const hi = (srcStartSec + (span * (i + 1)) / bars) * perSec;
    const s = Math.max(0, Math.floor(lo));
    const e = Math.min(n, Math.max(s + 1, Math.ceil(hi)));
    let peak = 0;
    for (let k = s; k < e; k += 1) {
      if (data.peaks[k] > peak) peak = data.peaks[k];
    }
    out[i] = s < n ? peak : 0;
  }
  return out;
}

/** 按缩放级别选择标尺刻度间隔（秒），保证刻度之间至少约 60px */
export function rulerStepSec(pxPerSecond: number): number {
  const steps = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600];
  return steps.find((s) => s * pxPerSecond >= 60) ?? 600;
}
