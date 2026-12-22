import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  IconCaptions,
  IconChevronDown,
  IconClose,
  IconDucking,
  IconEye,
  IconEyeOff,
  IconFit,
  IconLink,
  IconLock,
  IconMagnet,
  IconMarker,
  IconPlus,
  IconPointer,
  IconScissors,
  IconSparkles,
  IconSplit,
  IconTrash,
  IconTrimLeft,
  IconTrimRight,
  IconVolume,
  IconVolumeMute,
} from "./Icons";
import { resolveTransitions, transitionLabel } from "../editor/transitions";
import { defaultTrackKindForClip, isClipCompatibleWithTrack } from "../editor/reducer";
import type { EditorToolMode } from "../editor/shortcuts";
import { usePlayheadFrame, type PlayheadStore } from "../editor/playheadStore";
import { keyframeFrames, moveKeyframeFrames } from "../editor/keyframes";
import { srcOffset } from "../editor/speedCurve";
import { playbackDiag } from "../editor/playbackDiag";
import {
  rangeIntersects,
  rulerStepSec,
  visibleFrameRange,
  waveformBars,
  type WaveformData,
} from "../editor/timelineView";
import {
  collectTimelineSnapPoints,
  snapEdgeFrame,
  snapMoveRange,
  type SnapPoint,
} from "../editor/snap";
import {
  defaultClipFilters,
  defaultClipTransform,
  formatTimecode,
  getTimelineEndFrame,
  type ClipKind,
  type MediaAsset,
  type Timeline,
  type TimelineItem,
  type TrackKind,
} from "../editor/types";

export interface DraggingAssetState {
  asset: MediaAsset;
  startClientX: number;
  startClientY: number;
}

export interface AssetDropPreview {
  trackId: string | null;
  newTrackKind: TrackKind | null;
  startFrame: number;
  durationInFrames: number;
  guideFrame: number | null;
  compatible: boolean;
}

interface TimelinePanelProps {
  timeline: Timeline;
  waveforms: Record<string, WaveformData>;
  /** 播放头外部 store：只有播放头竖线订阅它，播放时整条时间轴不再逐帧重渲染 */
  playheadStore: PlayheadStore;
  toolMode: EditorToolMode;
  snapEnabled: boolean;
  hasClipboard: boolean;
  zoomCommand: { seq: number; kind: "in" | "out" | "fit" } | null;
  draggingAsset: DraggingAssetState | null;
  onChangeToolMode: (mode: EditorToolMode) => void;
  onAssetDropPreviewChange: (preview: AssetDropPreview | null) => void;
  onToggleSnap: () => void;
  /** 主轨磁吸：主轨片段首尾相接，其他轨道跟随主轨内容 */
  onToggleMagnetic: () => void;
  onSeekFrame: (frame: number) => void;
  /** solo：⌥ 点击只选当前片段，不连带关联片段 */
  onSelectItems: (itemIds: string[], solo?: boolean) => void;
  onBeginGesture: () => void;
  onEndGesture: () => void;
  onMoveItem: (itemId: string, startFrame: number, trackId?: string, solo?: boolean) => void;
  onMoveBatch: (moves: Array<{ itemId: string; startFrame: number; trackId?: string }>) => void;
  onMoveItemToNewTrack: (itemId: string, kind: TrackKind, startFrame: number) => void;
  onTrimLeft: (itemId: string, newStartFrame: number, solo?: boolean) => void;
  onTrimRight: (itemId: string, newEndFrame: number, solo?: boolean) => void;
  /** 滚动编辑：移动相邻两段之间的切点 */
  onRollCut: (leftItemId: string, rightItemId: string, deltaFrames: number) => void;
  /** 分离音频 / 恢复原声 / 取消关联 / J·L 剪辑 */
  onDetachAudio: (itemIds: string[]) => void;
  onReattachAudio: (itemIds: string[]) => void;
  onUnlinkItems: (itemIds: string[]) => void;
  onJLCut: (itemId: string, mode: "J" | "L") => void;
  onUpdateItem: (itemId: string, patch: Partial<TimelineItem>) => void;
  onSplitClipAtFrame: (itemId: string, splitFrame: number) => void;
  onSplitAtPlayhead: (allTracks?: boolean) => void;
  /** 一键修复口播切点（吸附到真实静音，解决衔接处吞字 / 卡顿） */
  onRefineCuts?: () => void;
  /** 口播轨跳剪处交替推近 */
  onZoomJumpCuts?: () => void;
  /** 响度标准化（EBU R128） */
  onNormalizeLoudness?: () => void;
  /** 工程内全部时间轴（多于一条时显示切换器，如 AI 生成的高光切片） */
  timelineList?: { id: string; name: string }[];
  onSwitchTimeline?: (timelineId: string) => void;
  /** 横屏转竖屏（智能跟随人脸） */
  onReframe?: () => void;
  onTrimToPlayheadLeft: () => void;
  onTrimToPlayheadRight: () => void;
  onToggleDisabledSelected: () => void;
  onAddMarkerAtPlayhead: () => void;
  onRemoveMarker: (markerId: string) => void;
  onDeleteSelected: () => void;
  onRippleDeleteSelected: () => void;
  onCopySelected: () => void;
  onCutSelected: () => void;
  onPasteAtFrame: (frame: number) => void;
  onDuplicateItem: (itemId: string) => void;
  /** 定格帧：在播放头处插入 3 秒静帧 */
  onFreezeFrame: (itemId: string) => void;
  /** 倒放 / 取消倒放 */
  onReverse: (itemId: string) => void;
  /** 打包为复合片段 / 解包 */
  onPackCompound: (itemIds: string[]) => void;
  onUnpackCompound: (itemId: string) => void;
  /** 进入复合片段编辑 / 面包屑（最外层 → 当前时间轴，长度 > 1 表示正在编辑复合片段） */
  onEnterCompound?: (itemId: string) => void;
  compoundPath?: Array<{ id: string; name: string }>;
  onExitCompound?: (timelineId: string) => void;
  onAddTextAtFrame: (frame: number) => void;
  onAddTrack: (kind: TrackKind) => void;
  onRemoveTrack: (trackId: string) => void;
  onToggleTrackFlag: (trackId: string, flag: "hidden" | "muted" | "locked" | "ducking") => void;
  onImportSrt: () => void;
  onExportSrt: () => void;
}

type DragState = {
  mode: "move" | "trim-left" | "trim-right" | "fade-in" | "fade-out";
  primary: TimelineItem;
  groupItems: TimelineItem[];
  originClientX: number;
  snapPoints: SnapPoint[];
  lockedSnap: SnapPoint | null;
  lastTargetFrame: number;
  /** ⌥ 拖动：只编辑当前片段，不带动关联片段 */
  solo: boolean;
  /** ⌥ 拖动相邻两段之间的切点：滚动编辑的另一段（左修剪时是左邻，右修剪时是右邻） */
  rollNeighbor: TimelineItem | null;
  /** 跟随修剪的关联片段（同边缘对齐，非 ⌥ 时） */
  linkedEdge: TimelineItem[];
};

type LiveDragPreview =
  | {
      mode: "move";
      itemIds: Set<string>;
      deltaFrames: number;
      targetTrackId: string | null;
      deltaLaneIndex: number;
      newTrackKind: TrackKind | null;
    }
  | {
      mode: "trim-left";
      itemId: string;
      newStartFrame: number;
      newDurationInFrames: number;
      /** 滚动编辑时的左邻片段 */
      rollId?: string;
      /** 跟随修剪的关联片段 */
      linkedIds?: Set<string>;
    }
  | {
      mode: "trim-right";
      itemId: string;
      newDurationInFrames: number;
      rollId?: string;
      linkedIds?: Set<string>;
    }
  | {
      mode: "fade-in";
      itemId: string;
      fadeInFrames: number;
    }
  | {
      mode: "fade-out";
      itemId: string;
      fadeOutFrames: number;
    };

type MarqueeBox = {
  left: number;
  top: number;
  width: number;
  height: number;
};

type ContextMenuState =
  | { kind: "clip"; x: number; y: number; item: TimelineItem }
  | { kind: "empty"; x: number; y: number; frame: number };

const RULER_HEIGHT = 26;
const TRACK_HEIGHT = 48;

function assetToClipKind(kind: MediaAsset["kind"]): ClipKind {
  if (kind === "audio") return "audio";
  if (kind === "image") return "image";
  if (kind === "subtitle") return "text";
  return "video";
}

const MIN_PX_PER_SEC = 0.5;
const MAX_PX_PER_SEC = 240;
/** 缩放级别：允许小于 1px/s，长达数小时的时间轴也能整屏显示 */
function clampZoom(pxPerSec: number): number {
  return Math.min(MAX_PX_PER_SEC, Math.max(MIN_PX_PER_SEC, Math.round(pxPerSec * 100) / 100));
}

function formatRulerLabel(sec: number): string {
  if (sec < 60) return `${sec}s`;
  const h = Math.floor(sec / 3600);
  const m = Math.floor((sec % 3600) / 60);
  const ss = String(sec % 60).padStart(2, "0");
  return h > 0 ? `${h}:${String(m).padStart(2, "0")}:${ss}` : `${m}:${ss}`;
}

/** 视口刷新粒度：滚动超过 1/4 屏才重渲染（可见范围左右已各多渲染一屏） */
const WAVEFORM_BLOCK_PX = 256;

/**
 * 片段波形：只取该片段的源区间（入点 → 出点），并且只画落在可见范围内的那一段，
 * 单个 <svg> <path>，柱子约 3px 一根。
 */
