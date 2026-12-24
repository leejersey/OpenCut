import type { CaptionStyle, Timeline } from "./types.ts";

/** 镜像 Rust `opencut_core::captions` 的字幕样式预设 */
export const CAPTION_PRESETS: { value: string; label: string }[] = [
  { value: "clean", label: "简洁描边" },
  { value: "boxed", label: "底框" },
  { value: "bold-yellow", label: "醒目黄字" },
  { value: "minimal", label: "极简" },
  { value: "big-center", label: "短视频大字" },
];

const BASE: CaptionStyle = {
  preset: "boxed",
  fontScale: 0.058,
  color: "#FFFFFF",
  strokeColor: "#000000",
  strokeWidth: 0,
  background: null,
  bold: true,
  shadow: true,
  positionY: 0.86,
  maxWidth: 0.84,
};

/** 竖屏画布更窄：同样按画面高度取字号会把一句话折成三行，字号按比例收小（与 Rust 一致） */
const PORTRAIT_FONT_RATIO = 0.7;
/** 竖屏默认位置上移：抖音等平台的账号、文案会盖住画面最下面约五分之一 */
const PORTRAIT_POSITION_Y = 0.74;

/** 按画布横竖取预设 */
export function captionPresetFor(name: string, portrait: boolean): CaptionStyle {
  const style = captionPreset(name);
  return portrait ? { ...style, fontScale: style.fontScale * PORTRAIT_FONT_RATIO, positionY: Math.min(style.positionY, PORTRAIT_POSITION_Y) } : style;
}

/** 画布横竖变化时换成对应的默认字号与位置；手动改过的不动 */
export function followOrientation(style: CaptionStyle, wasPortrait: boolean, portrait: boolean): CaptionStyle {
  const was = captionPresetFor(style.preset, wasPortrait);
  const now = captionPresetFor(style.preset, portrait);
  const same = (a: number, b: number) => Math.abs(a - b) < 0.0005;
  return {
    ...style,
    fontScale: same(style.fontScale, was.fontScale) ? now.fontScale : style.fontScale,
    positionY: same(style.positionY, was.positionY) ? now.positionY : style.positionY,
  };
}

export function captionPreset(name: string): CaptionStyle {
  switch (name) {
    case "clean":
      return { ...BASE, preset: name, strokeWidth: 0.12 };
    case "bold-yellow":
      return { ...BASE, preset: name, color: "#FFD400", strokeWidth: 0.14 };
    case "minimal":
      return { ...BASE, preset: name, fontScale: 0.046, bold: false };
    case "big-center":
      return { ...BASE, preset: name, fontScale: 0.07, strokeWidth: 0.14, positionY: 0.72 };
    default:
      return { ...BASE, preset: "boxed", background: "#080A10B2" };
  }
}

/** 时间轴字幕样式（旧工程缺省时取「底框」，与原外观一致） */
export function captionStyleOf(tl: Timeline): CaptionStyle {
  return tl.captionStyle ?? captionPreset("boxed");
}

/** #RRGGBB / #RRGGBBAA → CSS rgba() */
export function hexToCss(hex: string | null | undefined, fallback = "transparent"): string {
  const h = (hex ?? "").replace("#", "");
  if (h.length !== 6 && h.length !== 8) return fallback;
  const n = (i: number) => parseInt(h.slice(i, i + 2), 16);
  const a = h.length === 8 ? n(6) / 255 : 1;
  return `rgba(${n(0)}, ${n(2)}, ${n(4)}, ${a.toFixed(3)})`;
}

/**
 * 后备样式：没有桌面引擎（纯网页）或画图失败时才用，正常预览直接显示导出同款的文字图。
 * 字号按画布实际高度换算；外描边用一圈 text-shadow 模拟（与光栅化的圆形膨胀一致）
 */
export function captionCss(style: CaptionStyle, canvasHeightPx: number): Record<string, string | number> {
  const fontPx = Math.max(8, canvasHeightPx * style.fontScale);
  const strokePx = style.strokeWidth * fontPx;
  const shadows: string[] = [];
  if (strokePx > 0.2) {
    const stroke = hexToCss(style.strokeColor, "#000");
    const steps = 16;
    for (let i = 0; i < steps; i += 1) {
      const a = (i / steps) * Math.PI * 2;
      shadows.push(`${(Math.cos(a) * strokePx).toFixed(2)}px ${(Math.sin(a) * strokePx).toFixed(2)}px 0 ${stroke}`);
    }
  }
  if (style.shadow) {
    const off = Math.max(1, fontPx * 0.04);
    shadows.push(`${off.toFixed(1)}px ${off.toFixed(1)}px 0 rgba(0, 0, 0, 0.5)`);
  }
  return {
    top: `${(style.positionY * 100).toFixed(2)}%`,
    bottom: "auto",
    boxSizing: "content-box",
    transform: "translateY(-50%)",
    maxWidth: `${(style.maxWidth * 100).toFixed(1)}%`,
    fontFamily: '"PingFang SC", "Hiragino Sans GB", "Heiti SC", "Microsoft YaHei", -apple-system, BlinkMacSystemFont, sans-serif',
    fontSize: `${fontPx.toFixed(1)}px`,
    lineHeight: 1.32,
    fontWeight: style.bold ? 700 : 400,
    color: hexToCss(style.color, "#fff"),
    background: style.background ? hexToCss(style.background) : "transparent",
    padding: style.background ? "0.28em 0.55em" : "0",
    borderRadius: style.background ? "0.2em" : "0",
    textShadow: shadows.length ? shadows.join(", ") : "none",
    textAlign: "center",
    whiteSpace: "pre-wrap",
  };
}
