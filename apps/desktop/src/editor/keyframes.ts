import type { ClipFilters, ClipTransform, Timeline, TimelineItem, TransformKeyframe } from "./types.ts";

/** 镜像 Rust `opencut_core::keyframes`：关键帧求值、拆分、平移与镜头缩放预设 */

/** 可动画的属性：画面变换 + 调色 + 音量（关键帧统一存放在 transform.keyframes） */
export const KEYFRAME_PROPS = ["x", "y", "scale", "rotation", "opacity", "brightness", "contrast", "saturation", "volume", "speed"] as const;

export const ZOOM_PRESETS: { value: string; label: string; amount: number }[] = [
  { value: "punch-in", label: "推近", amount: 0.12 },
  { value: "slow-zoom-in", label: "缓推", amount: 0.08 },
  { value: "slow-zoom-out", label: "缓拉", amount: 0.08 },
  { value: "push-in-fast", label: "强调推近", amount: 0.15 },
  { value: "reset", label: "复位", amount: 0 },
];

/** 人脸常在画面上中部 */
export const DEFAULT_ZOOM_ANCHOR: [number, number] = [0.5, 0.42];

/** 解析 `cubic-bezier(x1,y1,x2,y2)`（x 限制在 0~1） */
export function parseCubicBezier(kind: string): [number, number, number, number] | null {
  const m = /^cubic-bezier\(([^)]*)\)$/.exec(kind.trim());
  if (!m) return null;
  const v = m[1].split(",").map((x) => Number(x.trim()));
  if (v.length !== 4 || v.some((x) => !Number.isFinite(x))) return null;
  const c = (x: number) => Math.max(0, Math.min(1, x));
  return [c(v[0]), v[1], c(v[2]), v[3]];
}

/** 三次贝塞尔缓动（与 CSS 一致，镜像 Rust 实现） */
export function cubicBezierEase(p: [number, number, number, number], x: number): number {
  const bez = (a: number, b: number, t: number) => {
    const u = 1 - t;
    return 3 * u * u * t * a + 3 * u * t * t * b + t * t * t;
  };
  let lo = 0;
  let hi = 1;
  for (let i = 0; i < 30; i += 1) {
    const mid = (lo + hi) / 2;
    if (bez(p[0], p[2], mid) < x) lo = mid;
    else hi = mid;
  }
  return bez(p[1], p[3], (lo + hi) / 2);
}

function ease(kind: string, t: number): number {
  const x = Math.max(0, Math.min(1, t));
  switch (kind) {
    case "linear":
      return x;
    case "hold":
      return 0;
    case "ease-out":
      return 1 - (1 - x) * (1 - x);
    default: {
      const p = kind.startsWith("cubic-bezier(") ? parseCubicBezier(kind) : null;
      return p ? cubicBezierEase(p, x) : x * x * (3 - 2 * x);
    }
  }
}

export function evalProp(keys: TransformKeyframe[], prop: string, local: number): number | null {
  const ks = keys.filter((k) => k.prop === prop).sort((a, b) => a.frame - b.frame);
  if (ks.length === 0) return null;
  if (local <= ks[0].frame) return ks[0].value;
  for (let i = 0; i + 1 < ks.length; i += 1) {
    const a = ks[i];
    const b = ks[i + 1];
    if (local < b.frame) {
      const t = ease(a.easing ?? "ease", (local - a.frame) / Math.max(1, b.frame - a.frame));
      return a.value + (b.value - a.value) * t;
    }
  }
  return ks[ks.length - 1].value;
}

