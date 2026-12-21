import { evalTransform, shiftTransform } from "./keyframes.ts";
import { srcOffset } from "./speedCurve.ts";
import type { ClipTransform, ProjectDoc, Timeline, TimelineItem, TrackFlags } from "./types.ts";

/**
 * 复合片段（kind = "sequence"，sourceAssetId = 子时间轴 ID，srcInFrame = 从子时间轴第几帧开始）。
 *
 * 预览 / 合成 / 混音 / 导出前统一「展开」：子时间轴里的片段按复合片段的位置平移、裁到复合片段的时间范围，
 * 轨道插在复合片段所在轨道之上（保持内部层级），外层的位置 / 缩放 / 旋转 / 透明度 / 音量与内层组合。
 * 这样预览的预跑播放、混音、导出都直接复用，不需要第二套播放机制（Rust `flatten_timeline` 为同一规则）。
 */

export const MAX_COMPOUND_DEPTH = 4;
export const VIRTUAL_SEP = "::";

export function isCompound(item: TimelineItem): boolean {
  return item.kind === "sequence" && Boolean(item.sourceAssetId);
}

/** 外层变换 ∘ 内层变换（画布百分比坐标，按画布宽高换算旋转；缩放按等比处理） */
export function composeTransform(outer: ClipTransform, inner: ClipTransform, canvasW: number, canvasH: number): ClipTransform {
  const rad = (outer.rotation * Math.PI) / 180;
  const sx = outer.scaleX;
  const sy = outer.scaleY;
  // 内层中心相对画布中心的像素偏移 → 外层缩放、旋转 → 加外层位移
  const px = (inner.x / 100) * canvasW * sx;
  const py = (inner.y / 100) * canvasH * sy;
  const rx = px * Math.cos(rad) - py * Math.sin(rad);
  const ry = px * Math.sin(rad) + py * Math.cos(rad);
  return {
    ...inner,
    x: outer.x + (rx / canvasW) * 100,
    y: outer.y + (ry / canvasH) * 100,
    scaleX: inner.scaleX * sx,
    scaleY: inner.scaleY * sy,
    rotation: inner.rotation + outer.rotation,
    opacity: inner.opacity * outer.opacity,
  };
}

/** 是否有复合片段需要展开 */
export function hasCompounds(tl: Timeline): boolean {
  return tl.items.some(isCompound);
}

