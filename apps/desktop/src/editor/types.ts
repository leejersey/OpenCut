export const PROJECT_DOC_VERSION = 3;

export type TrackKind = "video" | "audio" | "caption";
export type MediaKind = "video" | "audio" | "image" | "motion-graphic" | "subtitle";
export type ClipKind =
  | "video"
  | "audio"
  | "image"
  | "text"
  | "solid"
  | "motion-graphic"
  | "sequence";

export interface ProjectSummary {
  id: string;
  name: string;
  revision: number;
  updatedAt: string;
  timelineCount: number;
  assetCount: number;
}

export interface TrackFlags {
  kind: TrackKind;
  hidden: boolean;
  muted: boolean;
  locked: boolean;
  collapsed: boolean;
  /** 自动闪避：其他轨道有人声时压低本轨（背景音乐轨） */
  ducking?: boolean;
  /** 闪避深度 dB，默认 -12 */
  duckingDb?: number;
  /** 字幕轨：上面的文字使用时间轴的字幕样式（C1 固定如此，不看这个标记） */
  captions?: boolean;
}

/** 这条轨道上的文字使用时间轴的字幕样式（与引擎 tracks::uses_caption_style 一致） */
export const usesCaptionStyle = (tl: { tracks: Record<string, TrackFlags> }, trackId: string): boolean =>
  trackId === "C1" || Boolean(tl.tracks[trackId]?.captions);

export interface MediaAsset {
  id: string;
  kind: MediaKind;
  name: string;
  src: string;
  originalFilePath?: string | null;
  durationSec?: number | null;
  width?: number | null;
  height?: number | null;
  fps?: number | null;
  sourceContentHash?: string | null;
}

export interface TransformKeyframe {
  /** 相对片段开头的帧号 */
  frame: number;
  /** x | y | scale | rotation | opacity */
  prop: string;
  value: number;
  /** linear | ease | ease-out | hold */
  easing?: string;
}

export interface ClipTransform {
  x: number;
  y: number;
  scaleX: number;
  scaleY: number;
  rotation: number;
  opacity: number;
  /** 变换关键帧（推拉缩放等动画），为空表示静态 */
  keyframes?: TransformKeyframe[];
  /** 裁剪：从素材画面四边裁掉的比例（0~0.49），裁掉部分透明，画面位置与缩放不变 */
  cropLeft?: number;
  cropTop?: number;
  cropRight?: number;
  cropBottom?: number;
}

export interface ClipFilters {
  brightness: number;
  contrast: number;
  saturation: number;
  blur: number;
  /** 3D LUT（.cube）本地路径 */
  lutPath?: string | null;
  /** LUT 混合强度 0~1，默认 1 */
  lutStrength?: number;
}

export interface TimelineItem {
  id: string;
  kind: ClipKind;
  trackId: string;
  startFrame: number;
  durationInFrames: number;
  srcInFrame: number;
  playbackRate: number;
  sourceAssetId?: string | null;
  text?: string | null;
  transform: ClipTransform;
  filters: ClipFilters;
  volume: number;
  fadeInFrames: number;
  fadeOutFrames: number;
  disabled?: boolean;
  label?: string | null;
  /** 关联组：同组片段（视频与分离出的音频）一起移动 / 分割 / 删除 */
  linkGroup?: string | null;
  /** 视频原声已分离到音频轨，视频自身不再出声 */
  audioDetached?: boolean;
  /** 变速时保持原音调（缺省 = 保持；false = 随倍速变调） */
  preservePitch?: boolean;
  /** 倒放片段：原素材与源区间（取消倒放时恢复） */
  reversedFrom?: { assetId: string; srcInFrame: number; srcLengthFrames: number } | null;
  /** 自动生成的字幕：来源素材与识别原文（文字改过即视为人工校对）；assetId 为空表示人工添加 / 导入 SRT。两种都在重新生成字幕时保留 */
  captionSource?: { assetId: string; text: string } | null;
}