/** 片段内第 `local` 帧的实际变换（不含关键帧） */
export function evalTransform(t: ClipTransform, local: number): ClipTransform {
  const keys = t.keyframes ?? [];
  const out: ClipTransform = { ...t, keyframes: undefined };
  if (keys.length === 0) return out;
  const x = evalProp(keys, "x", local);
  const y = evalProp(keys, "y", local);
  const s = evalProp(keys, "scale", local);
  const r = evalProp(keys, "rotation", local);
  const o = evalProp(keys, "opacity", local);
  if (x !== null) out.x = x;
  if (y !== null) out.y = y;
  if (s !== null) {
    out.scaleX = s;
    out.scaleY = s;
  }
  if (r !== null) out.rotation = r;
  if (o !== null) out.opacity = Math.max(0, Math.min(1, o));
  return out;
}

/** 在片段内 `at` 帧拆分：两侧在拆分点补当前值关键帧，保证画面连续 */
export function splitTransform(t: ClipTransform, at: number): [ClipTransform, ClipTransform] {
  const keys = t.keyframes ?? [];
  if (keys.length === 0) return [t, t];
  const left: TransformKeyframe[] = [];
  const right: TransformKeyframe[] = [];
  for (const prop of KEYFRAME_PROPS) {
    const v = evalProp(keys, prop, at);
    if (v === null) continue;
    const own = keys.filter((k) => k.prop === prop);
    const easing = own.filter((k) => k.frame <= at).sort((a, b) => b.frame - a.frame)[0]?.easing ?? "ease";
    for (const k of own) {
      if (k.frame < at) left.push(k);
      else if (k.frame > at) right.push({ ...k, frame: k.frame - at });
    }
    if (prop === "speed") {
      // 速度曲线：切点所在段按原曲线每 4 帧采样成线性关键帧，保持形状与积分（源内容不重不漏）
      const prev = own.filter((k) => k.frame < at).reduce((m, k) => Math.max(m, k.frame), -Infinity);
      const next = own.filter((k) => k.frame > at).reduce((m, k) => Math.min(m, k.frame), Infinity);
      const lastLeft = left.filter((k) => k.prop === prop).sort((a, b) => b.frame - a.frame)[0];
      if (lastLeft && lastLeft.easing !== "hold") lastLeft.easing = "linear";
      if (Number.isFinite(prev)) {
        for (let f = prev + 4; f < at; f += 4) left.push({ frame: f, prop, value: evalProp(keys, prop, f) ?? v, easing: "linear" });
      }
      if (Number.isFinite(next)) {
        for (let f = at + 4; f < next; f += 4) right.push({ frame: f - at, prop, value: evalProp(keys, prop, f) ?? v, easing: "linear" });
      }
      left.push({ frame: at, prop, value: v, easing: "linear" });
      right.push({ frame: 0, prop, value: v, easing: Number.isFinite(next) ? "linear" : easing });
      continue;
    }
    left.push({ frame: at, prop, value: v, easing });
    right.push({ frame: 0, prop, value: v, easing });
  }
  return [
    { ...t, keyframes: left },
    { ...t, keyframes: right },
  ];
}

/** 片段开头被裁掉 delta 帧时，关键帧跟随内容平移 */
export function shiftTransform(t: ClipTransform, delta: number): ClipTransform {
  if (!t.keyframes?.length || delta === 0) return t;
  return { ...t, keyframes: t.keyframes.map((k) => ({ ...k, frame: k.frame - delta })) };
}

