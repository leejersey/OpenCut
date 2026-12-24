import { hasCompounds, isCompound, nestingFits } from "./compound.ts";
import { engineEdit } from "./engine.ts";
import { relinkPasted } from "./linked.ts";
import { getActiveTimeline, type MediaAsset, type ProjectDoc, type Timeline, type TimelineItem, type TrackFlags, type TrackKind, usesCaptionStyle } from "./types.ts";

/**
 * 剪贴板：片段连同它们离不开的东西（素材、复合片段的子时间轴、片段之间的转场）。
 * 粘贴到别的工程时一起带过去；同一工程里子时间轴仍共用一份，只在已被删除时补回。
 */
export interface ClipboardContent {
  projectId: string;
  /** 片段的帧数按这个帧率计（目标时间轴帧率不同时换算） */
  fps: number;
  items: TimelineItem[];
  transitions: NonNullable<Timeline["transitions"]>;
  assets: MediaAsset[];
  timelines: Timeline[];
}

const newId = (prefix: string) => `${prefix}_${crypto.randomUUID().replace(/-/g, "")}`;

/** 片段引用的素材（含倒放前的原素材、字幕来源） */
function assetIdsOf(i: TimelineItem): string[] {
  const own = isCompound(i) ? null : i.sourceAssetId;
  return [own, i.reversedFrom?.assetId, i.captionSource?.assetId].filter((x): x is string => Boolean(x));
}

/** 复合片段用到的全部子时间轴（含嵌套） */
function subTimelinesOf(timelines: Timeline[], items: TimelineItem[]): Timeline[] {
  const out = new Map<string, Timeline>();
  const visit = (list: TimelineItem[]) => {
    for (const c of list.filter(isCompound)) {
      const sub = timelines.find((t) => t.id === c.sourceAssetId);
      if (!sub || out.has(sub.id)) continue;
      out.set(sub.id, sub);
      visit(sub.items);
    }
  };
  visit(items);
  return [...out.values()];
}

export function copyItems(doc: ProjectDoc, itemIds: string[]): ClipboardContent {
  const tl = getActiveTimeline(doc);
  const picked = new Set(itemIds);
  const items = tl.items.filter((i) => picked.has(i.id));
  const timelines = subTimelinesOf(doc.timelines, items);
  const used = new Set([...items, ...timelines.flatMap((t) => t.items)].flatMap(assetIdsOf));
  return {
    projectId: doc.id,
    fps: tl.fps,
    items,
    transitions: (tl.transitions ?? []).filter((t) => picked.has(t.outgoingItemId) && picked.has(t.incomingItemId)),
    assets: doc.assets.filter((a) => used.has(a.id)),
    timelines,
  };
}

/** 把片段需要的素材与子时间轴放进目标工程，返回新工程和改好引用的片段；仍缺素材 / 子时间轴的片段不要 */
function bringDependencies(doc: ProjectDoc, clip: ClipboardContent): { doc: ProjectDoc; items: TimelineItem[] } {
  const pathOf = (a: MediaAsset) => a.originalFilePath || a.src;
  const assetId = new Map<string, string>();
  const newAssets: MediaAsset[] = [];
  for (const a of clip.assets) {
    // 目标工程已经导入过同一个文件：用它自己的素材
    const own = doc.assets.find((x) => x.id === a.id) ?? doc.assets.find((x) => pathOf(x) === pathOf(a));
    if (!own) newAssets.push(a);
    assetId.set(a.id, own?.id ?? a.id);
  }
  const sameProject = clip.projectId === doc.id;
  const timelineId = new Map<string, string>();
  const newTimelines = clip.timelines.filter((t) => {
    const exists = sameProject && doc.timelines.some((x) => x.id === t.id);
    // 别的工程可能有编号相同、内容已经不同的子时间轴（工程副本），一律换新编号
    timelineId.set(t.id, sameProject ? t.id : newId("tl_cmp"));
    return !exists;
  });
  const remap = (i: TimelineItem): TimelineItem => {
    const next = structuredClone(i);
    if (i.sourceAssetId) next.sourceAssetId = (isCompound(i) ? timelineId : assetId).get(i.sourceAssetId) ?? i.sourceAssetId;
    if (i.reversedFrom) next.reversedFrom = { ...i.reversedFrom, assetId: assetId.get(i.reversedFrom.assetId) ?? i.reversedFrom.assetId };
    if (i.captionSource) next.captionSource = { ...i.captionSource, assetId: assetId.get(i.captionSource.assetId) ?? i.captionSource.assetId };
    return next;
  };
  let order = Math.max(0, ...doc.timelines.map((t) => t.order ?? 0));
  const next: ProjectDoc = {
    ...doc,
    assets: newAssets.length > 0 ? [...doc.assets, ...structuredClone(newAssets)] : doc.assets,
    timelines: [
      ...doc.timelines,
      ...newTimelines.map((t) => ({ ...structuredClone(t), id: timelineId.get(t.id)!, order: (order += 1), items: t.items.map(remap) })),
    ],
  };
  const available = (i: TimelineItem) =>
    !i.sourceAssetId || (isCompound(i) ? next.timelines : next.assets).some((x) => x.id === i.sourceAssetId);
  return { doc: next, items: clip.items.map(remap).filter(available) };
}

