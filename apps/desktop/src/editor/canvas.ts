import type { MediaAsset, Timeline } from "./types.ts";

/** 画幅选项（宽 : 高） */
export const CANVAS_ASPECTS: Array<{ id: string; w: number; h: number; label: string }> = [
  { id: "9:16", w: 9, h: 16, label: "9:16 抖音" },
  { id: "3:4", w: 3, h: 4, label: "3:4 小红书" },
  { id: "4:5", w: 4, h: 5, label: "4:5 竖屏" },
  { id: "1:1", w: 1, h: 1, label: "1:1 方形" },
  { id: "16:9", w: 16, h: 9, label: "16:9 横屏" },
];

const even = (v: number) => Math.round(v / 2) * 2;

/** 当前画布对应的画幅；不是常用比例时返回 null */
export function aspectOf(width: number, height: number): string | null {
  return CANVAS_ASPECTS.find((a) => Math.abs(width / height / (a.w / a.h) - 1) < 0.01)?.id ?? null;
}

/** 换画幅后的画布尺寸：短边不变（1080p 工程仍是 1080p） */
export function canvasSizeFor(aspect: string, width: number, height: number): { width: number; height: number } | null {
  const a = CANVAS_ASPECTS.find((x) => x.id === aspect);
  if (!a) return null;
  const short = Math.min(width, height);
  const unit = short / Math.min(a.w, a.h);
  return { width: even(a.w * unit), height: even(a.h * unit) };
}

/** 画面以竖拍为主却用着横屏画布：两侧全是黑边，字幕还会伸到黑边里 */
export function portraitInLandscape(tl: Timeline, assets: MediaAsset[]): boolean {
  if (tl.width <= tl.height) return false;
  const size = new Map(assets.map((a) => [a.id, a]));
  let portrait = 0;
  let total = 0;
  for (const i of tl.items) {
    const a = i.kind === "video" && !i.disabled ? size.get(i.sourceAssetId ?? "") : undefined;
    if (!a?.width || !a.height) continue;
    total += i.durationInFrames;
    if (a.height > a.width) portrait += i.durationInFrames;
  }
  return total > 0 && portrait * 2 > total;
}
