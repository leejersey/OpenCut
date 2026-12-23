import { rateAt, srcOffset } from "./speedCurve.ts";
import type { TimelineItem } from "./types.ts";

/**
 * 预览视频槽位调度（每条轨道固定 N 个常驻 <video>）。
 *
 * 跳剪时换到新片段如果临时才 play()，系统播放器要 0.2~0.3 秒才真正出帧，每个切点画面都会停一下。
 * 因此：当前片段占一个槽，接下来几个片段各占一个槽提前静音「预跑」（对齐到它在切点时应在的位置），
 * 到切点只切换显示。同一素材首尾相接的原地切分由当前槽直接续播，不占新槽。
 */

/** 每条轨道的视频槽数：当前 + 两个预跑（片段很短时仍有足够提前量） */
export const SLOTS_PER_TRACK = 3;
/** 只为这段时间内即将开始的片段安排预跑 */
export const LOOKAHEAD_SEC = 2.5;
/** 切点前多久开始真正播放预跑（覆盖系统播放器起播延迟并留出对齐时间） */
export const PREROLL_RUN_SEC = 1.0;

/**
 * 片段播完后，它的槽位至少保留这么久才装下一段。换素材会立刻清空该 <video> 的画面，
 * 而切换显示要等下一次屏幕合成才生效：在切点同时做这两件事，屏幕上会闪一帧黑
 */
export const RELEASE_HOLD_SEC = 0.2;

export type SlotMode = "active" | "preroll" | "idle";

export interface PlannedSlot {
  clipId: string;
  mode: SlotMode;
}

/** 同素材、同倍速、时间轴与源都首尾相接（原地切分）：当前槽直接续播即可 */
export function isContinuousCut(prev: TimelineItem, next: TimelineItem): boolean {
  if (!prev.sourceAssetId || prev.sourceAssetId !== next.sourceAssetId) return false;
  if (Math.abs(prev.playbackRate - next.playbackRate) > 0.001) return false;
  const timelineGap = next.startFrame - (prev.startFrame + prev.durationInFrames);
  if (timelineGap !== 0) return false;
  const expectedNextSrc = prev.srcInFrame + prev.durationInFrames * prev.playbackRate;
  return Math.abs(next.srcInFrame - expectedNextSrc) <= 3;
}

/**
 * 规划一条轨道的槽位。
 * @param clips 该轨道的视频片段（按开始帧排序）
 * @param prev 上一次每个槽位装的片段 ID（槽位稳定：已装好的片段留在原槽，避免重新加载 / seek）
 */