export interface CaptionStyle {
  preset: string;
  /** 字号 = 画面高度 × fontScale */
  fontScale: number;
  color: string;
  strokeColor: string;
  /** 外描边粗细 = 字号 × strokeWidth */
  strokeWidth: number;
  /** 背景框颜色（#RRGGBBAA），null 为无背景 */
  background: string | null;
  bold: boolean;
  shadow: boolean;
  /** 字幕块垂直中心（0 顶 ~ 1 底） */
  positionY: number;
  maxWidth: number;
}

export interface TransitionItem {
  id: string;
  type: string;
  durationInFrames: number;
  outgoingItemId: string;
  incomingItemId: string;
  trackId: string;
  enabled: boolean;
}

export interface MarkerItem {
  id: string;
  fromFrame: number;
  durationFrames: number;
  label: string;
  color?: string | null;
}

export interface Timeline {
  id: string;
  /** 复合片段的子时间轴（不在时间轴切换器里显示） */
  isCompound?: boolean;
  name: string;
  order: number;
  fps: number;
  width: number;
  height: number;
  trackOrder: string[];
  tracks: Record<string, TrackFlags>;
  items: TimelineItem[];
  transitions: TransitionItem[];
  /** C1 字幕轨的字幕样式（缺省为「底框」） */
  captionStyle?: CaptionStyle;
  markers: MarkerItem[];
  captionsHidden: boolean;
  /** 主轨磁吸（缺省视为开启）：主轨片段首尾相接，其他轨道跟随主轨内容移动 */
  magnetic?: boolean;
  selectedId?: string | null;
  selectedIds: string[];
}

export interface ProjectDoc {
  version: number;
  id: string;
  name: string;
  revision: number;
  createdAt: string;
  updatedAt: string;
  activeTimelineId: string;
  assets: MediaAsset[];
  timelines: Timeline[];
}

export function defaultClipTransform(): ClipTransform {
  return { x: 0, y: 0, scaleX: 1, scaleY: 1, rotation: 0, opacity: 1 };
}

export function defaultClipFilters(): ClipFilters {
  return { brightness: 1, contrast: 1, saturation: 1, blur: 0 };
}

export function getActiveTimeline(doc: ProjectDoc): Timeline {
  return (
    doc.timelines.find((t) => t.id === doc.activeTimelineId) ?? doc.timelines[0]
  );
}

export function getTimelineEndFrame(tl: Timeline): number {
  let end = 0;
  for (const item of tl.items) {
    end = Math.max(end, item.startFrame + item.durationInFrames);
  }
  return end;
}

export function formatTimecode(frame: number, fps: number): string {
  const safeFps = Math.max(1, Math.round(fps));
  const clamped = Math.max(0, Math.floor(frame));
  const ff = clamped % safeFps;
  const totalSec = Math.floor(clamped / safeFps);
  const ss = totalSec % 60;
  const mm = Math.floor(totalSec / 60) % 60;
  const hh = Math.floor(totalSec / 3600);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(hh)}:${pad(mm)}:${pad(ss)}:${pad(ff)}`;
}

export function createLocalProjectDoc(name = "未命名工程"): ProjectDoc {
  const now = new Date().toISOString();
  const id = `proj_${crypto.randomUUID().replace(/-/g, "")}`;
  const tlId = `tl_${crypto.randomUUID().replace(/-/g, "")}`;
  return {
    version: PROJECT_DOC_VERSION,
    id,
    name,
    revision: 1,
    createdAt: now,
    updatedAt: now,
    activeTimelineId: tlId,
    assets: [],
    timelines: [
      {
        id: tlId,
        name: "主时间轴",
        order: 0,
        fps: 30,
        width: 1920,
        height: 1080,
        trackOrder: ["C1", "V2", "V1", "A1", "A2"],
        tracks: {
          C1: { kind: "caption", hidden: false, muted: false, locked: false, collapsed: false },
          V2: { kind: "video", hidden: false, muted: false, locked: false, collapsed: false },
          V1: { kind: "video", hidden: false, muted: false, locked: false, collapsed: false },
          A1: { kind: "audio", hidden: false, muted: false, locked: false, collapsed: false },
          A2: { kind: "audio", hidden: false, muted: false, locked: false, collapsed: false },
        },
        items: [],
        transitions: [],
        markers: [],
        captionsHidden: false,
        selectedId: null,
        selectedIds: [],
      },
    ],
  };
}
