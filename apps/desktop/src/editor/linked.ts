import { shiftTransform } from "./keyframes.ts";
import { rateAt, srcLength, srcOffset } from "./speedCurve.ts";
import { defaultClipFilters, defaultClipTransform, type MediaAsset, type Timeline, type TimelineItem, type TrackFlags } from "./types.ts";

/**
 * 关联片段（视频 + 分离出的音频）：
 * - 同 linkGroup 的片段一起移动 / 分割 / 删除视频时连同音频删除；
 * - 修剪时边缘对齐的同组片段一起修剪（按住 ⌥ 只修剪当前片段，用于手动做 J/L 剪辑）；
 * - J/L 剪辑：只滚动两段视频之间的切点，音频切点保持不动。
 */

export function partnersOf(tl: Timeline, item: TimelineItem): TimelineItem[] {
  if (!item.linkGroup) return [];
  return tl.items.filter((i) => i.id !== item.id && i.linkGroup === item.linkGroup);
}

const isLocked = (tl: Timeline, item: TimelineItem) => Boolean(tl.tracks[item.trackId]?.locked);

/** 移动：同组片段按相同位移跟随（各自留在原轨道）；整体位移受最左片段不能小于 0 的限制 */
export function expandLinkedMoves(
  tl: Timeline,
  moves: Array<{ itemId: string; startFrame: number; trackId?: string }>
): Array<{ itemId: string; startFrame: number; trackId?: string }> {
  const byId = new Map(tl.items.map((i) => [i.id, i]));
  const out = moves.slice();
  const included = new Set(moves.map((m) => m.itemId));
  for (const mv of moves) {
    const item = byId.get(mv.itemId);
    if (!item) continue;
    const partners = partnersOf(tl, item).filter((p) => !included.has(p.id) && !isLocked(tl, p));
    if (partners.length === 0) continue;
    let delta = Math.round(mv.startFrame) - item.startFrame;
    delta = Math.max(delta, -Math.min(...partners.map((p) => p.startFrame)));
    if (delta !== Math.round(mv.startFrame) - item.startFrame) {
      const idx = out.findIndex((m) => m.itemId === mv.itemId);
      out[idx] = { ...mv, startFrame: item.startFrame + delta };
    }
    for (const p of partners) {
      out.push({ itemId: p.id, startFrame: p.startFrame + delta });
      included.add(p.id);
    }
  }
  return out;
}

/** 删除：删除视频时连同其分离出的音频；只删音频时保留视频（视频仍静音，可「恢复原声」） */
export function expandLinkedRemoval(tl: Timeline, itemIds: string[]): string[] {
  const set = new Set(itemIds);
  for (const item of tl.items) {
    if (!set.has(item.id) || item.kind !== "video") continue;
    for (const p of partnersOf(tl, item)) set.add(p.id);
  }
  return Array.from(set);
}

/** 分割后的右半段重新分组：同一组被分割出的右半段组成新组（以第一段右半段 ID 命名） */
export function regroupRightHalves(
  items: TimelineItem[],
  rightIdOf: Map<string, string>,
  leftGroupOf: Map<string, string | null | undefined>
): TimelineItem[] {
  const newGroupFor = new Map<string, string>();
  for (const [leftId, rightId] of rightIdOf) {
    const g = leftGroupOf.get(leftId);
    if (g && !newGroupFor.has(g)) newGroupFor.set(g, `lnk_${rightId}`);
  }
  if (newGroupFor.size === 0) return items;
  const rightToLeft = new Map(Array.from(rightIdOf, ([l, r]) => [r, l]));
  return items.map((i) => {
    const leftId = rightToLeft.get(i.id);
    if (!leftId) return i;
    const g = leftGroupOf.get(leftId);
    return g && newGroupFor.has(g) ? { ...i, linkGroup: newGroupFor.get(g)! } : i;
  });
}

/** 新音频轨 ID（A1、A2…中第一个未被占用的） */
function nextAudioTrackId(tl: Timeline): string {
  let n = 1;
  while (tl.tracks[`A${n}`]) n += 1;
  return `A${n}`;
}

/** 找一条在 [start, end) 区间空闲的未锁音频轨；没有则新建 */
function audioTrackFor(tl: Timeline, start: number, end: number, ignore: Set<string>): { tl: Timeline; trackId: string } {
  for (const id of tl.trackOrder) {
    const t = tl.tracks[id];
    if (!t || t.kind !== "audio" || t.locked) continue;
    const busy = tl.items.some(
      (i) => i.trackId === id && !ignore.has(i.id) && i.startFrame < end && i.startFrame + i.durationInFrames > start
    );
    if (!busy) return { tl, trackId: id };
  }
  const id = nextAudioTrackId(tl);
  const flags: TrackFlags = { kind: "audio", hidden: false, muted: false, locked: false, collapsed: false };
  return {
    tl: { ...tl, trackOrder: [...tl.trackOrder, id], tracks: { ...tl.tracks, [id]: flags } },
    trackId: id,
  };
}