/** 把时间轴里的复合片段展开成虚拟片段（不含复合片段时原样返回，可直接用引用比较） */
export function flattenTimeline(doc: ProjectDoc, tl: Timeline, depth = 0): Timeline {
  if (!hasCompounds(tl) || depth >= MAX_COMPOUND_DEPTH) return tl;
  const items: TimelineItem[] = [];
  const trackOrder: string[] = [];
  const tracks: Record<string, TrackFlags> = { ...tl.tracks };
  const transitions = [...(tl.transitions ?? [])];
  for (const trackId of tl.trackOrder) {
    const parentFlags = tl.tracks[trackId];
    for (const c of tl.items.filter((i) => i.trackId === trackId && isCompound(i))) {
      const sub = doc.timelines.find((t) => t.id === c.sourceAssetId);
      if (!sub || sub.id === tl.id) continue;
      const inner = flattenTimeline(doc, sub, depth + 1);
      const from = c.srcInFrame;
      const to = c.srcInFrame + c.durationInFrames;
      // 外层动画取复合片段中点的值（外层关键帧的完整支持待做）
      const outerT = evalTransform(c.transform, Math.floor(c.durationInFrames / 2));
      for (const innerTrack of inner.trackOrder) {
        const vt = `${trackId}${VIRTUAL_SEP}${c.id}${VIRTUAL_SEP}${innerTrack}`;
        const f = inner.tracks[innerTrack];
        if (!f) continue;
        tracks[vt] = {
          ...f,
          hidden: Boolean(f.hidden || parentFlags?.hidden),
          muted: Boolean(f.muted || parentFlags?.muted),
          locked: true,
        };
        trackOrder.push(vt);
        for (const i of inner.items.filter((x) => x.trackId === innerTrack)) {
          const start = Math.max(i.startFrame, from);
          const end = Math.min(i.startFrame + i.durationInFrames, to);
          if (end <= start) continue;
          const head = start - i.startFrame;
          const tailCut = i.startFrame + i.durationInFrames > end;
          const media = i.kind === "video" || i.kind === "audio";
          items.push({
            ...i,
            id: `${c.id}${VIRTUAL_SEP}${i.id}`,
            trackId: vt,
            startFrame: c.startFrame + (start - from),
            durationInFrames: end - start,
            srcInFrame: media ? Math.round(i.srcInFrame + srcOffset(i, head)) : i.srcInFrame,
            transform: composeTransform(outerT, shiftTransform(i.transform, head), tl.width, tl.height),
            volume: i.volume * c.volume,
            fadeInFrames: head > 0 ? 0 : i.fadeInFrames,
            fadeOutFrames: tailCut ? 0 : i.fadeOutFrames,
            disabled: Boolean(i.disabled || c.disabled),
            linkGroup: i.linkGroup ? `${c.id}${VIRTUAL_SEP}${i.linkGroup}` : i.linkGroup,
          });
        }
        for (const t of inner.transitions ?? []) {
          if (t.trackId !== innerTrack) continue;
          transitions.push({
            ...t,
            id: `${c.id}${VIRTUAL_SEP}${t.id}`,
            trackId: vt,
            outgoingItemId: `${c.id}${VIRTUAL_SEP}${t.outgoingItemId}`,
            incomingItemId: `${c.id}${VIRTUAL_SEP}${t.incomingItemId}`,
          });
        }
      }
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
  const wanted = new Set(itemIds);
  for (const i of tl.items) {
    if (wanted.has(i.id) && i.linkGroup) {
      for (const p of tl.items) if (p.linkGroup === i.linkGroup) wanted.add(p.id);
    }
  }
  const sel = tl.items.filter((i) => wanted.has(i.id) && !tl.tracks[i.trackId]?.locked);
  if (sel.length === 0) return doc;
  const minStart = Math.min(...sel.map((i) => i.startFrame));
  const maxEnd = Math.max(...sel.map((i) => i.startFrame + i.durationInFrames));
  const usedTracks = tl.trackOrder.filter((t) => sel.some((i) => i.trackId === t));
  const visualTracks = usedTracks.filter((t) => tl.tracks[t]?.kind === "video");
  const host = visualTracks[visualTracks.length - 1] ?? sel[0].trackId;
  const n = doc.timelines.filter((t) => t.isCompound).length + 1;
  const selIds = new Set(sel.map((i) => i.id));
  const sub: Timeline = {
    ...tl,
    id: ids.subTimelineId,
    name: `复合片段 ${n}`,
    order: Math.max(...doc.timelines.map((t) => t.order)) + 1,
    isCompound: true,
    trackOrder: usedTracks,
    tracks: Object.fromEntries(usedTracks.map((t) => [t, { ...tl.tracks[t], locked: false }])),
    items: sel.map((i) => ({ ...i, startFrame: i.startFrame - minStart })),
    transitions: (tl.transitions ?? []).filter((t) => selIds.has(t.outgoingItemId) && selIds.has(t.incomingItemId)),
    markers: [],
    selectedId: null,
    selectedIds: [],
  };
  const first = sel[0];
  const compound: TimelineItem = {
    ...first,
    id: ids.compoundId,
    kind: "sequence",
    trackId: host,
    startFrame: minStart,
    durationInFrames: maxEnd - minStart,
    srcInFrame: 0,
    playbackRate: 1,
    sourceAssetId: sub.id,
    text: null,
    transform: { x: 0, y: 0, scaleX: 1, scaleY: 1, rotation: 0, opacity: 1 },
    filters: { brightness: 1, contrast: 1, saturation: 1, blur: 0 },
    volume: 1,
    fadeInFrames: 0,
    fadeOutFrames: 0,
    disabled: false,
    label: sub.name,
    linkGroup: null,
    audioDetached: false,
    reversedFrom: null,
  };
  const firstIdx = tl.items.findIndex((i) => selIds.has(i.id));
  const rest = tl.items.filter((i) => !selIds.has(i.id));
  rest.splice(Math.min(firstIdx, rest.length), 0, compound);
  const nextTl: Timeline = {
    ...tl,
    items: rest,
    transitions: (tl.transitions ?? []).filter((t) => !selIds.has(t.outgoingItemId) && !selIds.has(t.incomingItemId)),
    selectedId: compound.id,
    selectedIds: [compound.id],
  };
  return {
    ...doc,
    timelines: [...doc.timelines.map((t) => (t.id === tl.id ? nextTl : t)), sub],
  };
}

/** 解包：内层片段放回原轨道（外层变换已烘焙进内层），子时间轴没有其他引用时删除 */
export function unpackCompound(doc: ProjectDoc, tl: Timeline, compoundId: string, idSuffix: string): ProjectDoc {
  const c = tl.items.find((i) => i.id === compoundId);
  if (!c || !isCompound(c) || tl.tracks[c.trackId]?.locked) return doc;
  // 只展开这一个复合片段
  const solo: Timeline = { ...tl, items: [c], trackOrder: [c.trackId], tracks: { [c.trackId]: tl.tracks[c.trackId] }, transitions: [] };
  const flat = flattenTimeline(doc, solo);
  const prefix = `${c.trackId}${VIRTUAL_SEP}${c.id}${VIRTUAL_SEP}`;
  const tracks = { ...tl.tracks };
  const trackOrder = [...tl.trackOrder];
  const realTrack = (vt: string) => {
    const inner = vt.startsWith(prefix) ? vt.slice(prefix.length) : vt;
    if (!tracks[inner]) {
      tracks[inner] = { ...flat.tracks[vt], locked: false };
      const at = trackOrder.indexOf(c.trackId);
      trackOrder.splice(Math.max(0, at), 0, inner);
    }
    return inner;
  };
  const stripId = (id: string) => `${id.split(VIRTUAL_SEP).pop()}_${idSuffix}`;
  const unpacked = flat.items.map((i) => ({
    ...i,
    id: stripId(i.id),
    trackId: realTrack(i.trackId),
    linkGroup: i.linkGroup ? `${i.linkGroup.split(VIRTUAL_SEP).pop()}_${idSuffix}` : i.linkGroup,
  }));
  const idx = tl.items.findIndex((i) => i.id === c.id);
  const items = tl.items.filter((i) => i.id !== c.id);
  items.splice(idx, 0, ...unpacked);
  const transitions = [
    ...(tl.transitions ?? []),
    ...(flat.transitions ?? []).map((t) => ({
      ...t,
      id: stripId(t.id),
      trackId: realTrack(t.trackId),
      outgoingItemId: stripId(t.outgoingItemId),
      incomingItemId: stripId(t.incomingItemId),
    })),
  ];
  const nextTl: Timeline = { ...tl, items, tracks, trackOrder, transitions, selectedIds: unpacked.map((i) => i.id), selectedId: unpacked[0]?.id ?? null };
  const stillUsed = doc.timelines.some((t) => t.id !== tl.id && t.items.some((i) => i.sourceAssetId === c.sourceAssetId)) ||
    nextTl.items.some((i) => i.sourceAssetId === c.sourceAssetId && i.kind === "sequence");
  return {
    ...doc,
    timelines: doc.timelines
      .filter((t) => stillUsed || t.id !== c.sourceAssetId)
      .map((t) => (t.id === tl.id ? nextTl : t)),
  };
}
