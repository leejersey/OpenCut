import { engineMagnetize } from "./engine.ts";
import type { Timeline, TimelineItem } from "./types.ts";

/**
 * 主轨磁吸（对齐剪映「主轨磁吸」）：
 * - 主轨 = 最底层的视频轨；主轨上任何编辑之后，主轨片段从 0 开始首尾相接重排；
 * - 其他轨道（B-Roll / 字幕 / 音乐 / 音效）与标记跟随主轨「内容」移动：
 *   比较编辑前后主轨每段源内容所在的位置，得到旧帧 → 新帧映射（与 Rust `ripple.rs` 规则一致）；
 * - 本次编辑直接改动过的片段（用户拖动 / 修剪的那个）不再被联动改位置；锁定轨道不动。
 */

/** 主轨：轨道顺序中最底层的视频轨 */
export function mainTrackId(tl: Timeline): string | null {
  for (let i = tl.trackOrder.length - 1; i >= 0; i -= 1) {
    const id = tl.trackOrder[i];
    if (tl.tracks[id]?.kind === "video") return id;
  }
  return null;
}

/** 对一次编辑的前后时间轴应用主轨磁吸；主轨未变化时原样返回 next（force：开启磁吸时立即收拢已有空隙）。
 *  规则由剪辑引擎（Rust opencut-core::magnetic，与 AI 工具同一份实现）执行；这里只做不需要引擎的快速判断。 */
export function magnetize(prev: Timeline, next: Timeline, force = false): Timeline {
  if (next.magnetic === false) return next;
  const main = mainTrackId(next);
  if (!main || next.tracks[main]?.locked) return next;
  const isMain = (i: TimelineItem) => i.trackId === main && i.kind !== "audio" && i.kind !== "text";
  const oldMain = prev.items.filter(isMain);
  const newMain = next.items.filter(isMain);
  const sameMain = oldMain.length === newMain.length && oldMain.every((o, idx) => o === newMain[idx]);
  if (sameMain && !force) return next;
  return engineMagnetize(prev, next, force);
}
