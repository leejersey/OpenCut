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
  const left = tl.items.find(
    (i) => i.trackId === right.trackId && i.kind === "video" && i.startFrame + i.durationInFrames === right.startFrame
  );
  if (!left || isLocked(tl, right)) return tl;
  const want = Math.max(1, Math.round(frames));
  const leftRate = Math.max(0.05, left.playbackRate);
  const rightRate = Math.max(0.05, right.playbackRate);
  let shift: number;
  if (mode === "J") {
    // 左段向后延长：受左段素材剩余长度限制；右段至少保留 1 帧
    const asset = assets.find((a) => a.id === left.sourceAssetId);
    const srcFrames = asset?.durationSec ? asset.durationSec * tl.fps : Infinity;
    const leftRoom = Math.floor((srcFrames - (left.srcInFrame + left.durationInFrames * leftRate)) / leftRate);
    shift = Math.min(want, leftRoom, right.durationInFrames - 1);
  } else {
    // 右段向前延长：受右段入点前的素材限制；左段至少保留 1 帧
    const rightRoom = Math.floor(right.srcInFrame / rightRate);
    shift = -Math.min(want, rightRoom, left.durationInFrames - 1);
  }
  if (!Number.isFinite(shift) || shift === 0) return tl;
  const detached = detachAudio(tl, [left.id, right.id]);
  return {
    ...detached,
    items: detached.items.map((i) => {
      if (i.id === left.id) return { ...i, durationInFrames: i.durationInFrames + shift, fadeOutFrames: 0 };
      if (i.id === right.id) {
        return {
          ...i,
          startFrame: i.startFrame + shift,
          durationInFrames: i.durationInFrames - shift,
          srcInFrame: Math.max(0, Math.round(i.srcInFrame + shift * rightRate)),
          fadeInFrames: 0,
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