export function applyZoomPreset(
  base: ClipTransform,
  preset: string,
  durationFrames: number,
  amount: number,
  anchor: [number, number] = DEFAULT_ZOOM_ANCHOR
): ClipTransform {
  const keyframes = (base.keyframes ?? []).filter((k) => !["x", "y", "scale"].includes(k.prop));
  const out: ClipTransform = { ...base, keyframes };
  const baseScale = (base.scaleX + base.scaleY) / 2;
  const atZoom = (k: number) => ({
    x: base.x + 100 * (anchor[0] - 0.5) * (1 - k),
    y: base.y + 100 * (anchor[1] - 0.5) * (1 - k),
    s: baseScale * k,
  });
  const last = Math.max(1, durationFrames - 1);
  const k = 1 + Math.max(0, Math.min(1, amount));
  const anim = (f0: number, k0: number, f1: number, k1: number, easing: string) => {
    const a = atZoom(k0);
    const b = atZoom(k1);
    for (const [prop, v0, v1] of [
      ["x", a.x, b.x],
      ["y", a.y, b.y],
      ["scale", a.s, b.s],
    ] as const) {
      keyframes.push({ frame: f0, prop, value: v0, easing }, { frame: f1, prop, value: v1, easing });
    }
  };
  switch (preset) {
    case "punch-in": {
      const z = atZoom(k);
      return { ...out, x: z.x, y: z.y, scaleX: z.s, scaleY: z.s };
    }
    case "slow-zoom-in":
      anim(0, 1, last, k, "ease");
      return out;
    case "slow-zoom-out":
      anim(0, k, last, 1, "ease");
      return out;
    case "push-in-fast":
      anim(0, 1, Math.min(8, last), k, "ease-out");
      return out;
    default:
      return { ...out, x: 0, y: 0, scaleX: 1, scaleY: 1 };
  }
}

/** 口播轨跳剪处交替推近：每遇到一个跳剪切换一次「推近 / 原尺寸」，源连续的原地切分沿用前一段 */
export function planJumpCutZoom(tl: Timeline, trackId: string, preset: string): { id: string; preset: string }[] {
  const clips = tl.items
    .filter((i) => i.trackId === trackId && !i.disabled && (i.kind === "video" || i.kind === "image"))
    .sort((a, b) => a.startFrame - b.startFrame);
  let zoomed = false;
  let prev: TimelineItem | null = null;
  const plan: { id: string; preset: string }[] = [];
  for (const c of clips) {
    if (prev) {
      const prevOut = prev.srcInFrame + prev.durationInFrames * prev.playbackRate;
      const continuous =
        prev.sourceAssetId === c.sourceAssetId &&
        prev.startFrame + prev.durationInFrames === c.startFrame &&
        Math.abs(prevOut - c.srcInFrame) < 1;
      if (!continuous) zoomed = !zoomed;
    }
    plan.push({ id: c.id, preset: zoomed ? preset : "reset" });
    prev = c;
  }
  return plan;
}

// ---------------------------------------------------------------------------
// 手动关键帧编辑（属性面板 ◆ 打点、自动打点、时间轴上拖动关键帧）
// ---------------------------------------------------------------------------

export type KeyframeProp = (typeof KEYFRAME_PROPS)[number];
export const KEYFRAME_EASINGS: { value: string; label: string }[] = [
  { value: "ease", label: "缓入缓出" },
  { value: "linear", label: "线性" },
  { value: "ease-out", label: "缓出" },
  { value: "cubic-bezier(0.42,0,1,1)", label: "缓入" },
  { value: "cubic-bezier(0.34,1.56,0.64,1)", label: "回弹" },
  { value: "hold", label: "定格" },
];

/** 片段内第 local 帧的调色（亮度 / 对比度 / 饱和度关键帧已求值） */
export function evalFilters(item: TimelineItem, local: number): ClipFilters {
  const keys = item.transform.keyframes ?? [];
  if (keys.length === 0) return item.filters;
  const out = { ...item.filters };
  const b = evalProp(keys, "brightness", local);
  const c = evalProp(keys, "contrast", local);
  const sat = evalProp(keys, "saturation", local);
  if (b !== null) out.brightness = Math.max(0, b);
  if (c !== null) out.contrast = Math.max(0, c);
  if (sat !== null) out.saturation = Math.max(0, sat);
  return out;
}

/** 静态（无动画时）的属性值 */
export function staticValue(item: TimelineItem, prop: KeyframeProp): number {
  const t = item.transform;
  switch (prop) {
    case "x":
      return t.x;
    case "y":
      return t.y;
    case "scale":
      return t.scaleX;
    case "rotation":
      return t.rotation;
    case "opacity":
      return t.opacity;
    case "brightness":
      return item.filters.brightness;
    case "contrast":
      return item.filters.contrast;
    case "saturation":
      return item.filters.saturation;
    case "volume":
      return item.volume;
    case "speed":
      return 1;
  }
}

