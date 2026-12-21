import type { MarkerItem, MediaAsset, Timeline, TimelineItem, TrackFlags, TransitionItem } from "./types.ts";

/**
 * 剪辑引擎（Rust opencut-core 编译的 WebAssembly）：分割 / 删除 / 波纹删除 / 关联片段 / 主轨磁吸
 * 与 AI（MCP 工具）共用同一份实现。重新构建：npm run build:engine。
 *
 * 引擎返回「补丁」（删了哪些片段、改了 / 新增了哪些），这里按 ID 合并回时间轴：
 * 未改动的片段保持原对象，被改动的片段保留前端独有字段。
 */

interface EngineExports {
  memory: WebAssembly.Memory;
  oc_alloc(len: number): number;
  oc_free(ptr: number, len: number): void;
  oc_call(opPtr: number, opLen: number, inPtr: number, inLen: number): bigint;
}

let exportsRef: EngineExports | null = null;
const WASM_URL = new URL("./engine/opencut_edit.wasm", import.meta.url);

function instantiate(module: WebAssembly.Module) {
  exportsRef = new WebAssembly.Instance(module, {}).exports as unknown as EngineExports;
}

/** 浏览器：应用启动时异步加载（main.tsx 在渲染前 await） */
export async function loadEngine(): Promise<void> {
  if (exportsRef) return;
  const res = await fetch(WASM_URL);
  instantiate(await WebAssembly.compile(await res.arrayBuffer()));
}

function engine(): EngineExports {
  if (exportsRef) return exportsRef;
  // Node（单元测试）：同步读取
  const fs = (globalThis as { process?: { getBuiltinModule?: (m: string) => unknown } }).process?.getBuiltinModule?.("node:fs") as
    | { readFileSync(p: URL): Uint8Array<ArrayBuffer> }
    | undefined;
  if (!fs) throw new Error("剪辑引擎尚未加载（应用启动时需先调用 loadEngine）");
  instantiate(new WebAssembly.Module(fs.readFileSync(WASM_URL)));
  return exportsRef as unknown as EngineExports;
}

const enc = new TextEncoder();
const dec = new TextDecoder();

function writeStr(e: EngineExports, s: string): [number, number] {
  const bytes = enc.encode(s);
  const ptr = e.oc_alloc(bytes.length);
  new Uint8Array(e.memory.buffer, ptr, bytes.length).set(bytes);
  return [ptr, bytes.length];
}

export interface EnginePatch {
  changed: boolean;
  removed: string[];
  upserts: Array<{ item: TimelineItem; after: string | null }>;
  markers?: MarkerItem[] | null;
  transitions?: TransitionItem[] | null;
  tracks?: Record<string, TrackFlags> | null;
  trackOrder?: string[] | null;
  /** 操作自身的返回值（如修剪到播放头命中的片段 ID） */
  result?: unknown;
  error?: string;
}

export function engineCall(op: string, input: unknown): EnginePatch {
  const e = engine();
  const [opPtr, opLen] = writeStr(e, op);
  const [inPtr, inLen] = writeStr(e, JSON.stringify(input));
  const packed = e.oc_call(opPtr, opLen, inPtr, inLen);
  e.oc_free(opPtr, opLen);
  e.oc_free(inPtr, inLen);
  const outPtr = Number(packed >> 32n);
  const outLen = Number(packed & 0xffffffffn);
  const text = dec.decode(new Uint8Array(e.memory.buffer, outPtr, outLen));
  e.oc_free(outPtr, outLen);
  return JSON.parse(text) as EnginePatch;
}