const ClipWaveform = memo(function ClipWaveform({
  data,
  srcStartSec,
  srcEndSec,
  clipWidthPx,
  visibleFromPx,
  visibleToPx,
}: {
  data: WaveformData;
  srcStartSec: number;
  srcEndSec: number;
  clipWidthPx: number;
  visibleFromPx: number;
  visibleToPx: number;
}) {
  const x0 = Math.max(0, Math.floor(visibleFromPx / WAVEFORM_BLOCK_PX) * WAVEFORM_BLOCK_PX);
  const x1 = Math.min(clipWidthPx, Math.ceil(visibleToPx / WAVEFORM_BLOCK_PX) * WAVEFORM_BLOCK_PX);
  const pathD = useMemo(() => {
    if (x1 - x0 < 1 || clipWidthPx <= 0) return "";
    const span = srcEndSec - srcStartSec;
    const bars = waveformBars(
      data,
      srcStartSec + (span * x0) / clipWidthPx,
      srcStartSec + (span * x1) / clipWidthPx,
      Math.max(1, Math.floor((x1 - x0) / 3))
    );
    let d = "";
    for (let i = 0; i < bars.length; i += 1) {
      const h = Math.max(4, Math.round(bars[i] * 100));
      d += `M${i} 100V${100 - h}h0.68V100Z`;
    }
    return d;
  }, [data, srcStartSec, srcEndSec, clipWidthPx, x0, x1]);
  if (!pathD) return null;
  const barCount = Math.max(1, Math.floor((x1 - x0) / 3));

  return (
    <svg
      className="clip-waveform-svg"
      style={{ left: `${x0}px`, width: `${x1 - x0}px` }}
      viewBox={`0 0 ${barCount} 100`}
      preserveAspectRatio="none"
      aria-hidden="true"
    >
      <path d={pathD} fill="#e2e8f0" />
    </svg>
  );
});

/** 播放头竖线：独立订阅播放头 store；播放头离开视口时整页跟随 */
function PlayheadLine({
  store,
  pxPerFrame,
  scrollRef,
}: {
  store: PlayheadStore;
  pxPerFrame: number;
  scrollRef: React.RefObject<HTMLDivElement | null>;
}) {
  const frame = usePlayheadFrame(store);
  const x = frame * pxPerFrame;
  useEffect(() => {
    const el = scrollRef.current;
    if (!el || el.clientWidth < 48) return;
    if (x < el.scrollLeft || x > el.scrollLeft + el.clientWidth - 24) {
      // 夹在可滚动范围内，并且只在确实需要移动时写入：避免反复滚动引发整条时间轴重排重绘
      const maxScroll = Math.max(0, el.scrollWidth - el.clientWidth);
      const target = Math.max(0, Math.min(maxScroll, x - el.clientWidth * 0.1));
      if (Math.abs(target - el.scrollLeft) > 2) {
        playbackDiag.note(`翻页 x=${Math.round(x)} sl=${Math.round(el.scrollLeft)} cw=${el.clientWidth} sw=${el.scrollWidth}`);
        el.scrollLeft = target;
      }
    }
  }, [x, scrollRef]);
  return <div className="playhead-line" style={{ transform: `translate3d(${x}px, 0, 0)` }} />;
}


