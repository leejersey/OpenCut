import type { ClipTransform } from "./types.ts";

/** 单边最多裁掉的比例（再多就只剩一条线） */
export const MAX_CROP = 0.49;

export function cropBox(t: ClipTransform): [number, number, number, number] {
  const c = (v: number | undefined) => Math.max(0, Math.min(MAX_CROP, v ?? 0));
  return [c(t.cropLeft), c(t.cropTop), 1 - c(t.cropRight), 1 - c(t.cropBottom)];
}

export function hasCrop(t: ClipTransform): boolean {
  return Boolean(t.cropLeft || t.cropTop || t.cropRight || t.cropBottom);
}

/**
 * 预览里的 <video>/<img> 铺满画布并 object-fit: contain：把「相对素材画面」的裁剪换算成相对元素盒子的
 * CSS clip-path: inset(上 右 下 左)（与 Rust 合成器 content_crop_rect 同一换算）。无裁剪返回 null。
 */
export function cropClipPath(
  t: ClipTransform,
  srcW: number | null | undefined,
  srcH: number | null | undefined,
  canvasW: number,
  canvasH: number
): string | null {
  if (!hasCrop(t)) return null;
  const canvasAspect = Math.max(1, canvasW) / Math.max(1, canvasH);
  const srcAspect = srcW && srcH ? srcW / srcH : canvasAspect;
  let cx0 = 0;
  let cy0 = 0;
  let cw = 1;
  let ch = 1;
  if (srcAspect > canvasAspect) {
    ch = canvasAspect / srcAspect;
    cy0 = (1 - ch) / 2;
  } else {
    cw = srcAspect / canvasAspect;
    cx0 = (1 - cw) / 2;
  }
  const [l, top, r, b] = cropBox(t);
  const pct = (v: number) => `${(v * 100).toFixed(3)}%`;
  return `inset(${pct(cy0 + top * ch)} ${pct(1 - (cx0 + r * cw))} ${pct(1 - (cy0 + b * ch))} ${pct(cx0 + l * cw)})`;
}
