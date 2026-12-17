import type { Timeline } from "./types.ts";

export type SnapPointType =
  | "timeline-start"
  | "playhead"
  | "item-start"
  | "item-end"
  | "marker-start"
  | "marker-end";

export interface SnapPoint {
  frame: number;
  type: SnapPointType;
  itemId?: string;
  markerId?: string;
}

export interface SnapResult {
  frame: number;
  guideFrame: number | null;
  snappedTo: SnapPoint | null;
}

/** 播放头与时间轴起点权重更高，等距时优先吸附 */
const SNAP_WEIGHT: Partial<Record<SnapPointType, number>> = {
  playhead: 1.5,
  "timeline-start": 1.5,
};

/** 吸附后的迟滞释放倍数，防止边界反复抖动 */
export const STICKY_RELEASE = 1.5;

function radiusFor(type: SnapPointType, thresholdFrames: number): number {
  return Math.max(0, thresholdFrames) * (SNAP_WEIGHT[type] ?? 1);
}

export function collectTimelineSnapPoints(
  tl: Timeline,
  options: { playheadFrame?: number; excludeItemIds?: Iterable<string> }
): SnapPoint[] {
  const excluded = new Set(options.excludeItemIds ?? []);
  const points: SnapPoint[] = [{ frame: 0, type: "timeline-start" }];
  if (typeof options.playheadFrame === "number" && Number.isFinite(options.playheadFrame)) {
    points.push({ frame: Math.round(options.playheadFrame), type: "playhead" });
  }
  for (const item of tl.items) {
    if (excluded.has(item.id)) continue;
    points.push({ frame: item.startFrame, type: "item-start", itemId: item.id });
    points.push({
      frame: item.startFrame + item.durationInFrames,
      type: "item-end",
      itemId: item.id,
    });
  }
  for (const marker of tl.markers) {
    points.push({ frame: marker.fromFrame, type: "marker-start", markerId: marker.id });
    if (marker.durationFrames > 0) {
      points.push({
        frame: marker.fromFrame + marker.durationFrames,
        type: "marker-end",
        markerId: marker.id,
      });
    }
  }
  return points;
}

export function findClosestSnapPoint(
  points: readonly SnapPoint[],
  targetFrame: number,
  thresholdFrames: number
): SnapPoint | null {
  let best: SnapPoint | null = null;
  let bestScore = 1;
  for (const point of points) {
    const radius = radiusFor(point.type, thresholdFrames);
    if (radius <= 0) continue;
    const score = Math.abs(point.frame - targetFrame) / radius;
    if (score <= bestScore) {
      best = point;
      bestScore = score;
    }
  }
  return best;
}

/** 拖动单个片段时，同时检测左边缘与右边缘对吸附点的吸引 */
export function snapMoveRange(
  points: readonly SnapPoint[],
  rawStartFrame: number,
  durationInFrames: number,
  thresholdFrames: number,
  lockedPoint?: SnapPoint | null
): SnapResult {
  const clampedStart = Math.max(0, Math.round(rawStartFrame));
  if (thresholdFrames <= 0) {
    return { frame: clampedStart, guideFrame: null, snappedTo: null };
  }

  // 迟滞保持：已锁定的吸附点在 STICKY_RELEASE 范围内不轻易脱离
  if (lockedPoint) {
    const releaseRadius = radiusFor(lockedPoint.type, thresholdFrames) * STICKY_RELEASE;
    const distStart = Math.abs(clampedStart - lockedPoint.frame);
    const distEnd = Math.abs(clampedStart + durationInFrames - lockedPoint.frame);
    if (distStart <= releaseRadius) {
      return {
        frame: Math.max(0, lockedPoint.frame),
        guideFrame: lockedPoint.frame,
        snappedTo: lockedPoint,
      };
    }
    if (distEnd <= releaseRadius) {
      return {
        frame: Math.max(0, lockedPoint.frame - durationInFrames),
        guideFrame: lockedPoint.frame,
        snappedTo: lockedPoint,
      };
    }
  }

  const startHit = findClosestSnapPoint(points, clampedStart, thresholdFrames);
  const endHit = findClosestSnapPoint(points, clampedStart + durationInFrames, thresholdFrames);

  if (startHit && endHit) {
    const startScore = Math.abs(startHit.frame - clampedStart) / radiusFor(startHit.type, thresholdFrames);
    const endScore =
      Math.abs(endHit.frame - (clampedStart + durationInFrames)) / radiusFor(endHit.type, thresholdFrames);
    if (startScore <= endScore) {
      return { frame: Math.max(0, startHit.frame), guideFrame: startHit.frame, snappedTo: startHit };
    }
    return {
      frame: Math.max(0, endHit.frame - durationInFrames),
      guideFrame: endHit.frame,
      snappedTo: endHit,
    };
  }
  if (startHit) {
    return { frame: Math.max(0, startHit.frame), guideFrame: startHit.frame, snappedTo: startHit };
  }
  if (endHit) {
    return {
      frame: Math.max(0, endHit.frame - durationInFrames),
      guideFrame: endHit.frame,
      snappedTo: endHit,
    };
  }
  return { frame: clampedStart, guideFrame: null, snappedTo: null };
}

/** 拖动左右修剪边缘时对单帧边界吸附 */
export function snapEdgeFrame(
  points: readonly SnapPoint[],
  rawFrame: number,
  thresholdFrames: number
): SnapResult {
  const clamped = Math.max(0, Math.round(rawFrame));
  const hit = findClosestSnapPoint(points, clamped, thresholdFrames);
  if (!hit) {
    return { frame: clamped, guideFrame: null, snappedTo: null };
  }
  return { frame: Math.max(0, hit.frame), guideFrame: hit.frame, snappedTo: hit };
}
