import { engineRaw, mergeTimelines } from "./engine.ts";
import type { ProjectDoc, Timeline, TimelineItem } from "./types.ts";

/**
 * 复合片段（kind = "sequence"，sourceAssetId = 子时间轴 ID，srcInFrame = 从子时间轴第几帧开始）。
 *
 * 展开 / 打包 / 解包由剪辑引擎（Rust opencut-core::compound）执行：预览、合成、混音、导出与 AI 工具用的是
 * 同一份展开规则（子时间轴片段按复合片段位置平移、裁到其范围；外层变换 / 动画 / 调色 / 音量 / 匀速倍速与内层组合）。
 * 这里只保留界面侧的辅助（面包屑、进出编辑时的播放头映射）。
 */

export const MAX_COMPOUND_DEPTH = 4;
export const VIRTUAL_SEP = "::";

export function isCompound(item: TimelineItem): boolean {
  return item.kind === "sequence" && Boolean(item.sourceAssetId);
}

/** 是否有复合片段需要展开 */
export function hasCompounds(tl: Timeline): boolean {
  return tl.items.some(isCompound);
}

/** 复合片段都能展开播放：没有套进自己，也没有超过嵌套层数 */
export function nestingFits(doc: ProjectDoc): boolean {
  const byId = new Map(doc.timelines.map((t) => [t.id, t]));
  const fits = (tl: Timeline, depth: number): boolean =>
    tl.items.every((i) => {
      const sub = isCompound(i) ? byId.get(i.sourceAssetId!) : undefined;
      return !sub || (depth < MAX_COMPOUND_DEPTH && fits(sub, depth + 1));
    });
  return doc.timelines.every((t) => fits(t, 0));
}

/** 引擎整条展开（不走缓存）：测试里用来核对缓存拼装的结果 */
export function flattenTimelineFull(doc: ProjectDoc, tl: Timeline): Timeline {
  if (!hasCompounds(tl)) return tl;
  const out = engineRaw("flatten", { doc: { ...doc, timelines: doc.timelines.map((t) => (t.id === tl.id ? tl : t)) }, timelineId: tl.id }) as {
    timeline?: Partial<Timeline> | null;
    error?: string;
  };
  if (out.error || !out.timeline) return tl;
  return { ...tl, ...out.timeline } as Timeline;
}

interface FlatPiece {
  trackOrder: string[];
  tracks: Timeline["tracks"];
  items: TimelineItem[];
  transitions: NonNullable<Timeline["transitions"]>;
}

/** 某复合片段依赖的子时间轴（含嵌套） */
function subTimelines(doc: ProjectDoc, rootId: string | null | undefined, depth = 0, out: Timeline[] = []): Timeline[] {
  const sub = doc.timelines.find((t) => t.id === rootId);
  if (!sub || out.includes(sub) || depth >= MAX_COMPOUND_DEPTH) return out;
  out.push(sub);
  for (const i of sub.items) if (isCompound(i)) subTimelines(doc, i.sourceAssetId, depth + 1, out);
  return out;
}

/** 单个复合片段的展开结果缓存：复合片段本身、它的子时间轴、父轨道状态与画布尺寸都没变时直接复用 */
const pieceCache = new WeakMap<TimelineItem, { deps: Timeline[]; parent: unknown; w: number; h: number; fps: number; piece: FlatPiece }>();

function flattenPiece(doc: ProjectDoc, tl: Timeline, c: TimelineItem): FlatPiece {
  const deps = subTimelines(doc, c.sourceAssetId);
  const parent = tl.tracks[c.trackId];
  const hit = pieceCache.get(c);
  if (hit && hit.parent === parent && hit.w === tl.width && hit.h === tl.height && hit.fps === tl.fps && hit.deps.length === deps.length && hit.deps.every((d, k) => d === deps[k])) {
    return hit.piece;
  }
  // 只把这一个复合片段及其子时间轴交给引擎展开（规则在 Rust opencut-core::compound）
  const solo: Timeline = { ...tl, items: [c], trackOrder: [c.trackId], tracks: { [c.trackId]: parent }, transitions: [], markers: [] };
  const flat = flattenTimelineFull({ ...doc, assets: [], timelines: [solo, ...deps], activeTimelineId: solo.id }, solo);
  const piece: FlatPiece = {
    trackOrder: flat.trackOrder.filter((t) => t !== c.trackId),
    tracks: Object.fromEntries(Object.entries(flat.tracks).filter(([id]) => id !== c.trackId)),
    items: flat.items.filter((i) => i.id !== c.id),
    transitions: flat.transitions ?? [],
  };
  pieceCache.set(c, { deps, parent, w: tl.width, h: tl.height, fps: tl.fps, piece });
  return piece;
}

/**
 * 把时间轴里的复合片段展开成虚拟片段（不含复合片段时原样返回，可直接用引用比较）。
 * 预览每次工程变化都会调用：按复合片段缓存展开结果，只有改动过的复合片段才交给引擎重新展开；
 * 拼装顺序与引擎一致（每条轨道：其上复合片段的虚拟轨道在前，原轨道在后）。
 */