/** 把补丁合并回时间轴（未改动时原样返回同一个对象）；按 ID 建索引一遍重建，线性时间 */
export function applyPatch(tl: Timeline, patch: EnginePatch): Timeline {
  if (patch.error) throw new Error(patch.error);
  if (!patch.changed) return tl;
  const removed = new Set(patch.removed);
  const byId = new Map(tl.items.map((i) => [i.id, i]));
  const merge = (item: TimelineItem): TimelineItem => {
    const orig = byId.get(item.id);
    return orig
      ? ({ ...orig, ...item, transform: { ...orig.transform, ...item.transform }, filters: { ...orig.filters, ...item.filters } } as TimelineItem)
      : item;
  };
  const replaced = new Map<string, TimelineItem>();
  // 新增的片段按「排在谁后面」分组（null = 最前），重建时紧跟在该片段之后
  const insertAfter = new Map<string | null, TimelineItem[]>();
  for (const { item, after } of patch.upserts) {
    if (byId.has(item.id)) replaced.set(item.id, merge(item));
    else insertAfter.set(after, [...(insertAfter.get(after) ?? []), merge(item)]);
  }
  const items: TimelineItem[] = [];
  const pushWithFollowers = (i: TimelineItem) => {
    items.push(i);
    for (const n of insertAfter.get(i.id) ?? []) pushWithFollowers(n);
  };
  for (const n of insertAfter.get(null) ?? []) pushWithFollowers(n);
  for (const i of tl.items) {
    if (!removed.has(i.id)) pushWithFollowers(replaced.get(i.id) ?? i);
  }
  return {
    ...tl,
    items,
    markers: patch.markers ?? tl.markers,
    transitions: patch.transitions ?? tl.transitions,
    tracks: patch.tracks ? mergeTracks(tl.tracks, patch.tracks) : tl.tracks,
    trackOrder: patch.trackOrder ?? tl.trackOrder,
  };
}

/** 轨道表：保留前端独有字段，未变的轨道沿用原对象 */
function mergeTracks(prev: Record<string, TrackFlags>, next: Record<string, TrackFlags>): Record<string, TrackFlags> {
  const out: Record<string, TrackFlags> = {};
  for (const [id, flags] of Object.entries(next)) {
    const old = prev[id];
    out[id] = old && JSON.stringify({ ...old, ...flags }) === JSON.stringify(old) ? old : { ...old, ...flags };
  }
  return out;
}

/** 引擎只需要时间轴里剪辑规则用到的部分（选择状态等界面字段不传） */
function engineTimeline(tl: Timeline) {
  return { ...tl, selectedId: undefined, selectedIds: undefined };
}

export function engineSplit(tl: Timeline, itemId: string, frame: number, rightId: string): Timeline {
  return applyPatch(tl, engineCall("split", { timeline: engineTimeline(tl), itemId, frame, rightId }));
}

export function engineRemove(tl: Timeline, itemIds: string[]): Timeline {
  return applyPatch(tl, engineCall("remove", { timeline: engineTimeline(tl), itemIds }));
}

export function engineRippleDelete(tl: Timeline, itemIds: string[]): Timeline {
  return applyPatch(tl, engineCall("rippleDelete", { timeline: engineTimeline(tl), itemIds }));
}

export function engineMagnetize(prev: Timeline, next: Timeline, force = false): Timeline {
  return applyPatch(next, engineCall("magnetize", { prev: engineTimeline(prev), next: engineTimeline(next), force }));
}

/** 通用：执行引擎操作并合并结果（引擎报错时时间轴不变） */
export function engineEdit(op: string, tl: Timeline, args: Record<string, unknown>): Timeline {
  const patch = engineCall(op, { timeline: engineTimeline(tl), ...args });
  return patch.error ? tl : applyPatch(tl, patch);
}

/** 执行一个剪辑操作并合并结果；返回新时间轴与操作返回值 */
function run(op: string, tl: Timeline, args: Record<string, unknown>): { tl: Timeline; result: unknown } {
  const patch = engineCall(op, { timeline: engineTimeline(tl), ...args });
  return { tl: applyPatch(tl, patch), result: patch.result };
}

export function engineMove(tl: Timeline, moves: Array<{ itemId: string; startFrame: number; trackId?: string }>, solo = false): Timeline {
  return run("move", tl, { moves, solo }).tl;
}

export function engineTrimLeft(tl: Timeline, itemId: string, newStartFrame: number, solo = false): Timeline {
  return run("trimLeft", tl, { itemId, frame: newStartFrame, solo }).tl;
}