export function planTrackSlots(
  clips: TimelineItem[],
  frame: number,
  fps: number,
  prev: Array<string | null>,
  slotCount = SLOTS_PER_TRACK
): Array<PlannedSlot | null> {
  const byId = new Map(clips.map((c) => [c.id, c]));
  const active = clips.find((c) => frame >= c.startFrame && frame < c.startFrame + c.durationInFrames) ?? null;
  const horizon = frame + LOOKAHEAD_SEC * Math.max(1, fps);

  // 需要独立槽位的片段：当前片段 + 之后与前一段不连续的片段
  const wanted: Array<{ clip: TimelineItem; mode: SlotMode }> = [];
  if (active) wanted.push({ clip: active, mode: "active" });
  let last: TimelineItem | null = active;
  for (const c of clips) {
    if (wanted.length >= slotCount) break;
    if (c.startFrame < frame || c === active) continue;
    if (c.startFrame > horizon) break;
    const continuous = last !== null && isContinuousCut(last, c);
    last = c;
    if (!continuous) wanted.push({ clip: c, mode: "preroll" });
  }

  const slots: Array<PlannedSlot | null> = Array.from({ length: slotCount }, (_, i) =>
    prev[i] ? { clipId: prev[i] as string, mode: "idle" } : null
  );
  const used = new Set<number>();
  const wantedIds = new Set(wanted.map((w) => w.clip.id));

  const place = (clip: TimelineItem, mode: SlotMode, at: number) => {
    slots[at] = { clipId: clip.id, mode };
    used.add(at);
  };

  // 1) 已经装在某个槽里的片段留在原槽
  const pending: typeof wanted = [];
  for (const w of wanted) {
    const at = prev.indexOf(w.clip.id);
    if (at >= 0 && at < slotCount && !used.has(at)) place(w.clip, w.mode, at);
    else pending.push(w);
  }
  // 2) 当前片段若是上一段的原地续播：沿用装着前一段的槽（不换槽、不 seek）
  for (let k = 0; k < pending.length; k += 1) {
    const w = pending[k];
    if (w.mode !== "active") continue;
    const at = prev.findIndex((id, i) => {
      if (!id || used.has(i) || i >= slotCount) return false;
      const p = byId.get(id);
      return p !== undefined && isContinuousCut(p, w.clip);
    });
    if (at >= 0) {
      place(w.clip, w.mode, at);
      pending.splice(k, 1);
      k -= 1;
    }
  }
  // 3) 其余放进空闲槽：优先空槽，其次装着已不需要片段的槽；刚下场的槽先不动（预跑晚一点安排即可）
  const justLeft = (s: PlannedSlot) => {
    const c = byId.get(s.clipId);
    const since = c ? frame - (c.startFrame + c.durationInFrames) : -1;
    return since >= 0 && since < RELEASE_HOLD_SEC * Math.max(1, fps);
  };
  for (const w of pending) {
    let at = slots.findIndex((s, i) => !used.has(i) && s === null);
    if (at < 0) at = slots.findIndex((s, i) => !used.has(i) && s !== null && !wantedIds.has(s.clipId) && !justLeft(s));
    // 当前片段必须马上有槽
    if (at < 0 && w.mode === "active") at = slots.findIndex((s, i) => !used.has(i) && s !== null && !wantedIds.has(s.clipId));
    if (at < 0) continue;
    place(w.clip, w.mode, at);
  }
  return slots;
}

/**
 * 预跑槽此刻应处的源时间（秒）：按声音时钟推算它在切点时恰好到达入点；
 * 切点前 PREROLL_RUN_SEC 之外返回 null（保持暂停，停在起跑位置）。
 */
export function prerollTarget(
  clip: TimelineItem,
  liveFrame: number,
  fps: number,
  speed: number
): { sec: number; running: boolean; startSec: number } {
  const f = Math.max(1, fps);
  // 速度曲线：入点之前按入点处的瞬时倍速外推
  const rate = rateAt(clip, 0);
  const secToCut = (clip.startFrame - liveFrame) / f / Math.max(0.25, speed);
  const sec = (clip.srcInFrame + srcOffset(clip, liveFrame - clip.startFrame)) / f;
  const startSec = Math.max(0, clip.srcInFrame / f - PREROLL_RUN_SEC * rate * Math.max(0.25, speed));
  return { sec, running: secToCut <= PREROLL_RUN_SEC && sec >= 0, startSec };
}

/**
 * <video> 应定位到的时间：不早于第一帧画面（录屏的画面常比声音晚几十毫秒，停在它之前浏览器显示黑屏；
 * 导出用第一帧补上这一段，这里一致），也不超过末尾
 */
export function clampToPicture(sec: number, firstFrameSec: number, maxSec: number): number {
  const floor = firstFrameSec > 0 ? firstFrameSec + 0.001 : 0;
  return Math.max(0, Math.min(Math.max(sec, floor), maxSec));
}

/** 停住时，与目标差这么多以内就不重新定位（秒）；再大就可能停在相邻的另一帧上 */
export const PAUSED_SEEK_TOLERANCE_SEC = 0.004;

/**
 * 停在某一帧时 <video> 应定位到的时间：落在时间轴帧的中间，而不是帧与帧的边界上（边界上浮点误差会显示前一帧）。
 * 与导出取同一帧：导出对每个时间轴帧取时间最近的源帧。
 */
export function pausedSourceSec(srcFrames: number, fps: number): number {
  return (Math.round(Math.max(0, srcFrames)) + 0.499) / Math.max(1, fps);
}