const kindFor = (i: TimelineItem): TrackKind => (i.kind === "audio" ? "audio" : i.kind === "text" ? "caption" : "video");

const EMPTY_TRACK: Omit<TrackFlags, "kind"> = { hidden: false, muted: false, locked: false, collapsed: false };

/**
 * 给复制出来的片段安排轨道：原轨道可用就用原轨道；锁定或不存在时，找同类型、这段时间空着的未锁定轨道，
 * 没有就新建一条，绝不改动锁定轨道。放在原轨道上压住别的内容时，由 reducer 在磁吸之后统一避让。
 */
export function placeCopies(tl: Timeline, copies: TimelineItem[]): { tl: Timeline; copies: TimelineItem[] } {
  let next = tl;
  // 换到的轨道要和原来的效果一样：不会粘进隐藏 / 静音的轨道，字幕与标题的样式也不变
  const look = (t: Timeline, id: string) => {
    const f = t.tracks[id];
    const caption = usesCaptionStyle(t, id);
    return [Boolean(f?.hidden), Boolean(f?.muted), Boolean(f?.ducking), f?.kind === "video" ? false : caption].join();
  };
  const placed = new Map<string, TimelineItem>();
  const usable = (id: string, kind: TrackKind) => next.tracks[id]?.kind === kind && !next.tracks[id].locked;
  const keeps = (i: TimelineItem) => {
    const t = tl.tracks[i.trackId];
    return Boolean(t) && !t.locked && (t.kind === kindFor(i) || (i.kind === "text" && t.kind === "video"));
  };
  for (const i of copies.filter(keeps)) placed.set(i.id, i);
  for (const i of copies.filter((c) => !keeps(c))) {
    const kind = kindFor(i);
    const busy = (id: string) =>
      [...next.items, ...placed.values()].some(
        (o) => o.trackId === id && o.startFrame < i.startFrame + i.durationInFrames && i.startFrame < o.startFrame + o.durationInFrames
      );
    const captions = kind === "caption" && usesCaptionStyle(tl, i.trackId);
    let trackId = next.trackOrder.find((id) => usable(id, kind) && !busy(id) && look(next, id) === look({ ...tl, tracks: { [i.trackId]: { ...EMPTY_TRACK, ...tl.tracks[i.trackId], kind } } }, i.trackId));
    if (!trackId) {
      const prefix = kind === "video" ? "V" : kind === "audio" ? "A" : "C";
      // C1 固定使用字幕样式，不能给标题文字用
      for (let n = kind === "caption" && !captions ? 2 : 1; !trackId; n += 1) if (!next.tracks[`${prefix}${n}`]) trackId = `${prefix}${n}`;
      next = {
        ...next,
        tracks: { ...next.tracks, [trackId]: { ...EMPTY_TRACK, ...tl.tracks[i.trackId], kind, locked: false, collapsed: false, ...(captions && trackId !== "C1" ? { captions } : {}) } },
        trackOrder: kind === "audio" ? [...next.trackOrder, trackId] : [trackId, ...next.trackOrder],
      };
    }
    placed.set(i.id, { ...i, trackId });
  }
  return { tl: next, copies: copies.map((c) => placed.get(c.id)!) };
}