export function engineTrimRight(tl: Timeline, itemId: string, newEndFrame: number, solo = false): Timeline {
  return run("trimRight", tl, { itemId, frame: newEndFrame, solo }).tl;
}

/** 修剪到播放头；返回被修剪的片段 ID（没有命中时 null） */
export function engineTrimToPlayhead(
  tl: Timeline,
  frame: number,
  leftSide: boolean,
  ripple: boolean,
  selectedIds: string[]
): { tl: Timeline; targetId: string | null } {
  const r = run("trimToPlayhead", tl, { frame, leftSide, ripple, selectedIds });
  return { tl: r.tl, targetId: (r.result as string | null) ?? null };
}

/** 左段素材总长（帧）：滚动编辑向后延长的上限；非音视频或时长未知时不限制 */
function leftSrcFrames(tl: Timeline, assets: MediaAsset[], leftId: string): number | null {
  const left = tl.items.find((i) => i.id === leftId);
  if (!left || (left.kind !== "video" && left.kind !== "audio")) return null;
  const asset = assets.find((a) => a.id === left.sourceAssetId);
  return asset?.durationSec ? asset.durationSec * tl.fps : null;
}

export function engineRoll(tl: Timeline, assets: MediaAsset[], leftId: string, rightId: string, delta: number): Timeline {
  return run("roll", tl, { leftId, rightId, delta: Math.round(delta), leftSrcFrames: leftSrcFrames(tl, assets, leftId) }).tl;
}

export function engineJlCut(tl: Timeline, assets: MediaAsset[], itemId: string, mode: "J" | "L", frames: number): Timeline {
  const right = tl.items.find((i) => i.id === itemId);
  const left = right
    ? tl.items.find((i) => i.id !== right.id && i.trackId === right.trackId && i.kind === right.kind && i.startFrame + i.durationInFrames === right.startFrame)
    : undefined;
  return run("jlCut", tl, { itemId, mode, frames: Math.round(frames), leftSrcFrames: left ? leftSrcFrames(tl, assets, left.id) : null }).tl;
}

export function engineDetachAudio(tl: Timeline, itemIds: string[]): Timeline {
  return run("detachAudio", tl, { itemIds }).tl;
}

export function engineReattachAudio(tl: Timeline, itemIds: string[]): Timeline {
  return run("reattachAudio", tl, { itemIds }).tl;
}

/** 不走补丁的引擎调用（复合片段等涉及多条时间轴的操作），返回解析后的 JSON */
export function engineRaw(op: string, input: unknown): unknown {
  return engineCall(op, input) as unknown;
}

function mergeItem(orig: TimelineItem | undefined, item: TimelineItem): TimelineItem {
  if (!orig) return item;
  const merged = { ...orig, ...item, transform: { ...orig.transform, ...item.transform }, filters: { ...orig.filters, ...item.filters } } as TimelineItem;
  return JSON.stringify(merged) === JSON.stringify(orig) ? orig : merged;
}

/** 引擎返回的整组时间轴合并回去：按 ID 保留前端独有字段与未改动的对象；新时间轴补上选择状态 */
export function mergeTimelines(prev: Timeline[], next: Timeline[]): Timeline[] {
  const byId = new Map(prev.map((t) => [t.id, t]));
  return next.map((n) => {
    const o = byId.get(n.id);
    if (!o) return { ...n, selectedId: n.selectedId ?? null, selectedIds: n.selectedIds ?? [] };
    const items = new Map(o.items.map((i) => [i.id, i]));
    const merged: Timeline = {
      ...o,
      ...n,
      items: n.items.map((i) => mergeItem(items.get(i.id), i)),
      tracks: mergeTracks(o.tracks, n.tracks),
      selectedId: o.selectedId,
      selectedIds: o.selectedIds,
    };
    const same =
      merged.items.length === o.items.length &&
      merged.items.every((i, k) => i === o.items[k]) &&
      JSON.stringify({ ...merged, items: [] }) === JSON.stringify({ ...o, items: [] });
    return same ? o : merged;
  });
}
