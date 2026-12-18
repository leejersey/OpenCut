import type { ClipTransform, Timeline, TimelineItem, TransformKeyframe } from "./types.ts";

/** 镜像 Rust `opencut_core::keyframes`：关键帧求值、拆分、平移与镜头缩放预设 */

export const KEYFRAME_PROPS = ["x", "y", "scale", "rotation", "opacity"] as const;

export const ZOOM_PRESETS: { value: string; label: string; amount: number }[] = [
  { value: "punch-in", label: "推近", amount: 0.12 },
  { value: "slow-zoom-in", label: "缓推", amount: 0.08 },
  { value: "slow-zoom-out", label: "缓拉", amount: 0.08 },
  { value: "push-in-fast", label: "强调推近", amount: 0.15 },
  { value: "reset", label: "复位", amount: 0 },
];

/** 人脸常在画面上中部 */
export const DEFAULT_ZOOM_ANCHOR: [number, number] = [0.5, 0.42];

function ease(kind: string, t: number): number {
  const x = Math.max(0, Math.min(1, t));
  switch (kind) {
    case "linear":
      return x;
    case "hold":
      return 0;
    case "ease-out":
      return 1 - (1 - x) * (1 - x);
    default:
      return x * x * (3 - 2 * x);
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
  { value: "hold", label: "定格" },
];

/** 静态（无动画时）的属性值 */
export function staticValue(t: ClipTransform, prop: KeyframeProp): number {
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
  }
}

function withStatic(t: ClipTransform, prop: KeyframeProp, v: number): ClipTransform {
  switch (prop) {
    case "x":
      return { ...t, x: v };
    case "y":
      return { ...t, y: v };
    case "scale":
      return { ...t, scaleX: v, scaleY: v };
    case "rotation":
      return { ...t, rotation: v };
    case "opacity":
      return { ...t, opacity: v };
  }
}

const sameFrame = (a: number, b: number) => Math.round(a) === Math.round(b);

export function isAnimated(t: ClipTransform, prop: KeyframeProp): boolean {
  return (t.keyframes ?? []).some((k) => k.prop === prop);
}

/** 片段内第 local 帧上该属性的关键帧 */
export function keyframeAt(t: ClipTransform, prop: KeyframeProp, local: number): TransformKeyframe | undefined {
  return (t.keyframes ?? []).find((k) => k.prop === prop && sameFrame(k.frame, local));
}

/** 第 local 帧上该属性的实际值（有动画时按关键帧求值） */
export function valueAt(t: ClipTransform, prop: KeyframeProp, local: number): number {
  return evalProp(t.keyframes ?? [], prop, local) ?? staticValue(t, prop);
}

/**
 * 设置属性值：该属性已有动画时在 local 帧打点（已有关键帧则更新），否则改静态值。
 * 属性面板滑杆与画布拖拽都走这里，保证有动画的属性「改了就生效」。
 */
export function setPropValue(t: ClipTransform, prop: KeyframeProp, value: number, local: number): ClipTransform {
  if (!isAnimated(t, prop)) return withStatic(t, prop, value);
  const frame = Math.max(0, Math.round(local));
  const keys = t.keyframes ?? [];
  const existing = keyframeAt(t, prop, frame);
  if (existing) {
    return { ...t, keyframes: keys.map((k) => (k === existing ? { ...k, value } : k)) };
  }
  // 新关键帧沿用前一个关键帧的缓动
  const prev = keys
    .filter((k) => k.prop === prop && k.frame < frame)
    .sort((a, b) => b.frame - a.frame)[0];
  return { ...t, keyframes: [...keys, { frame, prop, value, easing: prev?.easing ?? "ease" }] };
}

/** ◆ 按钮：local 帧有关键帧则删除，否则以当前值打点（删掉最后一个关键帧时把当前值留作静态值，画面不跳） */
export function toggleKeyframe(t: ClipTransform, prop: KeyframeProp, local: number): ClipTransform {
  const frame = Math.max(0, Math.round(local));
  const current = valueAt(t, prop, frame);
  const existing = keyframeAt(t, prop, frame);
  const keys = t.keyframes ?? [];
  if (existing) {
    const rest = keys.filter((k) => k !== existing);
    const next = { ...t, keyframes: rest };
    return rest.some((k) => k.prop === prop) ? next : withStatic(next, prop, current);
  }
  return { ...t, keyframes: [...keys, { frame, prop, value: current, easing: "ease" }] };
}

/** 清除某属性的全部关键帧，保留 local 帧的值作为静态值 */
export function clearPropAnimation(t: ClipTransform, prop: KeyframeProp, local: number): ClipTransform {
  if (!isAnimated(t, prop)) return t;
  const current = valueAt(t, prop, local);
  return withStatic({ ...t, keyframes: (t.keyframes ?? []).filter((k) => k.prop !== prop) }, prop, current);
}

/** 设置 local 帧上关键帧的缓动（影响到下一个关键帧之间的过渡） */
export function setKeyframeEasing(t: ClipTransform, prop: KeyframeProp, local: number, easing: string): ClipTransform {
  const existing = keyframeAt(t, prop, local);
  if (!existing) return t;
  return { ...t, keyframes: (t.keyframes ?? []).map((k) => (k === existing ? { ...k, easing } : k)) };
}

/** 上一个 / 下一个关键帧所在帧（prop 省略时看全部属性） */
export function adjacentKeyframe(
  t: ClipTransform,
  local: number,
  dir: -1 | 1,
  prop?: KeyframeProp
): number | null {
  const frames = (t.keyframes ?? [])
    .filter((k) => !prop || k.prop === prop)
    .map((k) => Math.round(k.frame));
  const cand = dir > 0 ? frames.filter((f) => f > local) : frames.filter((f) => f < local);
  if (cand.length === 0) return null;
  return dir > 0 ? Math.min(...cand) : Math.max(...cand);
}

/** 片段上所有有关键帧的帧（时间轴上画菱形） */
export function keyframeFrames(t: ClipTransform): number[] {
  return Array.from(new Set((t.keyframes ?? []).map((k) => Math.round(k.frame)))).sort((a, b) => a - b);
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