export function flattenTimeline(doc: ProjectDoc, tl: Timeline): Timeline {
  if (!hasCompounds(tl)) return tl;
  const trackOrder: string[] = [];
  const tracks: Timeline["tracks"] = { ...tl.tracks };
  const items: TimelineItem[] = [];
  const transitions = [...(tl.transitions ?? [])];
  for (const trackId of tl.trackOrder) {
    for (const c of tl.items) {
      if (c.trackId !== trackId || !isCompound(c)) continue;
      const piece = flattenPiece(doc, tl, c);
      trackOrder.push(...piece.trackOrder);
      Object.assign(tracks, piece.tracks);
      items.push(...piece.items);
      transitions.push(...piece.transitions);
    }
    trackOrder.push(trackId);
    for (const i of tl.items) if (i.trackId === trackId && !isCompound(i)) items.push(i);
  }
  return { ...tl, items, trackOrder, tracks, transitions };
}

/**
 * 打包为复合片段：选中片段（连同关联片段）移进一条新的子时间轴，原位置换成一个复合片段。
 * 复合片段放在选中片段里最下层的视频轨（没有视频则放在第一个片段的轨道）。
 */
export function packCompound(
  doc: ProjectDoc,
  tl: Timeline,
  itemIds: string[],
  ids: { compoundId: string; subTimelineId: string }
): ProjectDoc {
  const out = engineRaw("pack", { doc, timelineId: tl.id, itemIds, compoundId: ids.compoundId, subTimelineId: ids.subTimelineId }) as {
    result?: string | null;
    timelines?: Timeline[];
    error?: string;
  };
  if (out.error || !out.result || !out.timelines) return doc;
  const timelines = mergeTimelines(doc.timelines, out.timelines).map((t) =>
    t.id === tl.id ? { ...t, selectedId: ids.compoundId, selectedIds: [ids.compoundId] } : t
  );
  return { ...doc, timelines };
}

/** 这些片段不能打包的原因（锁定、嵌套太深、所在轨道已静音等）；可以打包时为 null */
export function packRefusal(doc: ProjectDoc, tl: Timeline, itemIds: string[]): string | null {
  const out = engineRaw("pack", { doc, timelineId: tl.id, itemIds, compoundId: "check", subTimelineId: "check_sub" }) as { error?: string };
  return out.error ?? null;
}

/** 解包：内层片段放回原轨道（外层变换已烘焙进内层），子时间轴没有其他引用时删除 */
export function unpackCompound(doc: ProjectDoc, tl: Timeline, compoundId: string, idSuffix: string): ProjectDoc {
  const out = engineRaw("unpack", { doc, timelineId: tl.id, itemId: compoundId, suffix: idSuffix }) as {
    result?: string[];
    timelines?: Timeline[];
    error?: string;
  };
  if (out.error || !out.result || !out.timelines) return doc;
  const unpacked = out.result;
  const timelines = mergeTimelines(doc.timelines, out.timelines).map((t) =>
    t.id === tl.id ? { ...t, selectedIds: unpacked, selectedId: unpacked[0] ?? null } : t
  );
  return { ...doc, timelines };
}

/** 引用某个子时间轴的第一个复合片段（及其所在时间轴） */
export function compoundParent(doc: ProjectDoc, subTimelineId: string): { timeline: Timeline; item: TimelineItem } | null {
  for (const t of doc.timelines) {
    if (t.id === subTimelineId) continue;
    const item = t.items.find((i) => isCompound(i) && i.sourceAssetId === subTimelineId);
    if (item) return { timeline: t, item };
  }
  return null;
}

/** 面包屑：从最外层时间轴到当前时间轴 */
export function compoundPath(doc: ProjectDoc, timelineId: string): Array<{ id: string; name: string }> {
  const path: Array<{ id: string; name: string }> = [];
  let cur = doc.timelines.find((t) => t.id === timelineId);
  while (cur && path.length <= MAX_COMPOUND_DEPTH + 1) {
    path.unshift({ id: cur.id, name: cur.name });
    if (!cur.isCompound) break;
    cur = compoundParent(doc, cur.id)?.timeline;
  }
  return path;
}

/** 进入复合片段编辑：外层播放头 → 子时间轴帧（播放头不在片段上时取最近端点） */
export function frameInsideCompound(doc: ProjectDoc, c: TimelineItem, outerFrame: number): number {
  const local = Math.max(0, Math.min(c.durationInFrames - 1, outerFrame - c.startFrame));
  return Math.round((c.srcInFrame + local * Math.max(0.05, c.playbackRate)) * fpsRatio(doc, c));
}

/** 子时间轴帧率 / 所在时间轴帧率（复合片段的入点与时长以所在时间轴的帧计，两者帧率可以不同） */
function fpsRatio(doc: ProjectDoc, c: TimelineItem): number {
  const parent = doc.timelines.find((t) => t.items.some((i) => i.id === c.id));
  const sub = doc.timelines.find((t) => t.id === c.sourceAssetId);
  return parent && sub ? Math.max(1, sub.fps) / Math.max(1, parent.fps) : 1;
}

/** 返回上层：子时间轴帧沿父链映射到目标时间轴（找不到父链时返回 null） */
export function frameInAncestor(doc: ProjectDoc, fromTimelineId: string, toTimelineId: string, frame: number): number | null {
  let id = fromTimelineId;
  let f = frame;
  for (let depth = 0; id !== toTimelineId; depth += 1) {
    const parent = compoundParent(doc, id);
    if (!parent || depth > MAX_COMPOUND_DEPTH) return null;
    const c = parent.item;
    const local = Math.max(0, Math.min(c.durationInFrames - 1, (f / fpsRatio(doc, c) - c.srcInFrame) / Math.max(0.05, c.playbackRate)));
    f = Math.round(c.startFrame + local);
    id = parent.timeline.id;
  }
  return f;
}