export const TimelinePanel = memo(function TimelinePanel({
  timeline,
  waveforms,
  playheadStore,
  toolMode,
  snapEnabled,
  hasClipboard,
  zoomCommand,
  draggingAsset,
  onChangeToolMode,
  onAssetDropPreviewChange,
  onToggleSnap,
  onToggleMagnetic,
  onSeekFrame,
  onSelectItems,
  onBeginGesture,
  onEndGesture,
  onMoveItem,
  onMoveBatch,
  onMoveItemToNewTrack,
  onTrimLeft,
  onTrimRight,
  onRollCut,
  onDetachAudio,
  onReattachAudio,
  onUnlinkItems,
  onJLCut,
  onUpdateItem,
  onSplitClipAtFrame,
  onSplitAtPlayhead,
  onRefineCuts,
  onZoomJumpCuts,
  onNormalizeLoudness,
  timelineList,
  onSwitchTimeline,
  onReframe,
  onTrimToPlayheadLeft,
  onTrimToPlayheadRight,
  onToggleDisabledSelected,
  onAddMarkerAtPlayhead,
  onRemoveMarker,
  onDeleteSelected,
  onRippleDeleteSelected,
  onCopySelected,
  onCutSelected,
  onPasteAtFrame,
  onDuplicateItem,
  onFreezeFrame,
  onReverse,
  onPackCompound,
  onUnpackCompound,
  onEnterCompound,
  compoundPath,
  onExitCompound,
  onAddTextAtFrame,
  onAddTrack,
  onRemoveTrack,
  onToggleTrackFlag,
  onImportSrt,
  onExportSrt,
}: TimelinePanelProps) {
  const renderStartMs = performance.now();
  useLayoutEffect(() => {
    if (playbackDiag.enabled) playbackDiag.measure("时间轴渲染", performance.now() - renderStartMs);
  });
  const [pxPerSecond, setPxPerSecond] = useState(64);
  const [snapGuideFrame, setSnapGuideFrame] = useState<number | null>(null);
  const [bladeHoverFrame, setBladeHoverFrame] = useState<number | null>(null);
  const [hoverTrackId, setHoverTrackId] = useState<string | null>(null);
  const [newTrackDropZone, setNewTrackDropZone] = useState<TrackKind | null>(null);
  const [liveDrag, setLiveDrag] = useState<LiveDragPreview | null>(null);
  const [dragHudText, setDragHudText] = useState<string | null>(null);
  const [marquee, setMarquee] = useState<MarqueeBox | null>(null);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);
  const [assetPreview, setAssetPreview] = useState<AssetDropPreview | null>(null);
  // 拖动片段上的关键帧菱形（松手才提交）
  const [kfDrag, setKfDrag] = useState<{ itemId: string; frames: Set<number>; delta: number } | null>(null);
  // 选中的关键帧（⇧ / ⌘ 点击加选），键为 `片段ID:帧`
  const [kfSel, setKfSel] = useState<Set<string>>(new Set());
  // 右键菜单限制在窗口内：时间轴在窗口底部，菜单向下展开会被截掉，量出实际尺寸后上移 / 左移
  const ctxMenuRef = useRef<HTMLDivElement | null>(null);
  const [ctxMenuPos, setCtxMenuPos] = useState<{ x: number; y: number } | null>(null);

  const tracksContainerRef = useRef<HTMLDivElement | null>(null);
  const trackHeadersRef = useRef<HTMLDivElement | null>(null);
  const dragHudRef = useRef<HTMLDivElement | null>(null);
  const dragHudPosRef = useRef<{ x: number; y: number }>({ x: 0, y: 0 });
  const bladeRafRef = useRef<number>(0);
  const dragRef = useRef<DragState | null>(null);
  const [openToolbarMenu, setOpenToolbarMenu] = useState<"smart" | "tracks" | null>(null);
  useEffect(() => {
    if (!openToolbarMenu) return;
    const close = (e: PointerEvent) => {
      if (!(e.target as HTMLElement)?.closest(".tl-popover-wrap")) {
        setOpenToolbarMenu(null);
      }
    };
    window.addEventListener("pointerdown", close);
    return () => window.removeEventListener("pointerdown", close);
  }, [openToolbarMenu]);

  // 视口（虚拟化）：只渲染可见范围 ± 一屏内的片段 / 刻度 / 标记
  const [viewport, setViewport] = useState({ left: 0, width: 1600 });
  const viewportRafRef = useRef(0);
  const syncViewport = useCallback(() => {
    if (viewportRafRef.current) return;
    viewportRafRef.current = requestAnimationFrame(() => {
      viewportRafRef.current = 0;
      const el = tracksContainerRef.current;
      if (!el) return;
      const width = Math.max(1, el.clientWidth);
      const quantum = Math.max(1, width / 4);
      const left = Math.round(el.scrollLeft / quantum) * quantum;
      setViewport((prev) => (prev.left === left && prev.width === width ? prev : { left, width }));
    });
  }, []);
  useEffect(() => {
    const el = tracksContainerRef.current;
    if (!el) return;
    syncViewport();
    const ro = new ResizeObserver(syncViewport);
    ro.observe(el);
    return () => {
      ro.disconnect();
      if (viewportRafRef.current) cancelAnimationFrame(viewportRafRef.current);
      viewportRafRef.current = 0;
    };
  }, [syncViewport]);

  const pxPerFrame = pxPerSecond / Math.max(1, timeline.fps);
  const totalFrames = Math.max(
    timeline.fps * 35,
    getTimelineEndFrame(timeline) + timeline.fps * 12
  );
  const contentWidthPx = Math.ceil(totalFrames * pxPerFrame);
  const visRange = useMemo(
    () => visibleFrameRange(viewport.left, viewport.width, pxPerFrame),
    [viewport, pxPerFrame]
  );
  const isPinnedByDrag = (id: string) => {
    if (!liveDrag) return false;
    if (liveDrag.mode === "move") return liveDrag.itemIds.has(id);
    if (liveDrag.itemId === id) return true;
    return (liveDrag.mode === "trim-left" || liveDrag.mode === "trim-right") &&
      (liveDrag.rollId === id || Boolean(liveDrag.linkedIds?.has(id)));
  };
  const visibleFromPx = viewport.left - viewport.width;
  const visibleToPx = viewport.left + viewport.width * 2;
  const snapThresholdFrames = snapEnabled ? Math.max(2, Math.round(10 / pxPerFrame)) : 0;

  const fitTimelineToViewport = useCallback(() => {
    const el = tracksContainerRef.current;
    if (!el) return;
    const endFrames = Math.max(timeline.fps * 5, getTimelineEndFrame(timeline));
    const endSec = endFrames / Math.max(1, timeline.fps);
    const availableW = Math.max(200, el.clientWidth - 48);
    const fitted = clampZoom(availableW / endSec);
    setPxPerSecond(fitted);
    el.scrollLeft = 0;
  }, [timeline]);

  // 响应键盘缩放指令（⌘+ / ⌘- / ⇧Z 适配整屏）
  useEffect(() => {
    if (!zoomCommand) return;
    if (zoomCommand.kind === "in") {
      setPxPerSecond((p) => clampZoom(p * 1.25));
    } else if (zoomCommand.kind === "out") {
      setPxPerSecond((p) => clampZoom(p * 0.8));
    } else if (zoomCommand.kind === "fit") {
      fitTimelineToViewport();
    }
  }, [zoomCommand, fitTimelineToViewport]);

  // 切回选择模式时清理剃刀悬停线
  useEffect(() => {
    if (toolMode !== "blade") setBladeHoverFrame(null);
  }, [toolMode]);

  useEffect(() => {
    return () => {
      if (bladeRafRef.current) cancelAnimationFrame(bladeRafRef.current);
    };
  }, []);

  const bladeSnapPoints = useMemo(() => {
    if (toolMode !== "blade") return [];
    return collectTimelineSnapPoints(timeline, {});
  }, [timeline, toolMode]);

  const resolvedTransitions = useMemo(() => resolveTransitions(timeline), [timeline]);

  const itemsByTrack = useMemo(() => {
    const map = new Map<string, TimelineItem[]>();
    for (const item of timeline.items) {
      let arr = map.get(item.trackId);
      if (!arr) {
        arr = [];
        map.set(item.trackId, arr);
      }
      arr.push(item);
    }
    return map;
  }, [timeline.items]);

  useLayoutEffect(() => {
    if (!contextMenu) {
      setCtxMenuPos(null);
      return;
    }
    const el = ctxMenuRef.current;
    if (!el) return;
    const margin = 8;
    const { width, height } = el.getBoundingClientRect();
    let x = contextMenu.x;
    let y = contextMenu.y;
    if (x + width > window.innerWidth - margin) x = Math.max(margin, window.innerWidth - width - margin);
    if (y + height > window.innerHeight - margin) {
      // 优先翻到点击位置上方，放不下就贴着窗口底部
      y = contextMenu.y - height >= margin ? contextMenu.y - height : Math.max(margin, window.innerHeight - height - margin);
    }
    setCtxMenuPos((prev) => (prev && prev.x === x && prev.y === y ? prev : { x, y }));
  }, [contextMenu]);

  // 关闭右键菜单
  useEffect(() => {
    if (!contextMenu) return;
    const close = () => setContextMenu(null);
    window.addEventListener("pointerdown", close);
    window.addEventListener("keydown", close);
    return () => {
      window.removeEventListener("pointerdown", close);
      window.removeEventListener("keydown", close);
    };
  }, [contextMenu]);

  const rulerTicks = useMemo(() => {
    const stepSec = rulerStepSec(pxPerSecond);
    const fps = Math.max(1, timeline.fps);
    const ticks: number[] = [];
    const fromSec = Math.max(0, Math.floor(visRange.from / fps / stepSec) * stepSec);
    const maxSec = Math.min(Math.ceil(totalFrames / fps), Math.ceil(visRange.to / fps));
    for (let s = fromSec; s <= maxSec; s += stepSec) {
      ticks.push(s);
    }
    return ticks;
  }, [pxPerSecond, totalFrames, timeline.fps, visRange]);

  const frameFromClientX = useCallback(
    (clientX: number) => {
      const el = tracksContainerRef.current;
      if (!el) return 0;
      const rect = el.getBoundingClientRect();
      const x = clientX - rect.left + el.scrollLeft;
      return Math.max(0, Math.round(x / pxPerFrame));
    },
    [pxPerFrame]
  );

  /** 根据鼠标 Y 坐标解析目标轨道（或越界自动新建轨道提示） */
  const resolveTrackHit = useCallback(
    (
      clientY: number,
      clipKind: ClipKind
    ): { trackId: string | null; newTrackKind: TrackKind | null; compatible: boolean } => {
      const el = tracksContainerRef.current;
      if (!el) return { trackId: null, newTrackKind: null, compatible: false };
      const rect = el.getBoundingClientRect();
      const relY = clientY - rect.top + el.scrollTop - RULER_HEIGHT;
      const desiredNewKind = defaultTrackKindForClip(clipKind);

      if (relY < -8) {
        return {
          trackId: null,
          newTrackKind: desiredNewKind === "audio" ? null : desiredNewKind,
          compatible: desiredNewKind !== "audio",
        };
      }
      const laneIndex = Math.floor(relY / TRACK_HEIGHT);
      if (laneIndex >= timeline.trackOrder.length) {
        return {
          trackId: null,
          newTrackKind: desiredNewKind,
          compatible: true,
        };
      }
      const hitId = timeline.trackOrder[Math.max(0, laneIndex)];
      const flags = timeline.tracks[hitId];
      if (!flags || flags.locked) {
        return { trackId: hitId, newTrackKind: null, compatible: false };
      }
      const compatible = isClipCompatibleWithTrack(clipKind, flags.kind);
      return { trackId: hitId, newTrackKind: null, compatible };
    },
    [timeline.trackOrder, timeline.tracks]
  );

  // 实时计算从素材池拖入时的精准轨道落点预览（rAF 合帧 + 仅落点变化时才更新状态）
  useEffect(() => {
    if (!draggingAsset) {
      setAssetPreview(null);
      setSnapGuideFrame(null);
      setHoverTrackId(null);
      setNewTrackDropZone(null);
      onAssetDropPreviewChange(null);
      return;
    }

    const clipKind = assetToClipKind(draggingAsset.asset.kind);
    const durSec =
      draggingAsset.asset.durationSec && draggingAsset.asset.durationSec > 0
        ? draggingAsset.asset.durationSec
        : 5;
    const durationInFrames = Math.max(1, Math.round(durSec * timeline.fps));
    const points = collectTimelineSnapPoints(timeline, { playheadFrame: playheadStore.get() });
    let rafId = 0;
    let latestX = draggingAsset.startClientX;
    let latestY = draggingAsset.startClientY;
    let lastKey = "";

    const evaluate = (clientX: number, clientY: number) => {
      const el = tracksContainerRef.current;
      if (!el) return;
      const rect = el.getBoundingClientRect();
      const insideX = clientX >= rect.left - 12 && clientX <= rect.right + 12;
      const insideY = clientY >= rect.top - 16 && clientY <= rect.bottom + 24;

      if (!insideX || !insideY) {
        if (lastKey !== "outside") {
          lastKey = "outside";
          setAssetPreview(null);
          setSnapGuideFrame(null);
          setHoverTrackId(null);
          setNewTrackDropZone(null);
          onAssetDropPreviewChange(null);
        }
        return;
      }

      const rawFrame = frameFromClientX(clientX);
      const snapped = snapMoveRange(points, rawFrame, durationInFrames, snapThresholdFrames);
      let hit = resolveTrackHit(clientY, clipKind);

      // 若悬停轨道类型不兼容（如视频滑过音频轨），自动吸附到最近的同类型未锁轨道以便顺手释放
      if (!hit.compatible && hit.trackId && !hit.newTrackKind) {
        const fallback = timeline.trackOrder.find((id) => {
          const f = timeline.tracks[id];
          return f && !f.locked && isClipCompatibleWithTrack(clipKind, f.kind);
        });
        if (fallback) {
          hit = { trackId: fallback, newTrackKind: null, compatible: true };
        }
      }

      const key = `${hit.trackId ?? ""}|${hit.newTrackKind ?? ""}|${snapped.frame}|${
        snapped.guideFrame ?? ""
      }|${hit.compatible ? 1 : 0}`;
      if (key === lastKey) return;
      lastKey = key;

      const preview: AssetDropPreview = {
        trackId: hit.trackId,
        newTrackKind: hit.newTrackKind,
        startFrame: snapped.frame,
        durationInFrames,
        guideFrame: snapped.guideFrame,
        compatible: hit.compatible,
      };
      setAssetPreview(preview);
      setSnapGuideFrame(snapped.guideFrame);
      setHoverTrackId(hit.trackId);
      setNewTrackDropZone(hit.newTrackKind);
      onAssetDropPreviewChange(preview);
    };

    evaluate(latestX, latestY);

    const onMove = (ev: PointerEvent) => {
      latestX = ev.clientX;
      latestY = ev.clientY;
      if (!rafId) {
        rafId = requestAnimationFrame(() => {
          rafId = 0;
          evaluate(latestX, latestY);
        });
      }
    };

    window.addEventListener("pointermove", onMove, { passive: true });
    return () => {
      if (rafId) cancelAnimationFrame(rafId);
      window.removeEventListener("pointermove", onMove);
    };
  }, [
    draggingAsset,
    frameFromClientX,
    onAssetDropPreviewChange,
    playheadStore,
    resolveTrackHit,
    snapThresholdFrames,
    timeline,
  ]);

  // 以鼠标所在帧为锚点平滑缩放（Cmd/Ctrl + 滚轮），或横向滚动
  const handleTimelineWheel = (e: React.WheelEvent<HTMLDivElement>) => {
    const el = tracksContainerRef.current;
    if (!el) return;
    if (e.ctrlKey || e.metaKey) {
      e.preventDefault();
      const rect = el.getBoundingClientRect();
      const mouseOffsetX = e.clientX - rect.left;
      const anchorFrame = (el.scrollLeft + mouseOffsetX) / pxPerFrame;
      const factor = e.deltaY < 0 ? 1.16 : 0.86;
      const nextPxPerSec = clampZoom(pxPerSecond * factor);
      if (nextPxPerSec === pxPerSecond) return;
      const nextPxPerFrame = nextPxPerSec / Math.max(1, timeline.fps);
      setPxPerSecond(nextPxPerSec);
      requestAnimationFrame(() => {
        el.scrollLeft = Math.max(0, anchorFrame * nextPxPerFrame - mouseOffsetX);
      });
    } else if (e.shiftKey && Math.abs(e.deltaY) > Math.abs(e.deltaX)) {
      el.scrollLeft += e.deltaY;
    }
  };

  const startRulerScrub = (e: React.PointerEvent) => {
    if (e.button !== 0) return;
    e.preventDefault();
    let lastFrame = frameFromClientX(e.clientX);
    onSeekFrame(lastFrame);
    let rafId = 0;
    let latestClientX = e.clientX;

    const flush = () => {
      rafId = 0;
      const nextFrame = frameFromClientX(latestClientX);
      if (nextFrame !== lastFrame) {
        lastFrame = nextFrame;
        onSeekFrame(nextFrame);
      }
    };

    const onMove = (ev: PointerEvent) => {
      latestClientX = ev.clientX;
      if (!rafId) rafId = requestAnimationFrame(flush);
    };
    const onUp = () => {
      if (rafId) {
        cancelAnimationFrame(rafId);
        flush();
      }
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
    };
    window.addEventListener("pointermove", onMove, { passive: true });
    window.addEventListener("pointerup", onUp);
  };

  // 空白处按下：拖动 >4px 触发多选框选（Marquee），轻点则定位播放头并取消选中
  const handleCanvasPointerDown = (e: React.PointerEvent) => {
    if (e.button !== 0) return;
    const target = e.target as HTMLElement;
    if (target.closest(".clip-block") || target.closest(".time-ruler")) return;
    const el = tracksContainerRef.current;
    if (!el) return;

    const rect = el.getBoundingClientRect();
    const startX = e.clientX - rect.left + el.scrollLeft;
    const startY = e.clientY - rect.top + el.scrollTop;
    let moved = false;
    let rafId = 0;
    let latestEv: PointerEvent | null = null;
    let lastHitKey = "";

    const flush = () => {
      rafId = 0;
      const ev = latestEv;
      if (!ev) return;
      const curX = ev.clientX - rect.left + el.scrollLeft;
      const curY = ev.clientY - rect.top + el.scrollTop;
      if (!moved && Math.hypot(curX - startX, curY - startY) < 5) return;
      moved = true;

      const left = Math.min(startX, curX);
      const top = Math.min(startY, curY);
      const width = Math.abs(curX - startX);
      const height = Math.abs(curY - startY);
      setMarquee({ left, top, width, height });

      const f0 = left / pxPerFrame;
      const f1 = (left + width) / pxPerFrame;
      const hitIds: string[] = [];
      timeline.trackOrder.forEach((trackId, laneIdx) => {
        const laneTop = RULER_HEIGHT + laneIdx * TRACK_HEIGHT;
        const laneBottom = laneTop + TRACK_HEIGHT;
        if (laneBottom < top || laneTop > top + height) return;
        const laneItems = itemsByTrack.get(trackId) ?? [];
        for (const item of laneItems) {
          const itemEnd = item.startFrame + item.durationInFrames;
          if (itemEnd >= f0 && item.startFrame <= f1) {
            hitIds.push(item.id);
          }
        }
      });
      const hitKey = hitIds.join(",");
      if (hitKey !== lastHitKey) {
        lastHitKey = hitKey;
        onSelectItems(hitIds);
      }
    };

    const onMove = (ev: PointerEvent) => {
      latestEv = ev;
      if (!rafId) rafId = requestAnimationFrame(flush);
    };

    const onUp = (ev: PointerEvent) => {
      if (rafId) {
        cancelAnimationFrame(rafId);
        flush();
      }
      setMarquee(null);
      if (!moved) {
        onSelectItems([]);
        onSeekFrame(frameFromClientX(ev.clientX));
      }
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
    };
    window.addEventListener("pointermove", onMove, { passive: true });
    window.addEventListener("pointerup", onUp);
  };

  const startClipDrag = (
    e: React.PointerEvent,
    item: TimelineItem,
    mode: DragState["mode"]
  ) => {
    if (e.button !== 0) return;
    e.stopPropagation();
    if (timeline.tracks[item.trackId]?.locked) return;

    const isMultiMod = e.metaKey || e.ctrlKey || e.shiftKey;
    const solo = e.altKey;
    const partnerIds = (it: TimelineItem) =>
      it.linkGroup
        ? timeline.items.filter((i) => i.id !== it.id && i.linkGroup === it.linkGroup).map((i) => i.id)
        : [];
    let activeIds = timeline.selectedIds;
    if (solo) {
      activeIds = [item.id];
      onSelectItems(activeIds, true);
    } else if (isMultiMod && mode === "move") {
      if (activeIds.includes(item.id)) {
        activeIds = activeIds.filter((id) => id !== item.id);
      } else {
        activeIds = [...activeIds, item.id];
      }
      onSelectItems(activeIds);
      if (!activeIds.includes(item.id)) return;
    } else if (!activeIds.includes(item.id)) {
      // 关联片段（视频 + 分离出的音频）一起选中、一起拖动
      activeIds = [item.id, ...partnerIds(item)];
      onSelectItems(activeIds);
    }

    const groupItems =
      mode === "move" && activeIds.length > 1
        ? timeline.items.filter(
            (i) => activeIds.includes(i.id) && !timeline.tracks[i.trackId]?.locked
          )
        : [item];
    const groupIdSet = new Set(groupItems.map((g) => g.id));
    const originLaneIndex = timeline.trackOrder.indexOf(item.trackId);

    onBeginGesture();
    const snapPoints = collectTimelineSnapPoints(timeline, {
      playheadFrame: playheadStore.get(),
      excludeItemIds: groupItems.map((g) => g.id),
    });

    // ⌥ 拖动修剪柄且紧挨着另一段：滚动编辑切点（两段一起变，总长不变）
    const itemEnd = item.startFrame + item.durationInFrames;
    const rollNeighbor =
      solo && (mode === "trim-left" || mode === "trim-right")
        ? timeline.items.find(
            (i) =>
              i.id !== item.id &&
              i.trackId === item.trackId &&
              (mode === "trim-left" ? i.startFrame + i.durationInFrames === item.startFrame : i.startFrame === itemEnd)
          ) ?? null
        : null;
    // 非 ⌥ 修剪时，边缘对齐的关联片段（分离出的音频）一起实时预览
    const linkedEdge =
      !solo && item.linkGroup && (mode === "trim-left" || mode === "trim-right")
        ? timeline.items.filter(
            (i) =>
              i.id !== item.id &&
              i.linkGroup === item.linkGroup &&
              !timeline.tracks[i.trackId]?.locked &&
              (mode === "trim-left" ? i.startFrame === item.startFrame : i.startFrame + i.durationInFrames === itemEnd)
          )
        : [];

    dragRef.current = {
      mode,
      primary: item,
      groupItems,
      originClientX: e.clientX,
      snapPoints,
      lockedSnap: null,
      lastTargetFrame: item.startFrame,
      solo,
      rollNeighbor,
      linkedEdge,
    };
    const linkedIds = linkedEdge.length ? new Set(linkedEdge.map((i) => i.id)) : undefined;

    let pendingNewTrackKind: TrackKind | null = null;
    let finalTrackId = item.trackId;
    let finalBatchDelta = 0;
    let finalTrimStart = item.startFrame;
    let finalTrimEnd = item.startFrame + item.durationInFrames;
    let finalFadeIn = item.fadeInFrames;
    let finalFadeOut = item.fadeOutFrames;
    let lastPreviewKey = "";
    let rafId = 0;
    let latestEv: PointerEvent | null = null;

    const updateHudTransform = (x: number, y: number) => {
      dragHudPosRef.current = { x: x + 14, y: y - 28 };
      if (dragHudRef.current) {
        dragHudRef.current.style.transform = `translate3d(${x + 14}px, ${y - 28}px, 0)`;
      }
    };

    const flushMove = () => {
      rafId = 0;
      const state = dragRef.current;
      const ev = latestEv;
      if (!state || !ev) return;

      updateHudTransform(ev.clientX, ev.clientY);
      const deltaFrames = (ev.clientX - state.originClientX) / pxPerFrame;

      if (state.mode === "move") {
        const rawStart = state.primary.startFrame + deltaFrames;
        const snapped = snapMoveRange(
          state.snapPoints,
          rawStart,
          state.primary.durationInFrames,
          snapThresholdFrames,
          state.lockedSnap
        );
        state.lockedSnap = snapped.snappedTo;

        const actualDelta = snapped.frame - state.primary.startFrame;
        state.lastTargetFrame = snapped.frame;

        if (state.groupItems.length > 1) {
          const minOrigin = Math.min(...state.groupItems.map((g) => g.startFrame));
          const clampedDelta = Math.max(-minOrigin, actualDelta);
          finalBatchDelta = clampedDelta;
          const key = `mbatch|${clampedDelta}|${snapped.guideFrame ?? ""}`;
          if (key === lastPreviewKey) return;
          lastPreviewKey = key;

          setSnapGuideFrame(snapped.guideFrame);
          setLiveDrag({
            mode: "move",
            itemIds: groupIdSet,
            deltaFrames: clampedDelta,
            targetTrackId: null,
            deltaLaneIndex: 0,
            newTrackKind: null,
          });
          setDragHudText(
            `移动 ${state.groupItems.length} 个片段 → ${formatTimecode(
              state.primary.startFrame + clampedDelta,
              timeline.fps
            )}`
          );
        } else {
          const hit = resolveTrackHit(ev.clientY, state.primary.kind);
          pendingNewTrackKind = hit.newTrackKind;
          const nextTrack =
            hit.compatible && hit.trackId ? hit.trackId : state.primary.trackId;
          finalTrackId = nextTrack;
          const targetLaneIndex = timeline.trackOrder.indexOf(nextTrack);
          const deltaLaneIndex =
            targetLaneIndex >= 0 && originLaneIndex >= 0
              ? targetLaneIndex - originLaneIndex
              : 0;

          const key = `m1|${actualDelta}|${nextTrack}|${hit.newTrackKind ?? ""}|${
            snapped.guideFrame ?? ""
          }`;
          if (key === lastPreviewKey) return;
          lastPreviewKey = key;

          setSnapGuideFrame(snapped.guideFrame);
          setNewTrackDropZone(hit.newTrackKind);
          setHoverTrackId(nextTrack);
          setLiveDrag({
            mode: "move",
            itemIds: groupIdSet,
            deltaFrames: actualDelta,
            targetTrackId: nextTrack,
            deltaLaneIndex,
            newTrackKind: hit.newTrackKind,
          });
          setDragHudText(
            hit.newTrackKind
              ? `释放新建 ${hit.newTrackKind.toUpperCase()} 轨 · ${formatTimecode(
                  snapped.frame,
                  timeline.fps
                )}`
              : `${nextTrack} · ${formatTimecode(snapped.frame, timeline.fps)}`
          );
        }
      } else if (state.mode === "trim-left") {
        const rawStart = state.primary.startFrame + deltaFrames;
        const snapped = snapEdgeFrame(state.snapPoints, rawStart, snapThresholdFrames);
        const minStart = Math.max(
          0,
          Math.round(
            state.primary.startFrame -
              state.primary.srcInFrame / Math.max(0.01, state.primary.playbackRate)
          )
        );
        const maxStart = state.primary.startFrame + state.primary.durationInFrames - 1;
        let clampedStart = Math.max(minStart, Math.min(maxStart, snapped.frame));
        if (state.rollNeighbor) {
          // 左邻至少保留 1 帧
          clampedStart = Math.max(clampedStart, state.rollNeighbor.startFrame + 1);
        }
        const dur = Math.max(
          1,
          state.primary.startFrame + state.primary.durationInFrames - clampedStart
        );
        finalTrimStart = clampedStart;

        const key = `tl|${clampedStart}|${snapped.guideFrame ?? ""}`;
        if (key === lastPreviewKey) return;
        lastPreviewKey = key;

        setSnapGuideFrame(snapped.guideFrame);
        setLiveDrag({
          mode: "trim-left",
          itemId: state.primary.id,
          newStartFrame: clampedStart,
          newDurationInFrames: dur,
          rollId: state.rollNeighbor?.id,
          linkedIds,
        });
        setDragHudText(
          state.rollNeighbor
            ? `滚动切点 ${formatTimecode(clampedStart, timeline.fps)} · ${clampedStart - state.primary.startFrame > 0 ? "+" : ""}${clampedStart - state.primary.startFrame} 帧`
            : `入点 ${formatTimecode(clampedStart, timeline.fps)} · ${(dur / timeline.fps).toFixed(2)}s`
        );
      } else if (state.mode === "trim-right") {
        const rawEnd = state.primary.startFrame + state.primary.durationInFrames + deltaFrames;
        const snapped = snapEdgeFrame(state.snapPoints, rawEnd, snapThresholdFrames);
        let clampedEnd = Math.max(state.primary.startFrame + 1, snapped.frame);
        if (state.rollNeighbor) {
          const n = state.rollNeighbor;
          // 右邻至少保留 1 帧，且不能把右邻的入点拉到素材开头之前
          const minEnd = n.startFrame - Math.floor(n.srcInFrame / Math.max(0.05, n.playbackRate));
          clampedEnd = Math.max(minEnd, Math.min(n.startFrame + n.durationInFrames - 1, clampedEnd));
        }
        const dur = Math.max(1, clampedEnd - state.primary.startFrame);
        finalTrimEnd = clampedEnd;

        const key = `tr|${clampedEnd}|${snapped.guideFrame ?? ""}`;
        if (key === lastPreviewKey) return;
        lastPreviewKey = key;

        setSnapGuideFrame(snapped.guideFrame);
        setLiveDrag({
          mode: "trim-right",
          itemId: state.primary.id,
          newDurationInFrames: dur,
          rollId: state.rollNeighbor?.id,
          linkedIds,
        });
        const rollDelta = clampedEnd - (state.primary.startFrame + state.primary.durationInFrames);
        setDragHudText(
          state.rollNeighbor
            ? `滚动切点 ${formatTimecode(clampedEnd, timeline.fps)} · ${rollDelta > 0 ? "+" : ""}${rollDelta} 帧`
            : `出点 ${formatTimecode(clampedEnd, timeline.fps)} · ${(dur / timeline.fps).toFixed(2)}s`
        );
      } else if (state.mode === "fade-in") {
        const nextFade = Math.max(
          0,
          Math.min(
            Math.floor(state.primary.durationInFrames / 2),
            Math.round(state.primary.fadeInFrames + deltaFrames)
          )
        );
        finalFadeIn = nextFade;
        const key = `fi|${nextFade}`;
        if (key === lastPreviewKey) return;
        lastPreviewKey = key;

        setLiveDrag({ mode: "fade-in", itemId: state.primary.id, fadeInFrames: nextFade });
        setDragHudText(`淡入 ${nextFade} 帧 (${(nextFade / timeline.fps).toFixed(2)}s)`);
      } else if (state.mode === "fade-out") {
        const nextFade = Math.max(
          0,
          Math.min(
            Math.floor(state.primary.durationInFrames / 2),
            Math.round(state.primary.fadeOutFrames - deltaFrames)
          )
        );
        finalFadeOut = nextFade;
        const key = `fo|${nextFade}`;
        if (key === lastPreviewKey) return;
        lastPreviewKey = key;

        setLiveDrag({ mode: "fade-out", itemId: state.primary.id, fadeOutFrames: nextFade });
        setDragHudText(`淡出 ${nextFade} 帧 (${(nextFade / timeline.fps).toFixed(2)}s)`);
      }
    };

    const onMove = (ev: PointerEvent) => {
      latestEv = ev;
      updateHudTransform(ev.clientX, ev.clientY);
      if (!rafId) rafId = requestAnimationFrame(flushMove);
    };

    const onUp = () => {
      if (rafId) {
        cancelAnimationFrame(rafId);
        flushMove();
      }
      const state = dragRef.current;
      dragRef.current = null;
      setLiveDrag(null);
      setSnapGuideFrame(null);
      setHoverTrackId(null);
      setNewTrackDropZone(null);
      setDragHudText(null);

      // 仅在松手时一次性提交全局 ProjectDoc 改动，拖动全程 0 全局重渲染、0 GPU 阻塞
      if (state) {
        if (state.mode === "move") {
          if (state.groupItems.length > 1) {
            if (finalBatchDelta !== 0) {
              onMoveBatch(
                state.groupItems.map((g) => ({
                  itemId: g.id,
                  startFrame: g.startFrame + finalBatchDelta,
                }))
              );
            }
          } else if (pendingNewTrackKind) {
            onMoveItemToNewTrack(state.primary.id, pendingNewTrackKind, state.lastTargetFrame);
          } else if (
            state.lastTargetFrame !== state.primary.startFrame ||
            finalTrackId !== state.primary.trackId
          ) {
            onMoveItem(state.primary.id, state.lastTargetFrame, finalTrackId, state.solo);
          }
        } else if (state.mode === "trim-left" && finalTrimStart !== state.primary.startFrame) {
          if (state.rollNeighbor) {
            onRollCut(state.rollNeighbor.id, state.primary.id, finalTrimStart - state.primary.startFrame);
          } else {
            onTrimLeft(state.primary.id, finalTrimStart, state.solo);
          }
        } else if (
          state.mode === "trim-right" &&
          finalTrimEnd !== state.primary.startFrame + state.primary.durationInFrames
        ) {
          if (state.rollNeighbor) {
            onRollCut(
              state.primary.id,
              state.rollNeighbor.id,
              finalTrimEnd - (state.primary.startFrame + state.primary.durationInFrames)
            );
          } else {
            onTrimRight(state.primary.id, finalTrimEnd, state.solo);
          }
        } else if (state.mode === "fade-in" && finalFadeIn !== state.primary.fadeInFrames) {
          onUpdateItem(state.primary.id, { fadeInFrames: finalFadeIn });
        } else if (state.mode === "fade-out" && finalFadeOut !== state.primary.fadeOutFrames) {
          onUpdateItem(state.primary.id, { fadeOutFrames: finalFadeOut });
        }
      }

      onEndGesture();
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
    };

    window.addEventListener("pointermove", onMove, { passive: true });
    window.addEventListener("pointerup", onUp);
  };

  const selectedSet = new Set(timeline.selectedIds);

  const hasSmartActions = Boolean(
    onReframe || onNormalizeLoudness || onZoomJumpCuts || onRefineCuts
  );

  return (
    <section className="panel timeline-panel">
      <div className="timeline-toolbar">
        <div className="header-actions tl-toolbar-group">
          <div className="tool-mode-group" role="group" aria-label="剪辑工具模式">
            <button
              className={`btn-icon ${toolMode === "select" ? "active" : ""}`}
              onClick={() => onChangeToolMode("select")}
              title="选择指针模式 (A)"
              aria-label="选择模式"
            >
              <IconPointer size={14} />
            </button>
            <button
              className={`btn-icon ${toolMode === "blade" ? "active" : ""}`}
              onClick={() => onChangeToolMode("blade")}
              title="剃刀分割模式：点击片段任意位置一刀切开 (B)"
              aria-label="剃刀模式"
            >
              <IconScissors size={14} />
            </button>
          </div>

          <span className="toolbar-sep" aria-hidden="true" />

          <button
            className="btn-icon"
            onClick={() => onSplitAtPlayhead(false)}
            title="在播放头分割选中片段 (⌘B) · 批量分割全轨 (⇧⌘B)"
            aria-label="分割"
          >
            <IconSplit size={14} />
          </button>
          <button
            className="btn-icon"
            onClick={onTrimToPlayheadLeft}
            title="向左快裁：裁掉播放头左侧并波纹贴齐 (Q)"
            aria-label="左裁"
          >
            <IconTrimLeft size={14} />
          </button>
          <button
            className="btn-icon"
            onClick={onTrimToPlayheadRight}
            title="向右快裁：裁掉播放头右侧并波纹贴齐 (W)"
            aria-label="右裁"
          >
            <IconTrimRight size={14} />
          </button>
          <button
            className="btn-icon"
            onClick={onToggleDisabledSelected}
            disabled={timeline.selectedIds.length === 0}
            title="启用 / 停用选中片段 (V)"
            aria-label="启停片段"
          >
            <IconEyeOff size={14} />
          </button>
          <button
            className="btn-icon"
            onClick={onAddMarkerAtPlayhead}
            title="在播放头添加时间轴标记 (M)"
            aria-label="添加标记"
          >
            <IconMarker size={13} />
          </button>
          <button
            className="btn-icon danger-icon"
            onClick={onRippleDeleteSelected}
            disabled={timeline.selectedIds.length === 0}
            title="波纹删除：删除并自动左移后续片段补空 (⇧Delete)"
            aria-label="波纹删除"
          >
            <IconTrash size={14} />
          </button>

          {timelineList && timelineList.length > 1 && onSwitchTimeline && (
            <>
              <span className="toolbar-sep" aria-hidden="true" />
              <select
                className="quality-select timeline-switcher"
                value={timeline.id}
                onChange={(e) => onSwitchTimeline(e.target.value)}
                title="切换时间轴（如 AI 生成的高光切片）"
              >
                {timelineList.map((t) => (
                  <option key={t.id} value={t.id}>
                    {t.name}
                  </option>
                ))}
              </select>
            </>
          )}

          {hasSmartActions && (
            <>
              <span className="toolbar-sep" aria-hidden="true" />
              <div className="tl-popover-wrap">
                <button
                  className={`btn-pill ${openToolbarMenu === "smart" ? "active" : ""}`}
                  onClick={() => setOpenToolbarMenu((m) => (m === "smart" ? null : "smart"))}
                  title="智能成片增强工具"
                >
                  <IconSparkles size={12} />
                  <span>智能增强</span>
                  <IconChevronDown size={11} />
                </button>
                {openToolbarMenu === "smart" && (
                  <div className="popover-menu popover-up">
                    {onRefineCuts && (
                      <button
                        onClick={() => {
                          setOpenToolbarMenu(null);
                          onRefineCuts();
                        }}
                        title="按源音频把口播轨切点吸附到真实静音，补回被吞字尾/字头"
                      >
                        <span>修复切点静音吸附</span>
                      </button>
                    )}
                    {onZoomJumpCuts && (
                      <button
                        onClick={() => {
                          setOpenToolbarMenu(null);
                          onZoomJumpCuts();
                        }}
                        title="在口播跳剪处自动交替推近 12%，自然掩盖跳剪"
                      >
                        <span>跳剪自动推近</span>
                      </button>
                    )}
                    {onNormalizeLoudness && (
                      <button
                        onClick={() => {
                          setOpenToolbarMenu(null);
                          onNormalizeLoudness();
                        }}
                        title="按 EBU R128 统一响度：人声 -16 LUFS / 背景音乐 -28 LUFS"
                      >
                        <span>EBU R128 响度标准化</span>
                      </button>
                    )}
                    {onReframe && (
                      <button
                        onClick={() => {
                          setOpenToolbarMenu(null);
                          onReframe();
                        }}
                        title="复制为 9:16 竖屏时间轴并智能居中主讲人脸"
                      >
                        <span>一键转 9:16 竖屏</span>
                      </button>
                    )}
                  </div>
                )}
              </div>
            </>
          )}
        </div>

        <div className="header-actions tl-toolbar-group">
          <button
            className={`btn-icon ${snapEnabled ? "active" : ""}`}
            onClick={onToggleSnap}
            title="开启 / 关闭磁性吸附 (N)"
            aria-label="磁性吸附"
          >
            <IconMagnet size={14} />
          </button>
          <button
            className={`btn-icon ${timeline.magnetic !== false ? "active" : ""}`}
            onClick={onToggleMagnetic}
            title="主轨磁吸：主视频轨片段自动首尾相接，上层素材跟随移动"
            aria-label="主轨磁吸"
          >
            <IconLink size={14} />
          </button>

          <span className="toolbar-sep" aria-hidden="true" />

          <div className="tl-popover-wrap">
            <button
              className={`btn-pill ${openToolbarMenu === "tracks" ? "active" : ""}`}
              onClick={() => setOpenToolbarMenu((m) => (m === "tracks" ? null : "tracks"))}
              title="新建轨道与导入导出 SRT 字幕"
            >
              <IconPlus size={12} />
              <span>轨道 / 字幕</span>
              <IconChevronDown size={11} />
            </button>
            {openToolbarMenu === "tracks" && (
              <div className="popover-menu popover-up popover-right">
                <button
                  onClick={() => {
                    setOpenToolbarMenu(null);
                    onAddTrack("video");
                  }}
                >
                  <IconPlus size={13} />
                  <span>新建视频轨</span>
                </button>
                <button
                  onClick={() => {
                    setOpenToolbarMenu(null);
                    onAddTrack("audio");
                  }}
                >
                  <IconPlus size={13} />
                  <span>新建音频轨</span>
                </button>
                <div className="popover-divider" />
                <button
                  onClick={() => {
                    setOpenToolbarMenu(null);
                    onImportSrt();
                  }}
                >
                  <IconCaptions size={13} />
                  <span>导入 SRT 字幕</span>
                </button>
                <button
                  onClick={() => {
                    setOpenToolbarMenu(null);
                    onExportSrt();
                  }}
                >
                  <IconCaptions size={13} />
                  <span>导出 SRT 字幕</span>
                </button>
              </div>
            )}
          </div>

          <span className="toolbar-sep" aria-hidden="true" />

          <button
            className="btn-icon"
            onClick={fitTimelineToViewport}
            title="一键适配整条时间轴 (⇧Z)"
            aria-label="适配整屏"
          >
            <IconFit size={14} />
          </button>
          <label className="zoom-control" title="⌘+/⌘- 或 ⌘+滚轮以鼠标位置为中心缩放">
            <input
              type="range"
              min={18}
              max={240}
              step={4}
              value={pxPerSecond}
              onChange={(e) => setPxPerSecond(Number(e.target.value))}
            />
          </label>
        </div>
      </div>

      {compoundPath && compoundPath.length > 1 && onExitCompound && (
        <div className="compound-breadcrumbs" role="navigation" aria-label="复合片段层级">
          <button
            className="btn-pill"
            onClick={() => onExitCompound(compoundPath[compoundPath.length - 2].id)}
            title="返回上一层时间轴"
          >
            ← 返回
          </button>
          {compoundPath.map((p, idx) => (
            <span key={p.id} className="compound-crumb">
              {idx > 0 && <span className="compound-crumb-sep">›</span>}
              {idx === compoundPath.length - 1 ? (
                <strong>{p.name}</strong>
              ) : (
                <button className="btn-link" onClick={() => onExitCompound(p.id)}>
                  {p.name}
                </button>
              )}
            </span>
          ))}
          <span className="compound-crumb-hint">正在编辑复合片段：改动会同步到所有引用它的位置</span>
        </div>
      )}

      <div className="timeline-body">
        <div className="track-headers" ref={trackHeadersRef}>
          <div className="ruler-corner">轨道 · {timeline.trackOrder.length}</div>
          {timeline.trackOrder.map((trackId) => {
            const flags = timeline.tracks[trackId];
            if (!flags) return null;
            const isEmpty = !timeline.items.some((i) => i.trackId === trackId);
            return (
              <div
                key={trackId}
                className={`track-header ${flags.kind} ${hoverTrackId === trackId ? "drop-target" : ""}`}
              >
                <span className="track-name mono">{trackId}</span>
                <div className="track-flags">
                  <button
                    className={`flag-btn ${flags.hidden ? "on" : ""}`}
                    onClick={() => onToggleTrackFlag(trackId, "hidden")}
                    title={flags.hidden ? "取消隐藏轨道" : "隐藏轨道"}
                    aria-label="隐藏轨道"
                  >
                    {flags.hidden ? <IconEyeOff size={12} /> : <IconEye size={12} />}
                  </button>
                  <button
                    className={`flag-btn ${flags.muted ? "on" : ""}`}
                    onClick={() => onToggleTrackFlag(trackId, "muted")}
                    title={flags.muted ? "取消轨道静音" : "静音轨道"}
                    aria-label="静音轨道"
                  >
                    {flags.muted ? <IconVolumeMute size={12} /> : <IconVolume size={12} />}
                  </button>
                  <button
                    className={`flag-btn ${flags.locked ? "on" : ""}`}
                    onClick={() => onToggleTrackFlag(trackId, "locked")}
                    title={flags.locked ? "解锁轨道" : "锁定轨道"}
                    aria-label="锁定轨道"
                  >
                    <IconLock size={12} />
                  </button>
                  {flags.kind === "audio" && (
                    <button
                      className={`flag-btn ${flags.ducking ? "on accent-on" : ""}`}
                      onClick={() => onToggleTrackFlag(trackId, "ducking")}
                      title="自动闪避：有人声时压低本轨音量 (-12dB)"
                      aria-label="自动闪避"
                    >
                      <IconDucking size={12} />
                    </button>
                  )}
                  {isEmpty && (
                    <button
                      className="flag-btn"
                      onClick={() => onRemoveTrack(trackId)}
                      title="删除空轨道"
                      aria-label="删除空轨道"
                    >
                      <IconClose size={11} />
                    </button>
                  )}
                </div>
              </div>
            );
          })}
        </div>

        <div
          className={`timeline-scroll ${toolMode === "blade" ? "blade-cursor" : ""}`}
          ref={tracksContainerRef}
          onScroll={(e) => {
            syncViewport();
            if (trackHeadersRef.current) {
              trackHeadersRef.current.scrollTop = e.currentTarget.scrollTop;
            }
          }}
          onWheel={handleTimelineWheel}
          onPointerMove={(e) => {
            if (toolMode === "blade") {
              const clientX = e.clientX;
              if (bladeRafRef.current) return;
              bladeRafRef.current = requestAnimationFrame(() => {
                bladeRafRef.current = 0;
                const raw = frameFromClientX(clientX);
                const playheadPoint: SnapPoint = { frame: playheadStore.get(), type: "playhead" };
                const hit = snapEdgeFrame([playheadPoint, ...bladeSnapPoints], raw, snapThresholdFrames);
                setBladeHoverFrame((prev) => (prev === hit.frame ? prev : hit.frame));
              });
            }
          }}
          onPointerLeave={() => {
            if (toolMode === "blade") setBladeHoverFrame(null);
          }}
          onPointerDown={handleCanvasPointerDown}
          onContextMenu={(e) => {
            if ((e.target as HTMLElement).closest(".clip-block")) return;
            e.preventDefault();
            setContextMenu({
              kind: "empty",
              x: e.clientX,
              y: e.clientY,
              frame: frameFromClientX(e.clientX),
            });
          }}
        >
          <div className="timeline-canvas" style={{ width: `${contentWidthPx}px` }}>
            <div className="time-ruler" onPointerDown={startRulerScrub}>
              {rulerTicks.map((sec) => (
                <div
                  key={sec}
                  className="ruler-tick"
                  style={{ left: `${sec * pxPerSecond}px` }}
                >
                  <span>{formatRulerLabel(sec)}</span>
                </div>
              ))}
              {timeline.markers
                .filter((mk) => mk.fromFrame >= visRange.from && mk.fromFrame <= visRange.to)
                .map((mk) => (
                <button
                  key={mk.id}
                  className="ruler-marker"
                  style={{ left: `${mk.fromFrame * pxPerFrame}px` }}
                  title={`${mk.label} (${formatTimecode(mk.fromFrame, timeline.fps)}) · 左键跳转 / 右键删除`}
                  onPointerDown={(e) => {
                    e.stopPropagation();
                    if (e.button === 0) onSeekFrame(mk.fromFrame);
                  }}
                  onContextMenu={(e) => {
                    e.preventDefault();
                    e.stopPropagation();
                    onRemoveMarker(mk.id);
                  }}
                >
                  ◆
                </button>
              ))}
            </div>

            {newTrackDropZone && newTrackDropZone !== "audio" && (
              <div className="new-track-drop-banner top">
                + 释放鼠标：自动新建 {newTrackDropZone.toUpperCase()} 轨道并放入此处
              </div>
            )}

            {timeline.trackOrder.map((trackId) => {
              const flags = timeline.tracks[trackId];
              if (!flags) return null;
              const trackItems = (itemsByTrack.get(trackId) ?? []).filter(
                (item) =>
                  isPinnedByDrag(item.id) ||
                  rangeIntersects(item.startFrame, item.startFrame + item.durationInFrames, visRange)
              );
              const showGhostHere =
                assetPreview && assetPreview.compatible && assetPreview.trackId === trackId;

              return (
                <div
                  key={trackId}
                  data-track-id={trackId}
                  className={`track-lane ${flags.kind} ${flags.locked ? "locked" : ""} ${
                    flags.hidden ? "hidden-lane" : ""
                  } ${hoverTrackId === trackId ? "drop-target" : ""}`}
                >
                  {trackItems.map((item) => {
                    let effectiveStart = item.startFrame;
                    let effectiveDur = item.durationInFrames;
                    let effectiveFadeIn = item.fadeInFrames;
                    let effectiveFadeOut = item.fadeOutFrames;
                    let dragTransform: string | undefined;
                    let isDraggingThis = false;

                    if (liveDrag) {
                      if (liveDrag.mode === "move" && liveDrag.itemIds.has(item.id)) {
                        isDraggingThis = true;
                        const dxPx = liveDrag.deltaFrames * pxPerFrame;
                        const dyPx = liveDrag.deltaLaneIndex * TRACK_HEIGHT;
                        dragTransform = `translate3d(${dxPx}px, ${dyPx}px, 0)`;
                      } else if (liveDrag.mode === "trim-left" && liveDrag.itemId === item.id) {
                        isDraggingThis = true;
                        effectiveStart = liveDrag.newStartFrame;
                        effectiveDur = liveDrag.newDurationInFrames;
                      } else if (liveDrag.mode === "trim-left" && liveDrag.linkedIds?.has(item.id)) {
                        // 关联片段跟随修剪：入点与主片段对齐
                        isDraggingThis = true;
                        effectiveStart = liveDrag.newStartFrame;
                        effectiveDur = Math.max(1, item.startFrame + item.durationInFrames - liveDrag.newStartFrame);
                      } else if (liveDrag.mode === "trim-left" && liveDrag.rollId === item.id) {
                        // 滚动编辑：左邻的出点跟着切点走
                        isDraggingThis = true;
                        effectiveDur = Math.max(1, liveDrag.newStartFrame - item.startFrame);
                      } else if (liveDrag.mode === "trim-right" && liveDrag.itemId === item.id) {
                        isDraggingThis = true;
                        effectiveDur = liveDrag.newDurationInFrames;
                      } else if (liveDrag.mode === "trim-right" && (liveDrag.linkedIds?.has(item.id) || liveDrag.rollId === item.id)) {
                        const primary = timeline.items.find((i) => i.id === liveDrag.itemId);
                        if (primary) {
                          const newEnd = primary.startFrame + liveDrag.newDurationInFrames;
                          isDraggingThis = true;
                          if (liveDrag.rollId === item.id) {
                            // 滚动编辑：右邻的入点跟着切点走
                            effectiveStart = newEnd;
                            effectiveDur = Math.max(1, item.startFrame + item.durationInFrames - newEnd);
                          } else {
                            effectiveDur = Math.max(1, newEnd - item.startFrame);
                          }
                        }
                      } else if (liveDrag.mode === "fade-in" && liveDrag.itemId === item.id) {
                        isDraggingThis = true;
                        effectiveFadeIn = liveDrag.fadeInFrames;
                      } else if (liveDrag.mode === "fade-out" && liveDrag.itemId === item.id) {
                        isDraggingThis = true;
                        effectiveFadeOut = liveDrag.fadeOutFrames;
                      }
                    }

                    const left = effectiveStart * pxPerFrame;
                    const width = Math.max(2, effectiveDur * pxPerFrame);
                    const isCompactClip = width < 18;
                    const isSelected = selectedSet.has(item.id);
                    const fadeInW = Math.min(width * 0.48, effectiveFadeIn * pxPerFrame);
                    const fadeOutW = Math.min(width * 0.48, effectiveFadeOut * pxPerFrame);
                    const durText = `${(effectiveDur / timeline.fps).toFixed(1)}s`;
                    const fpsSafe = Math.max(1, timeline.fps);
                    const srcStartSec =
                      (item.srcInFrame + srcOffset(item, effectiveStart - item.startFrame)) / fpsSafe;

                    return (
                      <div
                        key={item.id}
                        className={`clip-block ${item.kind} ${isCompactClip ? "compact-clip" : ""} ${
                          isSelected ? "selected" : ""
                        } ${item.disabled ? "disabled-clip" : ""} ${
                          isDraggingThis ? "dragging-clip" : ""
                        }`}
                        style={{
                          left: `${left}px`,
                          width: `${width}px`,
                          ...(dragTransform ? { transform: dragTransform } : {}),
                        }}
                        onPointerDown={(e) => {
                          if (toolMode === "blade" && e.button === 0) {
                            e.stopPropagation();
                            const cutFrame = bladeHoverFrame ?? frameFromClientX(e.clientX);
                            onSplitClipAtFrame(item.id, cutFrame);
                            return;
                          }
                          startClipDrag(e, item, "move");
                        }}
                        onDoubleClick={(e) => {
                          if (item.kind === "sequence" && onEnterCompound) {
                            e.stopPropagation();
                            onEnterCompound(item.id);
                          }
                        }}
                        onContextMenu={(e) => {
                          e.preventDefault();
                          e.stopPropagation();
                          if (!selectedSet.has(item.id)) {
                            onSelectItems([item.id]);
                          }
                          setContextMenu({ kind: "clip", x: e.clientX, y: e.clientY, item });
                        }}
                      >
                        {!isCompactClip && (
                          <div
                            className="trim-handle left"
                            onPointerDown={(e) => startClipDrag(e, item, "trim-left")}
                            title="拖动修剪左侧入点（⌥ 拖动：与左边相邻片段一起滚动切点，可做 J/L 剪辑）"
                          />
                        )}

                        {fadeInW > 1 && (
                          <div className="fade-ramp left" style={{ width: `${fadeInW}px` }} />
                        )}
                        {fadeOutW > 1 && (
                          <div className="fade-ramp right" style={{ width: `${fadeOutW}px` }} />
                        )}

                        {width >= 42 && (
                          <>
                            <span
                              className="fade-knob left"
                              style={{ left: `${Math.max(4, fadeInW)}px` }}
                              onPointerDown={(e) => startClipDrag(e, item, "fade-in")}
                              title="拖动调整淡入时长"
                            />
                            <span
                              className="fade-knob right"
                              style={{ right: `${Math.max(4, fadeOutW)}px` }}
                              onPointerDown={(e) => startClipDrag(e, item, "fade-out")}
                              title="拖动调整淡出时长"
                            />
                          </>
                        )}

                        {item.transform.keyframes?.length
                          ? keyframeFrames(item.transform).map((f) => {
                              const dragging = kfDrag && kfDrag.itemId === item.id && kfDrag.frames.has(f);
                              const shown = dragging ? f + kfDrag.delta : f;
                              const selKey = `${item.id}:${f}`;
                              return (
                                <span
                                  key={f}
                                  className={`clip-kf${kfSel.has(selKey) ? " selected" : ""}`}
                                  style={{ left: `${shown * pxPerFrame}px` }}
                                  title="关键帧：点击跳转，拖动调整时间；⇧ / ⌘ 点击多选后一起拖动"
                                  onPointerDown={(e) => {
                                    if (e.button !== 0) return;
                                    e.stopPropagation();
                                    const additive = e.shiftKey || e.metaKey || e.ctrlKey;
                                    let sel = kfSel;
                                    if (additive) {
                                      sel = new Set(kfSel);
                                      if (sel.has(selKey)) sel.delete(selKey);
                                      else sel.add(selKey);
                                    } else if (!kfSel.has(selKey)) {
                                      sel = new Set([selKey]);
                                    }
                                    setKfSel(sel);
                                    // 一起拖动同一片段里选中的关键帧
                                    const frames = new Set(
                                      Array.from(sel)
                                        .filter((k) => k.startsWith(`${item.id}:`))
                                        .map((k) => Number(k.slice(item.id.length + 1)))
                                    );
                                    if (!frames.has(f)) return;
                                    const startX = e.clientX;
                                    let delta = 0;
                                    const onMove = (ev: PointerEvent) => {
                                      delta = moveKeyframeFrames(
                                        item.transform,
                                        Array.from(frames),
                                        Math.round((ev.clientX - startX) / pxPerFrame),
                                        item.durationInFrames
                                      ).delta;
                                      setKfDrag({ itemId: item.id, frames, delta });
                                    };
                                    const onUp = () => {
                                      window.removeEventListener("pointermove", onMove);
                                      window.removeEventListener("pointerup", onUp);
                                      setKfDrag(null);
                                      if (delta !== 0) {
                                        const moved = moveKeyframeFrames(item.transform, Array.from(frames), delta, item.durationInFrames);
                                        onUpdateItem(item.id, { transform: moved.transform });
                                        setKfSel(new Set(Array.from(frames).map((fr) => `${item.id}:${fr + moved.delta}`)));
                                      } else if (!additive) {
                                        onSeekFrame(item.startFrame + f);
                                      }
                                    };
                                    window.addEventListener("pointermove", onMove);
                                    window.addEventListener("pointerup", onUp);
                                  }}
                                >
                                  ◆
                                </span>
                              );
                            })
                          : null}

                        {item.sourceAssetId && waveforms[item.sourceAssetId] ? (
                          <ClipWaveform
                            data={waveforms[item.sourceAssetId]}
                            srcStartSec={srcStartSec}
                            srcEndSec={(item.srcInFrame + srcOffset(item, effectiveStart - item.startFrame + effectiveDur)) / fpsSafe}
                            clipWidthPx={width}
                            visibleFromPx={visibleFromPx - left}
                            visibleToPx={visibleToPx - left}
                          />
                        ) : null}

                        {!isCompactClip && (
                          <span className="clip-label">
                            {item.disabled ? "[停用] " : ""}
                            {item.linkGroup ? "🔗 " : ""}
                            {item.audioDetached ? "🔇 " : ""}
                            {item.label ?? item.text ?? item.kind}
                          </span>
                        )}
                        {width >= 58 && <span className="clip-dur-badge mono">{durText}</span>}

                        {!isCompactClip && (
                          <div
                            className="trim-handle right"
                            onPointerDown={(e) => startClipDrag(e, item, "trim-right")}
                            title="拖动修剪右侧出点（⌥ 拖动：与右边相邻片段一起滚动切点，可做 J/L 剪辑）"
                          />
                        )}
                      </div>
                    );
                  })}

                  {resolvedTransitions
                    .filter(
                      (t) =>
                        t.outgoing.trackId === trackId &&
                        rangeIntersects(t.startFrame, t.endFrame, visRange)
                    )
                    .map((t) => (
                      <div
                        key={t.transition.id}
                        className="transition-badge"
                        style={{
                          left: `${t.startFrame * pxPerFrame}px`,
                          width: `${Math.max(12, (t.endFrame - t.startFrame) * pxPerFrame)}px`,
                        }}
                        title={`${transitionLabel(t.transition.type)} · ${(
                          (t.endFrame - t.startFrame) /
                          Math.max(1, timeline.fps)
                        ).toFixed(2)}s（选中前一片段可在属性面板修改）`}
                      >
                        ⧓
                      </div>
                    ))}

                  {showGhostHere && draggingAsset && (
                    <div
                      className={`clip-ghost ${assetToClipKind(draggingAsset.asset.kind)}`}
                      style={{
                        left: `${assetPreview.startFrame * pxPerFrame}px`,
                        width: `${Math.max(16, assetPreview.durationInFrames * pxPerFrame)}px`,
                      }}
                    >
                      <span>
                        {draggingAsset.asset.name} ·{" "}
                        {formatTimecode(assetPreview.startFrame, timeline.fps)}
                      </span>
                    </div>
                  )}
                </div>
              );
            })}

            {newTrackDropZone && (
              <div className="new-track-drop-banner bottom">
                + 释放鼠标：自动新建 {newTrackDropZone.toUpperCase()} 轨道并放入此处
              </div>
            )}

            {marquee && (
              <div
                className="marquee-box"
                style={{
                  left: `${marquee.left}px`,
                  top: `${marquee.top}px`,
                  width: `${marquee.width}px`,
                  height: `${marquee.height}px`,
                }}
              />
            )}

            {snapGuideFrame !== null && (
              <div
                className="snap-guide-line"
                style={{ left: `${snapGuideFrame * pxPerFrame}px` }}
              />
            )}

            {toolMode === "blade" && bladeHoverFrame !== null && (
              <div
                className="blade-guide-line"
                style={{ left: `${bladeHoverFrame * pxPerFrame}px` }}
              />
            )}

            <PlayheadLine store={playheadStore} pxPerFrame={pxPerFrame} scrollRef={tracksContainerRef} />
          </div>
        </div>
      </div>

      {dragHudText && (
        <div
          ref={dragHudRef}
          className="drag-timecode-hud mono"
          style={{
            transform: `translate3d(${dragHudPosRef.current.x}px, ${dragHudPosRef.current.y}px, 0)`,
          }}
        >
          {dragHudText}
        </div>
      )}

      {contextMenu && (
        <div
          className="ctx-menu"
          ref={ctxMenuRef}
          style={{ left: `${ctxMenuPos?.x ?? contextMenu.x}px`, top: `${ctxMenuPos?.y ?? contextMenu.y}px` }}
          onPointerDown={(e) => e.stopPropagation()}
        >
          {contextMenu.kind === "clip" ? (
            <>
              <button
                onClick={() => {
                  onSplitAtPlayhead(false);
                  setContextMenu(null);
                }}
              >
                ✂ 在播放头分割 <kbd>⌘B</kbd>
              </button>
              <button
                onClick={() => {
                  onTrimToPlayheadLeft();
                  setContextMenu(null);
                }}
              >
                ◧ 向左快裁（去头贴齐） <kbd>Q</kbd>
              </button>
              <button
                onClick={() => {
                  onTrimToPlayheadRight();
                  setContextMenu(null);
                }}
              >
                ◨ 向右快裁（去尾贴齐） <kbd>W</kbd>
              </button>
              <button
                onClick={() => {
                  onToggleDisabledSelected();
                  setContextMenu(null);
                }}
              >
                {contextMenu.item.disabled ? "启用片段" : "停用（屏蔽）片段"} <kbd>V</kbd>
              </button>
              <hr />
              <button
                onClick={() => {
                  onCopySelected();
                  setContextMenu(null);
                }}
              >
                复制 <kbd>⌘C</kbd>
              </button>
              <button
                onClick={() => {
                  onCutSelected();
                  setContextMenu(null);
                }}
              >
                剪切 <kbd>⌘X</kbd>
              </button>
              <button
                onClick={() => {
                  onDuplicateItem(contextMenu.item.id);
                  setContextMenu(null);
                }}
              >
                快速副本 <kbd>⌘D</kbd>
              </button>
              {contextMenu.item.kind === "video" && (
                <button
                  onClick={() => {
                    onFreezeFrame(contextMenu.item.id);
                    setContextMenu(null);
                  }}
                  title="在播放头处插入 3 秒静帧，后面的内容顺延"
                >
                  定格帧（3 秒）
                </button>
              )}
              {contextMenu.item.kind === "sequence" && onEnterCompound && (
                <button
                  onClick={() => {
                    onEnterCompound(contextMenu.item.id);
                    setContextMenu(null);
                  }}
                  title="进入复合片段内部编辑（也可双击片段）"
                >
                  进入复合片段编辑
                </button>
              )}
              {contextMenu.item.kind === "sequence" ? (
                <button
                  onClick={() => {
                    onUnpackCompound(contextMenu.item.id);
                    setContextMenu(null);
                  }}
                  title="把复合片段里的片段放回时间轴"
                >
                  解包复合片段
                </button>
              ) : (
                <button
                  onClick={() => {
                    onPackCompound(
                      timeline.selectedIds.includes(contextMenu.item.id) ? timeline.selectedIds : [contextMenu.item.id]
                    );
                    setContextMenu(null);
                  }}
                  title="把选中的片段打包成一个复合片段（整体移动、加效果）"
                >
                  打包为复合片段{timeline.selectedIds.length > 1 && timeline.selectedIds.includes(contextMenu.item.id) ? `（${timeline.selectedIds.length} 个）` : ""}
                </button>
              )}
              {(contextMenu.item.kind === "video" || contextMenu.item.kind === "audio") && (
                <button
                  onClick={() => {
                    onReverse(contextMenu.item.id);
                    setContextMenu(null);
                  }}
                  title={contextMenu.item.reversedFrom ? "恢复为正放" : "画面与声音都倒放（会生成一段倒序文件）"}
                >
                  {contextMenu.item.reversedFrom ? "取消倒放" : "倒放"}
                </button>
              )}
              <button
                onClick={() => {
                  onMoveItemToNewTrack(
                    contextMenu.item.id,
                    defaultTrackKindForClip(contextMenu.item.kind),
                    contextMenu.item.startFrame
                  );
                  setContextMenu(null);
                }}
              >
                ⬆ 移至新建轨道
              </button>
              <button
                onClick={() => {
                  onUpdateItem(contextMenu.item.id, {
                    transform: defaultClipTransform(),
                    filters: defaultClipFilters(),
                  });
                  setContextMenu(null);
                }}
              >
                ↺ 重置画面变换与调色
              </button>
              {(contextMenu.item.kind === "video" || contextMenu.item.linkGroup) && <hr />}
              {contextMenu.item.kind === "video" && contextMenu.item.sourceAssetId && !contextMenu.item.audioDetached && (
                <button
                  onClick={() => {
                    onDetachAudio(
                      Array.from(new Set([contextMenu.item.id, ...timeline.selectedIds]))
                    );
                    setContextMenu(null);
                  }}
                >
                  🔊 分离音频
                </button>
              )}
              {contextMenu.item.kind === "video" && contextMenu.item.audioDetached && (
                <button
                  onClick={() => {
                    onReattachAudio([contextMenu.item.id]);
                    setContextMenu(null);
                  }}
                >
                  ↩ 恢复原声（删除分离的音频）
                </button>
              )}
              {contextMenu.item.linkGroup && (
                <button
                  onClick={() => {
                    onUnlinkItems([contextMenu.item.id]);
                    setContextMenu(null);
                  }}
                >
                  ⛓ 取消关联（音视频各自编辑）
                </button>
              )}
              {contextMenu.item.kind === "video" &&
                timeline.items.some(
                  (i) =>
                    i.trackId === contextMenu.item.trackId &&
                    i.kind === "video" &&
                    i.startFrame + i.durationInFrames === contextMenu.item.startFrame
                ) && (
                  <>
                    <button
                      title="下一段的声音提前 0.5 秒进入，画面切点后移（自动分离音频）"
                      onClick={() => {
                        onJLCut(contextMenu.item.id, "J");
                        setContextMenu(null);
                      }}
                    >
                      J 剪辑：声音先进 0.5s
                    </button>
                    <button
                      title="上一段的声音延续 0.5 秒，画面切点前移（自动分离音频）"
                      onClick={() => {
                        onJLCut(contextMenu.item.id, "L");
                        setContextMenu(null);
                      }}
                    >
                      L 剪辑：声音延续 0.5s
                    </button>
                  </>
                )}
              <hr />
              <button
                className="danger"
                onClick={() => {
                  onRippleDeleteSelected();
                  setContextMenu(null);
                }}
              >
                ⚡ 波纹删除（自动补空） <kbd>⇧Del</kbd>
              </button>
              <button
                className="danger"
                onClick={() => {
                  onDeleteSelected();
                  setContextMenu(null);
                }}
              >
                删除 <kbd>Del</kbd>
              </button>
            </>
          ) : (
            <>
              <button
                disabled={!hasClipboard}
                onClick={() => {
                  onPasteAtFrame(contextMenu.frame);
                  setContextMenu(null);
                }}
              >
                粘贴到此位置 ({formatTimecode(contextMenu.frame, timeline.fps)})
              </button>
              <button
                onClick={() => {
                  onAddTextAtFrame(contextMenu.frame);
                  setContextMenu(null);
                }}
              >
                + 在此处添加文字/字幕层
              </button>
              <hr />
              <button
                onClick={() => {
                  onAddTrack("video");
                  setContextMenu(null);
                }}
              >
                + 新建视频轨
              </button>
              <button
                onClick={() => {
                  onAddTrack("audio");
                  setContextMenu(null);
                }}
              >
                + 新建音频轨
              </button>
            </>
          )}
        </div>
      )}
    </section>
  );
});