/** 分离音频：视频原声复制到音频轨上的一条对齐的音频片段，二者关联；视频自身静音 */
export function detachAudio(tl: Timeline, itemIds: string[]): Timeline {
  const ids = new Set(itemIds);
  let next = tl;
  const created: string[] = [];
  for (const v of tl.items) {
    if (!ids.has(v.id) || v.kind !== "video" || !v.sourceAssetId || v.audioDetached || isLocked(tl, v)) continue;
    const group = v.linkGroup ?? `lnk_${v.id}`;
    const placed = audioTrackFor(next, v.startFrame, v.startFrame + v.durationInFrames, new Set());
    next = placed.tl;
    let audioId = `${v.id}_a`;
    while (next.items.some((i) => i.id === audioId)) audioId += "_";
    const audio: TimelineItem = {
      ...v,
      id: audioId,
      kind: "audio",
      trackId: placed.trackId,
      transform: defaultClipTransform(),
      filters: defaultClipFilters(),
      linkGroup: group,
      audioDetached: false,
      label: `音频 · ${v.label ?? "视频原声"}`,
    };
    next = {
      ...next,
      items: [...next.items.map((i) => (i.id === v.id ? { ...i, audioDetached: true, linkGroup: group } : i)), audio],
    };
    created.push(audioId);
  }
  return created.length ? next : tl;
}

/** 恢复原声：删除视频关联的音频片段，视频重新出声 */
export function reattachAudio(tl: Timeline, itemIds: string[]): Timeline {
  const ids = new Set(itemIds);
  const videos = tl.items.filter((i) => ids.has(i.id) && i.kind === "video" && i.audioDetached && !isLocked(tl, i));
  if (videos.length === 0) return tl;
  const drop = new Set<string>();
  for (const v of videos) {
    for (const p of partnersOf(tl, v)) {
      if (p.kind === "audio" && p.sourceAssetId === v.sourceAssetId && !isLocked(tl, p)) drop.add(p.id);
    }
  }
  const videoIds = new Set(videos.map((v) => v.id));
  const items = tl.items
    .filter((i) => !drop.has(i.id))
    .map((i) => (videoIds.has(i.id) ? { ...i, audioDetached: false } : i));
  return dropSingletonGroups({ ...tl, items });
}

/** 取消关联：同组片段之后各自独立编辑（视频保持静音状态） */
export function unlinkItems(tl: Timeline, itemIds: string[]): Timeline {
  const groups = new Set(
    tl.items.filter((i) => itemIds.includes(i.id) && i.linkGroup).map((i) => i.linkGroup as string)
  );
  if (groups.size === 0) return tl;
  return {
    ...tl,
    items: tl.items.map((i) => (i.linkGroup && groups.has(i.linkGroup) ? { ...i, linkGroup: null } : i)),
  };
}

function dropSingletonGroups(tl: Timeline): Timeline {
  const count = new Map<string, number>();
  for (const i of tl.items) if (i.linkGroup) count.set(i.linkGroup, (count.get(i.linkGroup) ?? 0) + 1);
  if (!Array.from(count.values()).some((c) => c < 2)) return tl;
  return {
    ...tl,
    items: tl.items.map((i) => (i.linkGroup && (count.get(i.linkGroup) ?? 0) < 2 ? { ...i, linkGroup: null } : i)),
  };
}

/**
 * J/L 剪辑：itemId 为切点右侧的视频片段。
 * J：下一段的声音先进（视频切点后移 frames，前一段画面多留一会儿）；
 * L：前一段的声音延续（视频切点前移 frames，下一段画面提前出现）。
 * 两段视频若尚未分离原声会先自动分离，音频切点保持不动。
 */
export function jlCut(
  tl: Timeline,
  assets: MediaAsset[],
  itemId: string,
  mode: "J" | "L",
  frames: number
): Timeline {
  const right = tl.items.find((i) => i.id === itemId);
  if (!right || right.kind !== "video") return tl;
  const left = leftNeighbor(tl, right);
  if (!left || isLocked(tl, right)) return tl;
  const want = Math.max(1, Math.round(frames));
  // J：视频切点后移；L：视频切点前移（先算能滚动多少，滚不动就不分离）
  const shift = clampRoll(tl, assets, left, right, mode === "J" ? want : -want);
  if (shift === 0) return tl;
  const detached = detachAudio(tl, [left.id, right.id]);
  return rollCut(detached, assets, left.id, right.id, shift);
}