/**
 * 粘贴到活跃时间轴；`fitCanvas` 让空时间轴的画布跟随第一个画面的横竖。
 * 没有可粘贴的内容、或会把复合片段放进它自己里面 / 嵌套过深时，原样返回工程。
 */
export function pasteItems(
  doc: ProjectDoc,
  clip: ClipboardContent,
  atFrame: number,
  fitCanvas: (doc: ProjectDoc, tl: Timeline, item: TimelineItem) => Timeline = (_, tl) => tl
): ProjectDoc {
  const brought = bringDependencies(doc, clip);
  const active = getActiveTimeline(brought.doc);
  let items = brought.items;
  let transitions = clip.transitions;
  if (items.length === 0) return doc;
  if (clip.fps !== active.fps) {
    const converted = engineEdit("convertFps", { ...active, fps: clip.fps, items, transitions, markers: [] }, { fps: active.fps });
    items = converted.items;
    transitions = converted.transitions ?? [];
  }
  const minStart = Math.min(...items.map((i) => i.startFrame));
  const at = Math.max(0, Math.round(atFrame));
  const copyId = new Map(items.map((i) => [i.id, newId("clip")]));
  const moved = items.map((i) => ({ ...i, id: copyId.get(i.id)!, startFrame: at + Math.round(i.startFrame - minStart) }));
  const placed = placeCopies(active, relinkPasted(moved));
  const trackOf = new Map(placed.copies.map((i) => [i.id, i.trackId]));
  const newTransitions = transitions.flatMap((t) => {
    const [out, inc] = [copyId.get(t.outgoingItemId), copyId.get(t.incomingItemId)];
    if (!out || !inc || trackOf.get(out) !== trackOf.get(inc)) return [];
    return [{ ...t, id: newId("tr"), outgoingItemId: out, incomingItemId: inc, trackId: trackOf.get(out)! }];
  });
  const first = placed.copies.find((i) => i.kind === "video" || i.kind === "image");
  const canvas = first ? fitCanvas(brought.doc, placed.tl, first) : placed.tl;
  const ids = placed.copies.map((i) => i.id);
  const tl: Timeline = {
    ...canvas,
    items: [...canvas.items, ...placed.copies],
    transitions: newTransitions.length > 0 ? [...(canvas.transitions ?? []), ...newTransitions] : canvas.transitions,
    selectedIds: ids,
    selectedId: ids[0] ?? null,
  };
  const next: ProjectDoc = {
    ...brought.doc,
    updatedAt: new Date().toISOString(),
    timelines: brought.doc.timelines.map((t) => (t.id === tl.id ? tl : t)),
  };
  return hasCompounds({ ...tl, items: placed.copies }) && !nestingFits(next) ? doc : next;
}

/** 快速副本：紧跟在原片段后面，关联片段一起复制并组成新的关联组 */
export function duplicateItem(tl: Timeline, item: TimelineItem, partners: TimelineItem[], copyId: string): Timeline {
  const linkGroup = item.linkGroup ? `lnk_${copyId}` : item.linkGroup;
  const placed = placeCopies(tl, [
    { ...item, id: copyId, startFrame: item.startFrame + item.durationInFrames, linkGroup },
    ...partners.map((p, n) => ({
      ...p,
      id: `${copyId}_${p.kind === "audio" ? "a" : "l"}${n}`,
      startFrame: p.startFrame + item.durationInFrames,
      linkGroup,
    })),
  ]);
  return { ...placed.tl, items: [...placed.tl.items, ...placed.copies], selectedId: copyId, selectedIds: [copyId] };
}