function withStatic(item: TimelineItem, prop: KeyframeProp, v: number): TimelineItem {
  const t = item.transform;
  switch (prop) {
    case "x":
      return { ...item, transform: { ...t, x: v } };
    case "y":
      return { ...item, transform: { ...t, y: v } };
    case "scale":
      return { ...item, transform: { ...t, scaleX: v, scaleY: v } };
    case "rotation":
      return { ...item, transform: { ...t, rotation: v } };
    case "opacity":
      return { ...item, transform: { ...t, opacity: v } };
    case "brightness":
    case "contrast":
    case "saturation":
      return { ...item, filters: { ...item.filters, [prop]: v } };
    case "volume":
      return { ...item, volume: v };
    case "speed":
      return item;
  }
}

function withKeys(item: TimelineItem, keyframes: TransformKeyframe[]): TimelineItem {
  return { ...item, transform: { ...item.transform, keyframes } };
}

/** 关键帧编辑只会改动这三个字段：交给 item.update 的补丁 */
export function keyframePatch(item: TimelineItem): Pick<TimelineItem, "transform" | "filters" | "volume"> {
  return { transform: item.transform, filters: item.filters, volume: item.volume };
}

const sameFrame = (a: number, b: number) => Math.round(a) === Math.round(b);

export function isAnimated(item: TimelineItem, prop: KeyframeProp): boolean {
  return (item.transform.keyframes ?? []).some((k) => k.prop === prop);
}

/** 片段内第 local 帧上该属性的关键帧 */
export function keyframeAt(item: TimelineItem, prop: KeyframeProp, local: number): TransformKeyframe | undefined {
  return (item.transform.keyframes ?? []).find((k) => k.prop === prop && sameFrame(k.frame, local));
}

/** 第 local 帧上该属性的实际值（有动画时按关键帧求值） */
export function valueAt(item: TimelineItem, prop: KeyframeProp, local: number): number {
  return evalProp(item.transform.keyframes ?? [], prop, local) ?? staticValue(item, prop);
}

/**
 * 设置属性值：该属性已有动画时在 local 帧打点（已有关键帧则更新），否则改静态值。
 * 属性面板滑杆与画布拖拽都走这里，保证有动画的属性「改了就生效」。
 */
export function setPropValue(item: TimelineItem, prop: KeyframeProp, value: number, local: number): TimelineItem {
  if (!isAnimated(item, prop)) return withStatic(item, prop, value);
  const frame = Math.max(0, Math.round(local));
  const keys = item.transform.keyframes ?? [];
  const existing = keyframeAt(item, prop, frame);
  if (existing) return withKeys(item, keys.map((k) => (k === existing ? { ...k, value } : k)));
  // 新关键帧沿用前一个关键帧的缓动
  const prev = keys.filter((k) => k.prop === prop && k.frame < frame).sort((a, b) => b.frame - a.frame)[0];
  return withKeys(item, [...keys, { frame, prop, value, easing: prev?.easing ?? "ease" }]);
}

/** ◆ 按钮：local 帧有关键帧则删除，否则以当前值打点（删掉最后一个关键帧时把当前值留作静态值，画面不跳） */
export function toggleKeyframe(item: TimelineItem, prop: KeyframeProp, local: number): TimelineItem {
  const frame = Math.max(0, Math.round(local));
  const current = valueAt(item, prop, frame);
  const existing = keyframeAt(item, prop, frame);
  const keys = item.transform.keyframes ?? [];
  if (existing) {
    const rest = keys.filter((k) => k !== existing);
    const next = withKeys(item, rest);
    return rest.some((k) => k.prop === prop) ? next : withStatic(next, prop, current);
  }
  return withKeys(item, [...keys, { frame, prop, value: current, easing: "ease" }]);
}