/** 同轨紧挨在 item 左边的片段（左片段结尾 = item 开头） */
export function leftNeighbor(tl: Timeline, item: TimelineItem): TimelineItem | undefined {
  return tl.items.find(
    (i) => i.id !== item.id && i.trackId === item.trackId && i.kind === item.kind && i.startFrame + i.durationInFrames === item.startFrame
  );
}

/** 同轨紧挨在 item 右边的片段 */
export function rightNeighbor(tl: Timeline, item: TimelineItem): TimelineItem | undefined {
  const end = item.startFrame + item.durationInFrames;
  return tl.items.find((i) => i.id !== item.id && i.trackId === item.trackId && i.kind === item.kind && i.startFrame === end);
}

/** 滚动编辑可移动的帧数：左段向后延长受素材剩余长度限制，右段向前延长受入点前素材限制，两段至少各留 1 帧 */
export function clampRoll(tl: Timeline, assets: MediaAsset[], left: TimelineItem, right: TimelineItem, delta: number): number {
  const d = Math.round(delta);
  if (d === 0) return 0;
  // 切点处的瞬时倍速（有速度曲线时按曲线取）
  const leftRate = Math.max(0.05, rateAt(left, left.durationInFrames - 1));
  const rightRate = Math.max(0.05, rateAt(right, 0));
  if (d > 0) {
    const asset = assets.find((a) => a.id === left.sourceAssetId);
    const srcFrames =
      left.kind === "video" || left.kind === "audio"
        ? asset?.durationSec
          ? asset.durationSec * tl.fps
          : Infinity
        : Infinity;
    const leftRoom = Math.floor((srcFrames - (left.srcInFrame + srcLength(left))) / leftRate);
    const shift = Math.min(d, leftRoom, right.durationInFrames - 1);
    return Number.isFinite(shift) ? Math.max(0, shift) : 0;
  }
  const rightRoom =
    right.kind === "video" || right.kind === "audio" ? Math.floor(right.srcInFrame / rightRate) : Infinity;
  return -Math.max(0, Math.min(-d, rightRoom, left.durationInFrames - 1));
}

/**
 * 滚动编辑（Roll）：移动两段相邻片段之间的切点，左段出点与右段入点一起移动，总时长不变。
 * 只动这两段（不带动关联片段）：在视频上做就是 J/L 剪辑。
 */
export function rollCut(tl: Timeline, assets: MediaAsset[], leftId: string, rightId: string, delta: number): Timeline {
  const left = tl.items.find((i) => i.id === leftId);
  const right = tl.items.find((i) => i.id === rightId);
  if (!left || !right || isLocked(tl, left) || isLocked(tl, right)) return tl;
  if (left.trackId !== right.trackId || left.startFrame + left.durationInFrames !== right.startFrame) return tl;
  const shift = clampRoll(tl, assets, left, right, delta);
  if (shift === 0) return tl;
  return {
    ...tl,
    items: tl.items.map((i) => {
      if (i.id === left.id) {
        const dur = i.durationInFrames + shift;
        return { ...i, durationInFrames: dur, fadeOutFrames: Math.min(i.fadeOutFrames, dur) };
      }
      if (i.id === right.id) {
        const dur = i.durationInFrames - shift;
        return {
          ...i,
          startFrame: i.startFrame + shift,
          durationInFrames: dur,
          srcInFrame:
            i.kind === "video" || i.kind === "audio" ? Math.max(0, Math.round(i.srcInFrame + srcOffset(right, shift))) : i.srcInFrame,
          transform: shiftTransform(i.transform, shift),
          fadeInFrames: Math.min(i.fadeInFrames, dur),
        };
      }
      return i;
    }),
  };
}

/** 粘贴：关联组换成新 ID；落单的已分离视频（音频没一起复制）恢复原声 */
export function relinkPasted(pasted: TimelineItem[]): TimelineItem[] {
  const count = new Map<string, number>();
  for (const i of pasted) if (i.linkGroup) count.set(i.linkGroup, (count.get(i.linkGroup) ?? 0) + 1);
  const fresh = new Map<string, string>();
  return pasted.map((i) => {
    if (!i.linkGroup) return i;
    if ((count.get(i.linkGroup) ?? 0) < 2) {
      return { ...i, linkGroup: null, audioDetached: i.kind === "video" ? false : i.audioDetached };
    }
    if (!fresh.has(i.linkGroup)) fresh.set(i.linkGroup, `lnk_${i.id}`);
    return { ...i, linkGroup: fresh.get(i.linkGroup)! };
  });
}
