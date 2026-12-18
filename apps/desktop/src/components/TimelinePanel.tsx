import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { resolveTransitions, transitionLabel } from "../editor/transitions";
import { defaultTrackKindForClip, isClipCompatibleWithTrack } from "../editor/reducer";
import type { EditorToolMode } from "../editor/shortcuts";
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
  waveforms: Record<string, number[]>;
  playheadFrame: number;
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
  onSelectItems: (itemIds: string[]) => void;
  onBeginGesture: () => void;
  onEndGesture: () => void;
  onMoveItem: (itemId: string, startFrame: number, trackId?: string) => void;
  onMoveBatch: (moves: Array<{ itemId: string; startFrame: number; trackId?: string }>) => void;
  onMoveItemToNewTrack: (itemId: string, kind: TrackKind, startFrame: number) => void;
  onTrimLeft: (itemId: string, newStartFrame: number) => void;
  onTrimRight: (itemId: string, newEndFrame: number) => void;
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
    }
  | {
      mode: "trim-right";
      itemId: string;
      newDurationInFrames: number;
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

/** 单 <svg> <path> 波形渲染（替代 64 个 <span> DOM 节点，彻底消除高频 Diff 开销） */
const ClipWaveform = memo(function ClipWaveform({ peaks }: { peaks: number[] }) {
  const pathD = useMemo(() => {
    let d = "";
    const n = peaks.length;
    for (let i = 0; i < n; i += 1) {
      const h = Math.max(12, Math.round(peaks[i] * 100));
      const y = 100 - h;
      d += `M${i} 100V${y}h0.68V100Z`;
    }
    return d;
  }, [peaks]);

  return (
    <svg
      className="clip-waveform-svg"
      viewBox={`0 0 ${Math.max(1, peaks.length)} 100`}
      preserveAspectRatio="none"
      aria-hidden="true"
    >
      <path d={pathD} fill="#e2e8f0" />
    </svg>
  );
});

export const TimelinePanel = memo(function TimelinePanel({
  timeline,
  waveforms,
  playheadFrame,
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
  onAddTextAtFrame,
  onAddTrack,
  onRemoveTrack,
  onToggleTrackFlag,
  onImportSrt,
  onExportSrt,
}: TimelinePanelProps) {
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

  const tracksContainerRef = useRef<HTMLDivElement | null>(null);
  const trackHeadersRef = useRef<HTMLDivElement | null>(null);
  const dragHudRef = useRef<HTMLDivElement | null>(null);
  const dragHudPosRef = useRef<{ x: number; y: number }>({ x: 0, y: 0 });
  const bladeRafRef = useRef<number>(0);
  const dragRef = useRef<DragState | null>(null);

  const pxPerFrame = pxPerSecond / Math.max(1, timeline.fps);
  const totalFrames = Math.max(
    timeline.fps * 35,
    getTimelineEndFrame(timeline) + timeline.fps * 12
  );
  const contentWidthPx = Math.ceil(totalFrames * pxPerFrame);
  const snapThresholdFrames = snapEnabled ? Math.max(2, Math.round(10 / pxPerFrame)) : 0;

  const fitTimelineToViewport = useCallback(() => {
    const el = tracksContainerRef.current;
    if (!el) return;
    const endFrames = Math.max(timeline.fps * 5, getTimelineEndFrame(timeline));
    const endSec = endFrames / Math.max(1, timeline.fps);
    const availableW = Math.max(200, el.clientWidth - 48);
    const fitted = Math.max(18, Math.min(240, Math.floor(availableW / endSec)));
    setPxPerSecond(fitted);
    el.scrollLeft = 0;
  }, [timeline]);

  // 响应键盘缩放指令（⌘+ / ⌘- / ⇧Z 适配整屏）
  useEffect(() => {
    if (!zoomCommand) return;
    if (zoomCommand.kind === "in") {
      setPxPerSecond((p) => Math.min(240, Math.round(p * 1.25)));
    } else if (zoomCommand.kind === "out") {
      setPxPerSecond((p) => Math.max(18, Math.round(p * 0.8)));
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
    return collectTimelineSnapPoints(timeline, { playheadFrame });
  }, [playheadFrame, timeline, toolMode]);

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
    const stepSec = pxPerSecond >= 110 ? 1 : pxPerSecond >= 45 ? 2 : 5;
    const ticks: number[] = [];
    const maxSec = Math.ceil(totalFrames / timeline.fps);
    for (let s = 0; s <= maxSec; s += stepSec) {
      ticks.push(s);
    }
    return ticks;
  }, [pxPerSecond, totalFrames, timeline.fps]);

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
    const points = collectTimelineSnapPoints(timeline, { playheadFrame });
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
    playheadFrame,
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
      const nextPxPerSec = Math.max(18, Math.min(240, Math.round(pxPerSecond * factor)));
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
    let activeIds = timeline.selectedIds;
    if (isMultiMod && mode === "move") {
      if (activeIds.includes(item.id)) {
        activeIds = activeIds.filter((id) => id !== item.id);
      } else {
        activeIds = [...activeIds, item.id];
      }
      onSelectItems(activeIds);
      if (!activeIds.includes(item.id)) return;
    } else if (!activeIds.includes(item.id)) {
      activeIds = [item.id];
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
      playheadFrame,
      excludeItemIds: groupItems.map((g) => g.id),
    });

    dragRef.current = {
      mode,
      primary: item,
      groupItems,
      originClientX: e.clientX,
      snapPoints,
      lockedSnap: null,
      lastTargetFrame: item.startFrame,
    };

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
        const clampedStart = Math.max(minStart, Math.min(maxStart, snapped.frame));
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
        });
        setDragHudText(
          `入点 ${formatTimecode(clampedStart, timeline.fps)} · ${(dur / timeline.fps).toFixed(2)}s`
        );
      } else if (state.mode === "trim-right") {
        const rawEnd = state.primary.startFrame + state.primary.durationInFrames + deltaFrames;
        const snapped = snapEdgeFrame(state.snapPoints, rawEnd, snapThresholdFrames);
        const clampedEnd = Math.max(state.primary.startFrame + 1, snapped.frame);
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
        });
        setDragHudText(
          `出点 ${formatTimecode(clampedEnd, timeline.fps)} · ${(dur / timeline.fps).toFixed(2)}s`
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
            onMoveItem(state.primary.id, state.lastTargetFrame, finalTrackId);
          }
        } else if (state.mode === "trim-left" && finalTrimStart !== state.primary.startFrame) {
          onTrimLeft(state.primary.id, finalTrimStart);
        } else if (
          state.mode === "trim-right" &&
          finalTrimEnd !== state.primary.startFrame + state.primary.durationInFrames
        ) {
          onTrimRight(state.primary.id, finalTrimEnd);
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

  return (
    <section className="panel timeline-panel">
      <div className="timeline-toolbar">
        <div className="header-actions">
          <div className="tool-mode-group" role="group" aria-label="剪辑工具模式">
            <button
              className={`btn-xs ${toolMode === "select" ? "active" : ""}`}
              onClick={() => onChangeToolMode("select")}
              title="选择指针模式 (A)"
            >
              ↖ 选择 (A)
            </button>
            <button
              className={`btn-xs ${toolMode === "blade" ? "active" : ""}`}
              onClick={() => onChangeToolMode("blade")}
              title="剃刀分割模式：点击片段任意位置一刀切开 (B)"
            >
              ✂ 剃刀 (B)
            </button>
          </div>
          <button
            className="btn-xs"
            onClick={() => onSplitAtPlayhead(false)}
            title="在播放头分割选中片段 (⌘B) · 批量分割全轨 (⇧⌘B)"
          >
            分割 (⌘B)
          </button>
          {timelineList && timelineList.length > 1 && onSwitchTimeline && (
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
          )}
          {onReframe && (
            <button
              className="btn-xs"
              onClick={onReframe}
              title="复制为 9:16 竖屏时间轴：口播画面填满并跟随主讲人脸；录屏 + 小摄像头窗会完整保留画面（原时间轴不变）"
            >
              📱 转竖屏
            </button>
          )}
          {onNormalizeLoudness && (
            <button
              className="btn-xs"
              onClick={onNormalizeLoudness}
              title="按 EBU R128 测量素材响度：人声轨统一到 -16 LUFS，开启闪避的背景音乐轨到 -28 LUFS（可 ⌘Z 撤回）"
            >
              🔊 响度标准化
            </button>
          )}
          {onZoomJumpCuts && (
            <button
              className="btn-xs"
              onClick={onZoomJumpCuts}
              title="口播轨每遇到一个跳剪，在「推近 12% / 原尺寸」之间交替，用景别变化掩盖跳剪（可 ⌘Z 撤回）"
            >
              🔍 跳剪推近
            </button>
          )}
          {onRefineCuts && (
            <button
              className="btn-xs"
              onClick={onRefineCuts}
              title="按源音频把口播轨每个切点吸附到真实静音，补回被吞掉的字尾 / 字头（可 ⌘Z 撤回）"
            >
              🎧 修复切点
            </button>
          )}
          <button
            className="btn-xs"
            onClick={onTrimToPlayheadLeft}
            title="向左快裁：裁掉播放头左侧并波纹贴齐 (Q)"
          >
            ◧ 左裁 (Q)
          </button>
          <button
            className="btn-xs"
            onClick={onTrimToPlayheadRight}
            title="向右快裁：裁掉播放头右侧并波纹贴齐 (W)"
          >
            ◨ 右裁 (W)
          </button>
          <button
            className="btn-xs"
            onClick={onToggleDisabledSelected}
            disabled={timeline.selectedIds.length === 0}
            title="启用 / 停用选中片段 (V)"
          >
            启停 (V)
          </button>
          <button
            className="btn-xs"
            onClick={onAddMarkerAtPlayhead}
            title="在播放头添加时间轴标记 (M)"
          >
            ◆ 标记 (M)
          </button>
          <button
            className="btn-xs danger"
            onClick={onRippleDeleteSelected}
            disabled={timeline.selectedIds.length === 0}
            title="波纹删除：删除并自动左移后续片段补空 (⇧Delete)"
          >
            波纹删
          </button>
          <button
            className={`btn-xs ${snapEnabled ? "active" : ""}`}
            onClick={onToggleSnap}
            title="开启 / 关闭磁性吸附 (N)"
          >
            🧲 吸附 (N)
          </button>
          <button
            className={`btn-xs ${timeline.magnetic !== false ? "active" : ""}`}
            onClick={onToggleMagnetic}
            title="主轨磁吸：最底层视频轨的片段自动首尾相接，B-Roll / 字幕 / 音乐跟随主轨内容移动（可 ⌘Z 撤回）"
          >
            主轨磁吸
          </button>
        </div>

        <div className="header-actions">
          <button className="btn-xs" onClick={onImportSrt}>
            导入 SRT
          </button>
          <button className="btn-xs" onClick={onExportSrt}>
            导出 SRT
          </button>
          <button className="btn-xs" onClick={() => onAddTrack("video")}>
            + 视频轨
          </button>
          <button className="btn-xs" onClick={() => onAddTrack("audio")}>
            + 音频轨
          </button>
          <button className="btn-xs" onClick={fitTimelineToViewport} title="一键适配整条时间轴 (⇧Z)">
            适配 (⇧Z)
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

      <div className="timeline-body">
        <div className="track-headers" ref={trackHeadersRef}>
          <div className="ruler-corner">轨道 ({timeline.trackOrder.length})</div>
          {timeline.trackOrder.map((trackId) => {
            const flags = timeline.tracks[trackId];
            if (!flags) return null;
            const isEmpty = !timeline.items.some((i) => i.trackId === trackId);
            return (
              <div
                key={trackId}
                className={`track-header ${flags.kind} ${hoverTrackId === trackId ? "drop-target" : ""}`}
              >
                <span className="track-name">{trackId}</span>
                <div className="track-flags">
                  <button
                    className={`flag-btn ${flags.hidden ? "on" : ""}`}
                    onClick={() => onToggleTrackFlag(trackId, "hidden")}
                    title="隐藏/显示轨道"
                  >
                    隐
                  </button>
                  <button
                    className={`flag-btn ${flags.muted ? "on" : ""}`}
                    onClick={() => onToggleTrackFlag(trackId, "muted")}
                    title="静音轨道"
                  >
                    静
                  </button>
                  <button
                    className={`flag-btn ${flags.locked ? "on" : ""}`}
                    onClick={() => onToggleTrackFlag(trackId, "locked")}
                    title="锁定轨道"
                  >
                    锁
                  </button>
                  {flags.kind === "audio" && (
                    <button
                      className={`flag-btn ${flags.ducking ? "on" : ""}`}
                      onClick={() => onToggleTrackFlag(trackId, "ducking")}
                      title="自动闪避：其他轨道有人声时压低本轨（背景音乐轨用），默认 -12dB"
                    >
                      闪
                    </button>
                  )}
                  {isEmpty && (
                    <button
                      className="flag-btn"
                      onClick={() => onRemoveTrack(trackId)}
                      title="删除空轨道"
                    >
                      ×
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
                const hit = snapEdgeFrame(bladeSnapPoints, raw, snapThresholdFrames);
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
                  <span>{sec}s</span>
                </div>
              ))}
              {timeline.markers.map((mk) => (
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
              const trackItems = itemsByTrack.get(trackId) ?? [];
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
                      } else if (liveDrag.mode === "trim-right" && liveDrag.itemId === item.id) {
                        isDraggingThis = true;
                        effectiveDur = liveDrag.newDurationInFrames;
                      } else if (liveDrag.mode === "fade-in" && liveDrag.itemId === item.id) {
                        isDraggingThis = true;
                        effectiveFadeIn = liveDrag.fadeInFrames;
                      } else if (liveDrag.mode === "fade-out" && liveDrag.itemId === item.id) {
                        isDraggingThis = true;
                        effectiveFadeOut = liveDrag.fadeOutFrames;
                      }
                    }

                    const left = effectiveStart * pxPerFrame;
                    const width = Math.max(10, effectiveDur * pxPerFrame);
                    const isSelected = selectedSet.has(item.id);
                    const fadeInW = Math.min(width * 0.48, effectiveFadeIn * pxPerFrame);
                    const fadeOutW = Math.min(width * 0.48, effectiveFadeOut * pxPerFrame);
                    const durText = `${(effectiveDur / timeline.fps).toFixed(1)}s`;

                    return (
                      <div
                        key={item.id}
                        className={`clip-block ${item.kind} ${isSelected ? "selected" : ""} ${
                          item.disabled ? "disabled-clip" : ""
                        } ${isDraggingThis ? "dragging-clip" : ""}`}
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
                        onContextMenu={(e) => {
                          e.preventDefault();
                          e.stopPropagation();
                          if (!selectedSet.has(item.id)) {
                            onSelectItems([item.id]);
                          }
                          setContextMenu({ kind: "clip", x: e.clientX, y: e.clientY, item });
                        }}
                      >
                        <div
                          className="trim-handle left"
                          onPointerDown={(e) => startClipDrag(e, item, "trim-left")}
                          title="拖动修剪左侧入点"
                        />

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

                        {item.sourceAssetId && waveforms[item.sourceAssetId]?.length ? (
                          <ClipWaveform peaks={waveforms[item.sourceAssetId]} />
                        ) : null}

                        <span className="clip-label">
                          {item.disabled ? "[停用] " : ""}
                          {item.label ?? item.text ?? item.kind}
                        </span>
                        {width >= 58 && <span className="clip-dur-badge mono">{durText}</span>}

                        <div
                          className="trim-handle right"
                          onPointerDown={(e) => startClipDrag(e, item, "trim-right")}
                          title="拖动修剪右侧出点"
                        />
                      </div>
                    );
                  })}

                  {resolvedTransitions
                    .filter((t) => t.outgoing.trackId === trackId)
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

            <div
              className="playhead-line"
              style={{ left: `${playheadFrame * pxPerFrame}px` }}
            />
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
          style={{ left: `${contextMenu.x}px`, top: `${contextMenu.y}px` }}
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
