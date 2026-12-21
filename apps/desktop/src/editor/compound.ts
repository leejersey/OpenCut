import { evalFilters, evalProp, evalTransform } from "./keyframes.ts";
import { srcOffset } from "./speedCurve.ts";
import type { ClipFilters, ClipTransform, ProjectDoc, Timeline, TimelineItem, TrackFlags, TransformKeyframe } from "./types.ts";

/**
 * 复合片段（kind = "sequence"，sourceAssetId = 子时间轴 ID，srcInFrame = 从子时间轴第几帧开始）。
 *
 * 预览 / 合成 / 混音 / 导出前统一「展开」：子时间轴里的片段按复合片段的位置平移、裁到复合片段的时间范围，
 * 轨道插在复合片段所在轨道之上（保持内部层级），外层的位置 / 缩放 / 旋转 / 透明度 / 调色 / 音量与内层组合，
 * 外层匀速倍速按比例压缩内层时间。外层或内层有动画时，组合结果按 BAKE_STEP 帧采样烘焙成关键帧。
 * 这样预览的预跑播放、混音、导出都直接复用，不需要第二套播放机制（Rust `flatten_timeline` 为同一规则）。
 */

export const MAX_COMPOUND_DEPTH = 4;
export const VIRTUAL_SEP = "::";
/** 组合动画烘焙的采样间隔（帧，线性插值） */
export const BAKE_STEP = 2;
/** 参与组合的可动画属性，分组烘焙：只有某组在内层或外层有动画时才生成该组关键帧（变速曲线只作用于内层自身） */
const PROP_GROUPS = [
  ["x", "y", "scale", "rotation", "opacity"],
  ["brightness", "contrast", "saturation"],
  ["volume"],
];
const COMPOSED_PROPS = PROP_GROUPS.flat();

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

/** 外层调色 ∘ 内层调色：亮度 / 对比度 / 饱和度相乘，模糊相加；内层没有 LUT 时沿用外层 LUT */
export function composeFilters(outer: ClipFilters, inner: ClipFilters): ClipFilters {
  const lut = inner.lutPath ? inner : outer;
  return {
    ...inner,
    brightness: inner.brightness * outer.brightness,
    contrast: inner.contrast * outer.contrast,
    saturation: inner.saturation * outer.saturation,
    blur: inner.blur + outer.blur,
    lutPath: lut.lutPath ?? null,
    lutStrength: lut.lutStrength,
  };
}

function volumeAt(item: TimelineItem, local: number): number {
  return evalProp(item.transform.keyframes ?? [], "volume", local) ?? item.volume;
}

function isAnimated(item: TimelineItem, props: string[] = COMPOSED_PROPS): boolean {
  return (item.transform.keyframes ?? []).some((k) => props.includes(k.prop));
}

/** 外层是恒等（无变换 / 调色 / 音量 / 倍速变化）：内层原样平移即可 */
function isIdentityOuter(c: TimelineItem): boolean {
  const t = c.transform;
  const f = c.filters;
  return (
    !isAnimated(c) &&
    t.x === 0 && t.y === 0 && t.scaleX === 1 && t.scaleY === 1 && t.rotation === 0 && t.opacity === 1 &&
    f.brightness === 1 && f.contrast === 1 && f.saturation === 1 && !f.blur && !f.lutPath &&
    c.volume === 1
  );
}

/**
 * 内层片段 i 在复合片段 c 里的组合属性。
 * @param cl0 虚拟片段第 0 帧对应的复合片段内帧号
 * @param head 虚拟片段第 0 帧对应的内层片段内帧号
 * @param rate 外层倍速（虚拟片段每帧 = 内层 rate 帧）
 */