/** 清除某属性的全部关键帧，保留 local 帧的值作为静态值 */
export function clearPropAnimation(item: TimelineItem, prop: KeyframeProp, local: number): TimelineItem {
  if (!isAnimated(item, prop)) return item;
  const current = valueAt(item, prop, local);
  return withStatic(withKeys(item, (item.transform.keyframes ?? []).filter((k) => k.prop !== prop)), prop, current);
}

/** 设置 local 帧上关键帧的缓动（影响到下一个关键帧之间的过渡） */
export function setKeyframeEasing(item: TimelineItem, prop: KeyframeProp, local: number, easing: string): TimelineItem {
  const existing = keyframeAt(item, prop, local);
  if (!existing) return item;
  return withKeys(item, (item.transform.keyframes ?? []).map((k) => (k === existing ? { ...k, easing } : k)));
}

/** 上一个 / 下一个关键帧所在帧（prop 省略时看全部属性） */
export function adjacentKeyframe(item: TimelineItem, local: number, dir: -1 | 1, prop?: KeyframeProp): number | null {
  const frames = (item.transform.keyframes ?? []).filter((k) => !prop || k.prop === prop).map((k) => Math.round(k.frame));
  const cand = dir > 0 ? frames.filter((f) => f > local) : frames.filter((f) => f < local);
  if (cand.length === 0) return null;
  return dir > 0 ? Math.min(...cand) : Math.max(...cand);
}

/** 片段上所有有关键帧的帧（时间轴上画菱形） */
export function keyframeFrames(t: ClipTransform): number[] {
  return Array.from(new Set((t.keyframes ?? []).map((k) => Math.round(k.frame)))).sort((a, b) => a - b);
}

/**
 * 批量移动关键帧：frames 上所有属性的关键帧整体平移 delta 帧（整体受片段范围约束，保持相对间隔），
 * 覆盖目标位置上已有的同属性关键帧。返回新变换与实际位移。
 */
export function moveKeyframeFrames(
  t: ClipTransform,
  frames: number[],
  delta: number,
  duration: number
): { transform: ClipTransform; delta: number } {
  const set = new Set(frames.map((f) => Math.round(f)));
  if (set.size === 0 || Math.round(delta) === 0) return { transform: t, delta: 0 };
  const min = Math.min(...set);
  const max = Math.max(...set);
  const d = Math.max(-min, Math.min(Math.max(0, duration - 1) - max, Math.round(delta)));
  if (d === 0) return { transform: t, delta: 0 };
  const keys = t.keyframes ?? [];
  const moving = keys.filter((k) => set.has(Math.round(k.frame)));
  const targets = new Set(moving.map((k) => `${k.prop}@${Math.round(k.frame) + d}`));
  const rest = keys.filter((k) => !set.has(Math.round(k.frame)) && !targets.has(`${k.prop}@${Math.round(k.frame)}`));
  return { transform: { ...t, keyframes: [...rest, ...moving.map((k) => ({ ...k, frame: Math.round(k.frame) + d }))] }, delta: d };
}

/** 拖动时间轴上的关键帧：把 from 帧上所有属性的关键帧移到 to 帧（覆盖 to 帧上已有的同属性关键帧） */
export function moveKeyframesAt(t: ClipTransform, from: number, to: number, duration: number): ClipTransform {
  const target = Math.max(0, Math.min(Math.max(0, duration - 1), Math.round(to)));
  if (sameFrame(from, target)) return t;
  const keys = t.keyframes ?? [];
  const moving = keys.filter((k) => sameFrame(k.frame, from));
  if (moving.length === 0) return t;
  const movingProps = new Set(moving.map((k) => k.prop));
  const rest = keys.filter((k) => !sameFrame(k.frame, from) && !(sameFrame(k.frame, target) && movingProps.has(k.prop)));
  return { ...t, keyframes: [...rest, ...moving.map((k) => ({ ...k, frame: target }))] };
}
