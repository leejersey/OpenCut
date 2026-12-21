/** 导出预设：分辨率按长边定义（保持时间轴画面比例，竖屏工程导出竖屏），帧率 / 码率可跟随工程或指定 */

export interface ExportSettings {
  audioOnly: boolean;
  audioFormat: "m4a" | "wav";
  /** 输出长边像素；null = 工程原始尺寸 */
  longSide: number | null;
  /** null = 跟随工程帧率 */
  fps: number | null;
  /** null = 按分辨率与帧率自动 */
  bitrateMbps: number | null;
  useHw: boolean;
}

export interface ExportPreset {
  id: string;
  name: string;
  settings: ExportSettings;
  builtin?: boolean;
}

const video = (longSide: number | null, bitrateMbps: number | null = null): ExportSettings => ({
  audioOnly: false,
  audioFormat: "m4a",
  longSide,
  fps: null,
  bitrateMbps,
  useHw: true,
});

export const BUILTIN_PRESETS: ExportPreset[] = [
  { id: "hd", name: "高清 1080p（推荐）", settings: video(1920), builtin: true },
  { id: "4k", name: "4K 超清", settings: video(3840), builtin: true },
  { id: "source", name: "工程原始尺寸", settings: video(null), builtin: true },
  { id: "fast", name: "720p 快速分享", settings: video(1280, 4), builtin: true },
  { id: "audio-m4a", name: "仅音频 M4A", settings: { ...video(null), audioOnly: true, audioFormat: "m4a" }, builtin: true },
  { id: "audio-wav", name: "仅音频 WAV（无损）", settings: { ...video(null), audioOnly: true, audioFormat: "wav" }, builtin: true },
];

export const RESOLUTION_OPTIONS: Array<{ value: number | null; label: string }> = [
  { value: null, label: "工程原始尺寸" },
  { value: 3840, label: "4K（长边 3840）" },
  { value: 2560, label: "2K（长边 2560）" },
  { value: 1920, label: "1080p（长边 1920）" },
  { value: 1280, label: "720p（长边 1280）" },
  { value: 854, label: "480p（长边 854）" },
];
export const FPS_OPTIONS: Array<number | null> = [null, 24, 25, 30, 50, 60];
export const BITRATE_OPTIONS: Array<number | null> = [null, 4, 8, 16, 24, 40, 80];

const even = (v: number) => Math.max(2, Math.round(v / 2) * 2);

/** 输出尺寸；null 表示工程原始尺寸 */
export function exportDims(s: ExportSettings, tlW: number, tlH: number): { width: number; height: number } | null {
  if (s.longSide === null) return null;
  const scale = s.longSide / Math.max(tlW, tlH, 1);
  return { width: even(tlW * scale), height: even(tlH * scale) };
}

export function outputExtension(s: ExportSettings): "mp4" | "m4a" | "wav" {
  return s.audioOnly ? s.audioFormat : "mp4";
}

/** 一句话描述，用于预设下方的说明 */
export function describeSettings(s: ExportSettings, tlW: number, tlH: number, tlFps: number): string {
  if (s.audioOnly) return s.audioFormat === "wav" ? "只导出声音 · WAV 无损" : "只导出声音 · AAC 256kbps";
  const dims = exportDims(s, tlW, tlH) ?? { width: tlW, height: tlH };
  const fps = s.fps ?? tlFps;
  const kbps = s.bitrateMbps ? s.bitrateMbps * 1000 : Math.max(4000, Math.round((dims.width * dims.height * fps * 0.12) / 1000));
  const upscale = dims.width > tlW || dims.height > tlH ? " · 高于工程分辨率（放大）" : "";
  return `${dims.width}×${dims.height} · ${fps}fps · ${(kbps / 1000).toFixed(1)}Mbps${s.bitrateMbps ? "" : "（自动）"} · ${s.useHw ? "硬件编码" : "软件编码"}${upscale}`;
}

const USER_KEY = "opencut.exportPresets";

export function loadUserPresets(storage: Pick<Storage, "getItem"> | null = typeof localStorage === "undefined" ? null : localStorage): ExportPreset[] {
  try {
    const raw = storage?.getItem(USER_KEY);
    const list = raw ? (JSON.parse(raw) as ExportPreset[]) : [];
    return Array.isArray(list) ? list.filter((p) => p && p.id && p.settings) : [];
  } catch {
    return [];
  }
}

export function saveUserPresets(list: ExportPreset[], storage: Pick<Storage, "setItem"> | null = typeof localStorage === "undefined" ? null : localStorage): void {
  storage?.setItem(USER_KEY, JSON.stringify(list.map((p) => ({ id: p.id, name: p.name, settings: p.settings }))));
}
