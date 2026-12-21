import { evalProp } from "./keyframes.ts";
import type { TimelineItem, TransformKeyframe } from "./types.ts";

/**
 * 变速曲线（镜像 Rust `opencut_core::SpeedMap`）：速度关键帧（prop = "speed"）× 基础倍速 = 瞬时倍速；
 * 片段内第 t 帧对应的源帧偏移 = 对瞬时倍速积分（按帧梯形累加，帧内线性插值）。
 */

export const SPEED_MIN = 0.1;
export const SPEED_MAX = 10;

const cache = new WeakMap<TimelineItem, Float64Array | null>();

function speedKeys(item: TimelineItem): TransformKeyframe[] {
  return (item.transform.keyframes ?? []).filter((k) => k.prop === "speed");
}

export function hasSpeedCurve(item: TimelineItem): boolean {
  return speedKeys(item).length > 0;
}

function cumulative(item: TimelineItem): Float64Array | null {
  if (cache.has(item)) return cache.get(item) ?? null;
  const keys = speedKeys(item);
  if (keys.length === 0) {
    cache.set(item, null);
    return null;
  }
  const base = Math.max(0.05, item.playbackRate);
  const n = Math.max(1, item.durationInFrames);
  const speed = (f: number) => Math.min(SPEED_MAX, Math.max(SPEED_MIN, evalProp(keys, "speed", f) ?? 1));
  const c = new Float64Array(n + 2);
  let acc = 0;
  for (let i = 0; i <= n; i += 1) {
    acc += (speed(i) + speed(i + 1)) * 0.5 * base;
    c[i + 1] = acc;
  }
  cache.set(item, c);
  return c;
}

/** 片段内第 local 帧（可为小数）对应的源帧偏移 */
export function srcOffset(item: TimelineItem, local: number): number {
  const c = cumulative(item);
  if (!c) return local * Math.max(0.05, item.playbackRate);
  if (local <= 0) return local * (c[1] - c[0]);
  const last = c.length - 1;
  if (local >= last) return c[last] + (local - last) * (c[last] - c[last - 1]);
  const i = Math.floor(local);
  return c[i] + (local - i) * (c[i + 1] - c[i]);
}

/** 片段内第 local 帧的瞬时倍速（源帧 / 时间轴帧） */
export function rateAt(item: TimelineItem, local: number): number {
  const c = cumulative(item);
  if (!c) return Math.max(0.05, item.playbackRate);
  const i = Math.min(c.length - 2, Math.max(0, Math.floor(local)));
  return c[i + 1] - c[i];
}

/** 片段覆盖的源长度（源帧） */
export function srcLength(item: TimelineItem): number {
  return srcOffset(item, item.durationInFrames);
}

/** 曲线预设（界面显示用；套用 / 清除由剪辑引擎 opencut-core::clip_ops 执行，预设数据两边一致）：
 *  归一化时间 u（0~1）上的速度点（相对基础倍速），点之间缓入缓出 */
export const SPEED_CURVES: Array<{ id: string; label: string; points: Array<[number, number]> }> = [
  { id: "montage", label: "蒙太奇", points: [[0, 1.8], [0.3, 0.6], [0.7, 0.6], [1, 1.8]] },
  { id: "hero", label: "英雄时刻", points: [[0, 1.6], [0.4, 0.25], [0.6, 0.25], [1, 1.6]] },
  { id: "bullet", label: "子弹时间", points: [[0, 1.2], [0.35, 0.15], [0.65, 0.15], [1, 1.2]] },
  { id: "jump", label: "跳接", points: [[0, 1], [0.45, 4], [0.55, 4], [1, 1]] },
  { id: "flash-in", label: "闪进", points: [[0, 3], [0.4, 1], [1, 1]] },
  { id: "flash-out", label: "闪出", points: [[0, 1], [0.6, 1], [1, 3]] },
  { id: "ease-in", label: "先缓后急", points: [[0, 0.5], [1, 2.5]] },
  { id: "ease-out", label: "先急后缓", points: [[0, 2.5], [1, 0.5]] },
];
