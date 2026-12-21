import type { MarkerItem, Timeline, TimelineItem, TransitionItem } from "./types.ts";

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
  };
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
