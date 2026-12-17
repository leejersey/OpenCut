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