export function composeItem(
  c: TimelineItem,
  i: TimelineItem,
  cl0: number,
  head: number,
  rate: number,
  duration: number,
  canvasW: number,
  canvasH: number
): Pick<TimelineItem, "transform" | "filters" | "volume"> {
  const at = (f: number) => {
    const cl = cl0 + f;
    const il = head + f * rate;
    return {
      t: composeTransform(evalTransform(c.transform, cl), evalTransform(i.transform, il), canvasW, canvasH),
      f: composeFilters(evalFilters(c, cl), evalFilters(i, il)),
      v: volumeAt(i, il) * volumeAt(c, cl),
    };
  };
  // 内层自己的变速曲线 / 其余关键帧：平移到虚拟片段开头并按外层倍速压缩
  const ownKeys = (i.transform.keyframes ?? []).map((k) => ({ ...k, frame: Math.round((k.frame - head) / rate) }));
  if (isIdentityOuter(c)) {
    return { transform: { ...i.transform, keyframes: ownKeys.length ? ownKeys : i.transform.keyframes }, filters: i.filters, volume: i.volume };
  }
  const first = at(0);
  if (!isAnimated(c) && !isAnimated(i)) {
    return { transform: { ...first.t, keyframes: i.transform.keyframes ? ownKeys : undefined }, filters: first.f, volume: first.v };
  }
  const baked = PROP_GROUPS.filter((g) => isAnimated(c, g) || isAnimated(i, g)).flat();
  const keys: TransformKeyframe[] = ownKeys.filter((k) => !COMPOSED_PROPS.includes(k.prop));
  const push = (frame: number) => {
    const s = at(frame);
    const values: Record<string, number> = {
      x: s.t.x, y: s.t.y, scale: s.t.scaleX, rotation: s.t.rotation, opacity: s.t.opacity,
      brightness: s.f.brightness, contrast: s.f.contrast, saturation: s.f.saturation, volume: s.v,
    };
    for (const prop of baked) keys.push({ frame, prop, value: values[prop], easing: "linear" });
  };
  const last = Math.max(0, duration - 1);
  for (let f = 0; f < last; f += BAKE_STEP) push(f);
  push(last);
  return { transform: { ...first.t, keyframes: keys }, filters: first.f, volume: first.v };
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
      const rate = Math.max(0.05, c.playbackRate);
      const from = c.srcInFrame;
      const to = c.srcInFrame + c.durationInFrames * rate;
      // 子时间轴帧 → 复合片段内帧（外层匀速倍速）
      const toOuter = (f: number) => Math.round((f - from) / rate);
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
          const cl0 = toOuter(start);
          const duration = Math.min(c.durationInFrames, toOuter(end)) - cl0;
          if (duration <= 0) continue;
          const head = start - i.startFrame;
          const tailCut = i.startFrame + i.durationInFrames > end;
          const media = i.kind === "video" || i.kind === "audio";
          items.push({
            ...i,
            ...composeItem(c, i, cl0, head, rate, duration, tl.width, tl.height),
            id: `${c.id}${VIRTUAL_SEP}${i.id}`,
            trackId: vt,
            startFrame: c.startFrame + cl0,
            durationInFrames: duration,
            srcInFrame: media ? Math.round(i.srcInFrame + srcOffset(i, head)) : i.srcInFrame,
            playbackRate: i.playbackRate * rate,
            fadeInFrames: head > 0 ? 0 : Math.round(i.fadeInFrames / rate),
            fadeOutFrames: tailCut ? 0 : Math.round(i.fadeOutFrames / rate),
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
            durationInFrames: Math.max(1, Math.round(t.durationInFrames / rate)),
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
export function frameInsideCompound(c: TimelineItem, outerFrame: number): number {
  const local = Math.max(0, Math.min(c.durationInFrames - 1, outerFrame - c.startFrame));
  return Math.round(c.srcInFrame + local * Math.max(0.05, c.playbackRate));
}

/** 返回上层：子时间轴帧沿父链映射到目标时间轴（找不到父链时返回 null） */
export function frameInAncestor(doc: ProjectDoc, fromTimelineId: string, toTimelineId: string, frame: number): number | null {
  let id = fromTimelineId;
  let f = frame;
  for (let depth = 0; id !== toTimelineId; depth += 1) {
    const parent = compoundParent(doc, id);
    if (!parent || depth > MAX_COMPOUND_DEPTH) return null;
    const c = parent.item;
    const local = Math.max(0, Math.min(c.durationInFrames - 1, (f - c.srcInFrame) / Math.max(0.05, c.playbackRate)));
    f = Math.round(c.startFrame + local);
    id = parent.timeline.id;
  }
  return f;
}
