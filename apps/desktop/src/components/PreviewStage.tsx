import { memo, useCallback, useEffect, useMemo, useRef, useState, type MutableRefObject } from "react";
import { TimelineAudioEngine } from "../audio/timelineAudioEngine";
import {
  desktopBridge,
  isTauriRuntime,
  resolvePlayableMediaUrl,
  type RenderedPreviewResponse,
} from "../bridge";
import {
  defaultClipFilters,
  defaultClipTransform,
  formatTimecode,
  getTimelineEndFrame,
  type MediaAsset,
  type ProjectDoc,
  type Timeline,
  type TimelineItem,
} from "../editor/types";

interface PreviewStageProps {
  doc: ProjectDoc;
  timeline: Timeline;
  assets: MediaAsset[];
  playheadFrame: number;
  isPlaying: boolean;
  playbackSpeed: number;
  previewingDraft?: boolean;
  onTogglePlay: () => void;
  onSeekFrame: (frame: number) => void;
  onBeginGesture: () => void;
  onEndGesture: () => void;
  onUpdateItem: (itemId: string, patch: Partial<TimelineItem>) => void;
  onChangeFps?: (fps: number) => void;
  masterClockRef?: MutableRefObject<(() => number | null) | null>;
}

interface RenderJob {
  key: string;
  doc: ProjectDoc;
  frame: number;
  width: number;
  height: number;
}

interface VideoSlotBinding {
  clip: TimelineItem;
  asset: MediaAsset;
  url: string;
  mode: "active" | "preroll" | "idle";
}

interface TrackSlotAlloc {
  activeSlot: 0 | 1;
  slots: [VideoSlotBinding | null, VideoSlotBinding | null];
}

function isContinuousCut(prev: TimelineItem, next: TimelineItem): boolean {
  if (!prev.sourceAssetId || prev.sourceAssetId !== next.sourceAssetId) return false;
  if (Math.abs(prev.playbackRate - next.playbackRate) > 0.001) return false;
  const timelineGap = next.startFrame - (prev.startFrame + prev.durationInFrames);
  if (Math.abs(timelineGap) > 1) return false;
  const expectedNextSrc = prev.srcInFrame + prev.durationInFrames * prev.playbackRate;
  return Math.abs(next.srcInFrame - expectedNextSrc) <= 3;
}

/** macOS WKWebView 原生不支持直接解码 MKV/WebM/AVI 等容器，需第一时间主动走 faststart MP4 硬解代理 */
function requiresPlayableVideoProxy(path?: string | null): boolean {
  if (!path) return false;
  const lower = path.toLowerCase();
  if (lower.startsWith("http://") || lower.startsWith("https://") || lower.startsWith("blob:")) {
    return false;
  }
  return (
    lower.endsWith(".mkv") ||
    lower.endsWith(".webm") ||
    lower.endsWith(".avi") ||
    lower.endsWith(".flv") ||
    lower.endsWith(".ts") ||
    lower.endsWith(".m2ts") ||
    lower.endsWith(".wmv") ||
    lower.endsWith(".ogg")
  );
}

export const PreviewStage = memo(function PreviewStage({
  doc,
  timeline,
  assets,
  playheadFrame,
  isPlaying,
  playbackSpeed,
  previewingDraft = false,
  onTogglePlay,
  onSeekFrame,
  onBeginGesture,
  onEndGesture,
  onUpdateItem,
  onChangeFps,
  masterClockRef,
}: PreviewStageProps) {
  const videoElMapRef = useRef<Map<string, HTMLVideoElement>>(new Map());
  const lastVideoSeekMsRef = useRef<Map<string, number>>(new Map());
  const lastSyncedClipBySlotRef = useRef<Map<string, string>>(new Map());
  const lastPrerollTargetRef = useRef<Map<string, string>>(new Map());
  const trackSlotAllocRef = useRef<Map<string, TrackSlotAlloc>>(new Map());
  const activeMasterSlotRef = useRef<{ slotKey: string; clip: TimelineItem } | null>(null);
  const canvasBoxRef = useRef<HTMLDivElement | null>(null);
  // 监视器显示宽度：模糊半径以时间轴分辨率像素定义，CSS 预览需按显示缩放换算（与导出一致）
  const [canvasDisplayWidth, setCanvasDisplayWidth] = useState(0);
  useEffect(() => {
    const el = canvasBoxRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver((entries) => {
      const w = entries[0]?.contentRect.width ?? 0;
      setCanvasDisplayWidth((prev) => (Math.abs(prev - w) < 1 ? prev : w));
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  const inFlightRef = useRef(false);
  const pendingJobRef = useRef<RenderJob | null>(null);
  const lastRenderedKeyRef = useRef<string>("");
  // 后端已缓存的工程快照：文档引用未变时只发帧号
  const lastSentDocRef = useRef<ProjectDoc | null>(null);
  const gpuCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const mountedRef = useRef(true);
  // 默认走原生硬件直出（Apple VideoToolbox 1080p/4K 60fps 零拷贝满帧），可一键切到 Rust wgpu 逐帧精绘
  const [useGpuEngine, setUseGpuEngine] = useState(false);
  const [previewQuality, setPreviewQuality] = useState<"1080p" | "720p" | "540p">("1080p");
  const [gpuFrame, setGpuFrame] = useState<RenderedPreviewResponse | null>(null);
  const [gpuError, setGpuError] = useState<string | null>(null);
  const [streamServer, setStreamServer] = useState<{ port: number; token: string } | null>(null);
  const [videoProxyMap, setVideoProxyMap] = useState<Record<string, string>>({});
  const [buildingVideoProxyIds, setBuildingVideoProxyIds] = useState<Set<string>>(() => new Set());
  const requestedVideoProxyRef = useRef<Set<string>>(new Set());
  const [unsupportedVideoAssets, setUnsupportedVideoAssets] = useState<Set<string>>(
    () => new Set()
  );
  const [videoDiag, setVideoDiag] = useState<string | null>(null);
  const [masterVolume, setMasterVolume] = useState(1);
  const [masterMuted, setMasterMuted] = useState(false);
  const [videoAudioBlocked, setVideoAudioBlocked] = useState(false);
  const [audioTick, setAudioTick] = useState(0);
  const audioEngineRef = useRef<TimelineAudioEngine | null>(null);

  const getAudioEngine = useCallback(() => {
    if (!audioEngineRef.current) {
      audioEngineRef.current = new TimelineAudioEngine(() => {
        if (mountedRef.current) {
          setAudioTick((t) => t + 1);
        }
      });
    }
    return audioEngineRef.current;
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    if (isTauriRuntime()) {
      desktopBridge
        .getMcpConnectionInfo()
        .then((info) => {
          if (mountedRef.current && info && info.port > 0 && info.token) {
            setStreamServer({ port: info.port, token: info.token });
          }
        })
        .catch(() => {});
    }
    return () => {
      mountedRef.current = false;
      pendingJobRef.current = null;
    };
  }, []);

  const assetMap = useMemo(() => new Map(assets.map((a) => [a.id, a])), [assets]);

  const activeItems = useMemo(() => {
    const orderIdx = new Map(timeline.trackOrder.map((id, idx) => [id, idx]));
    return timeline.items
      .filter((item) => {
        if (item.disabled) return false;
        const track = timeline.tracks[item.trackId];
        if (!track || track.hidden) return false;
        return (
          playheadFrame >= item.startFrame &&
          playheadFrame < item.startFrame + item.durationInFrames
        );
      })
      .sort((a, b) => (orderIdx.get(b.trackId) ?? 0) - (orderIdx.get(a.trackId) ?? 0));
  }, [timeline, playheadFrame]);

  const visualLayers = useMemo(
    () => activeItems.filter((i) => i.kind === "video" || i.kind === "image" || i.kind === "solid"),
    [activeItems]
  );

  const selectedActiveVisual = useMemo(() => {
    if (!timeline.selectedId) return null;
    const found = activeItems.find((i) => i.id === timeline.selectedId);
    if (!found || found.kind === "audio") return null;
    return found;
  }, [activeItems, timeline.selectedId]);

  const textOverlays = useMemo(
    () => activeItems.filter((i) => i.kind === "text"),
    [activeItems]
  );

  const resolveStreamUrl = useCallback(
    (asset: MediaAsset | null | undefined, overridePath?: string): string => {
      if (!asset) return "";
      const raw = overridePath || asset.originalFilePath || asset.src;
      if (!raw) return "";
      if (raw.startsWith("http://") || raw.startsWith("https://") || raw.startsWith("blob:")) {
        return raw;
      }
      if (isTauriRuntime()) {
        if (!streamServer) return "";
        return `http://127.0.0.1:${streamServer.port}/api/media/stream?path=${encodeURIComponent(
          raw
        )}&token=${encodeURIComponent(streamServer.token)}`;
      }
      return resolvePlayableMediaUrl(asset);
    },
    [streamServer]
  );

  // 当原始视频不被 WKWebView 直接硬解（如 MKV / hev1 / VP9 / AV1）时，后台 0.2s 无损重封装或硬编代理并热切回 60fps 硬件直出
  const requestPlayableVideoProxy = useCallback((asset: MediaAsset) => {
    if (!isTauriRuntime()) return;
    const rawPath = asset.originalFilePath || asset.src;
    if (!rawPath || requestedVideoProxyRef.current.has(asset.id)) return;
    requestedVideoProxyRef.current.add(asset.id);
    setBuildingVideoProxyIds((prev) => {
      const next = new Set(prev);
      next.add(asset.id);
      return next;
    });
    desktopBridge
      .getAssetPlayableVideo(rawPath)
      .then((cachedPath) => {
        if (!mountedRef.current || !cachedPath) return;
        setVideoProxyMap((prev) => ({ ...prev, [asset.id]: cachedPath }));
        setUnsupportedVideoAssets((prev) => {
          if (!prev.has(asset.id)) return prev;
          const next = new Set(prev);
          next.delete(asset.id);
          return next;
        });
      })
      .catch(() => {
        // 代理生成失败则保持 Rust wgpu 兜底渲染
      })
      .finally(() => {
        if (!mountedRef.current) return;
        setBuildingVideoProxyIds((prev) => {
          if (!prev.has(asset.id)) return prev;
          const next = new Set(prev);
          next.delete(asset.id);
          return next;
        });
      });
  }, []);

  // 主动为时间轴上的 MKV/WebM 等非原生封装视频提前获取带音轨的 faststart MP4 硬解代理（绝不傻等 onError 导致黑屏）
  useEffect(() => {
    if (!isTauriRuntime()) return;
    for (const item of timeline.items) {
      if (item.kind !== "video" || !item.sourceAssetId) continue;
      const asset = assetMap.get(item.sourceAssetId);
      if (!asset) continue;
      const rawPath = asset.originalFilePath || asset.src;
      if (requiresPlayableVideoProxy(rawPath) && !videoProxyMap[asset.id]) {
        requestPlayableVideoProxy(asset);
      }
    }
  }, [assetMap, requestPlayableVideoProxy, timeline.items, videoProxyMap]);

  // 若当前画面包含浏览器无法直接硬解且代理尚未就绪的容器（如 MKV），自动无缝回退到 Rust wgpu 渲染
  const needsWgpuFallback = useMemo(
    () =>
      visualLayers.some((item) => {
        if (item.kind !== "video" || !item.sourceAssetId) return false;
        if (unsupportedVideoAssets.has(item.sourceAssetId)) return true;
        const asset = assetMap.get(item.sourceAssetId);
        const rawPath = asset?.originalFilePath || asset?.src;
        return requiresPlayableVideoProxy(rawPath) && !videoProxyMap[item.sourceAssetId];
      }),
    [assetMap, unsupportedVideoAssets, videoProxyMap, visualLayers]
  );
  const effectiveUseGpu = isTauriRuntime() && (useGpuEngine || needsWgpuFallback);

  // A/B 双缓冲常驻视频槽位规划：按轨道持久化复用 2 个 <video> 节点，彻底消灭剪辑切点间的黑屏闪烁
  const trackVideoSlots = useMemo(() => {
    const fps = Math.max(1, timeline.fps);
    const prerollWindowFrames = Math.round(fps * 4);
    const orderedTracksBottomUp = [...timeline.trackOrder].reverse();
    const result: Array<{
      trackId: string;
      zBase: number;
      slots: [VideoSlotBinding | null, VideoSlotBinding | null];
    }> = [];

    orderedTracksBottomUp.forEach((trackId, trackIdx) => {
      const track = timeline.tracks[trackId];
      if (!track || track.hidden) return;
      const trackVideos = timeline.items
        .filter((i) => i.trackId === trackId && i.kind === "video" && !i.disabled && i.sourceAssetId)
        .sort((a, b) => a.startFrame - b.startFrame);
      if (trackVideos.length === 0) return;

      const activeClip =
        trackVideos.find(
          (i) => playheadFrame >= i.startFrame && playheadFrame < i.startFrame + i.durationInFrames
        ) ?? null;

      // 查找接下来 4 秒内即将进入的下一个片段，用于 A/B 备用槽位静默预热首帧
      const nextClip =
        trackVideos.find(
          (i) =>
            i.id !== activeClip?.id &&
            i.startFrame >= (activeClip ? activeClip.startFrame + activeClip.durationInFrames : playheadFrame) &&
            i.startFrame - playheadFrame <= prerollWindowFrames
        ) ?? null;

      const buildBinding = (
        clip: TimelineItem | null,
        mode: VideoSlotBinding["mode"]
      ): VideoSlotBinding | null => {
        if (!clip || !clip.sourceAssetId) return null;
        const asset = assetMap.get(clip.sourceAssetId);
        if (!asset) return null;
        const rawPath = asset.originalFilePath || asset.src;
        const proxyPath = videoProxyMap[asset.id];
        if (requiresPlayableVideoProxy(rawPath) && !proxyPath) {
          return null;
        }
        const url = resolveStreamUrl(asset, proxyPath);
        if (!url) return null;
        return { clip, asset, url, mode };
      };

      let alloc = trackSlotAllocRef.current.get(trackId);
      if (!alloc) {
        alloc = { activeSlot: 0, slots: [null, null] };
        trackSlotAllocRef.current.set(trackId, alloc);
      }

      const curIdx = alloc.activeSlot;
      const otherIdx: 0 | 1 = curIdx === 0 ? 1 : 0;
      const curSlot = alloc.slots[curIdx];
      const otherSlot = alloc.slots[otherIdx];

      const activeBinding = buildBinding(activeClip, "active");
      let nextActiveSlotIdx: 0 | 1 = curIdx;

      if (activeBinding) {
        if (curSlot && curSlot.clip.id === activeBinding.clip.id) {
          // 仍在当前片段内
          alloc.slots[curIdx] = activeBinding;
        } else if (otherSlot && otherSlot.clip.id === activeBinding.clip.id && otherSlot.url === activeBinding.url) {
          // 命中提前预热的 A/B 备用槽位：0ms 瞬间翻转前后台，彻底零黑屏！
          nextActiveSlotIdx = otherIdx;
          alloc.activeSlot = otherIdx;
          alloc.slots[otherIdx] = activeBinding;
          if (curSlot) {
            alloc.slots[curIdx] = { ...curSlot, mode: "idle" };
          }
        } else if (curSlot && isContinuousCut(curSlot.clip, activeBinding.clip) && curSlot.url === activeBinding.url) {
          // 同素材原地无缝切分：沿用当前槽位不换槽、不 seek、0ms 连续直通
          alloc.slots[curIdx] = activeBinding;
        } else if (otherSlot && otherSlot.url === activeBinding.url && (!curSlot || curSlot.url !== activeBinding.url)) {
          nextActiveSlotIdx = otherIdx;
          alloc.activeSlot = otherIdx;
          alloc.slots[otherIdx] = activeBinding;
          if (curSlot) {
            alloc.slots[curIdx] = { ...curSlot, mode: "idle" };
          }
        } else {
          alloc.slots[curIdx] = activeBinding;
        }
      } else {
        // 播放头位于片段空白区：暂停并隐藏当前槽位，但不销毁 DOM
        if (alloc.slots[0]) alloc.slots[0] = { ...alloc.slots[0], mode: "idle" };
        if (alloc.slots[1]) alloc.slots[1] = { ...alloc.slots[1], mode: "idle" };
      }

      // 安排备用槽位预热 nextClip（仅当它不是原地连续切分时才需要双缓冲预热）
      const standbyIdx: 0 | 1 = nextActiveSlotIdx === 0 ? 1 : 0;
      const shouldPrerollNext =
        nextClip !== null && !(activeClip && isContinuousCut(activeClip, nextClip));
      if (shouldPrerollNext) {
        const prerollBinding = buildBinding(nextClip, "preroll");
        if (prerollBinding) {
          alloc.slots[standbyIdx] = prerollBinding;
        }
      } else if (alloc.slots[standbyIdx] && alloc.slots[standbyIdx]!.mode === "preroll") {
        alloc.slots[standbyIdx] = { ...alloc.slots[standbyIdx]!, mode: "idle" };
      }

      result.push({
        trackId,
        zBase: (trackIdx + 1) * 4,
        slots: [alloc.slots[0], alloc.slots[1]],
      });
    });

    return result;
  }, [assetMap, playheadFrame, resolveStreamUrl, timeline.fps, timeline.items, timeline.trackOrder, timeline.tracks, videoProxyMap]);

  // 实时同步流式音频引擎：硬件直出模式下仅播独立音频轨（视频原声由 <video> 直接发声），wgpu 精绘模式下接管全部音视频轨
  useEffect(() => {
    getAudioEngine().sync({
      isPlaying,
      playbackSpeed,
      playheadFrame,
      timeline,
      assetMap,
      masterVolume,
      masterMuted,
      includeVideoClips: effectiveUseGpu,
    });
  }, [
    assetMap,
    audioTick,
    effectiveUseGpu,
    getAudioEngine,
    isPlaying,
    masterMuted,
    masterVolume,
    playbackSpeed,
    playheadFrame,
    timeline,
  ]);

  const audioStatus = audioEngineRef.current?.getStatus() ?? {
    loadingCount: 0,
    readyCount: 0,
    autoplayBlocked: false,
    lastError: null,
  };

  // 计算预览渲染分辨率：静止/暂停时输出满血 1080p，高速连续播放时自动平衡至 720p 防掉帧，暂停瞬间立刻升清回 1080p
  const renderDims = useMemo(() => {
    const maxCapH = previewQuality === "1080p" ? 1080 : previewQuality === "720p" ? 720 : 540;
    const effectiveCapH = isPlaying && maxCapH > 720 ? 720 : maxCapH;
    const targetH = Math.max(180, Math.min(timeline.height || 1080, effectiveCapH));
    const aspect = timeline.width / Math.max(1, timeline.height);
    const targetW = Math.max(160, Math.min(1920, Math.round((targetH * aspect) / 2) * 2));
    return { targetW, targetH };
  }, [isPlaying, previewQuality, timeline.height, timeline.width]);

  // 仅当当前播放头可见视觉层或目标画质发生变化时才触发 Rust GPU 重绘（拖动其他位置片段/音频/选区均 0 IPC）
  const visualRenderKey = useMemo(() => {
    const layers = activeItems
      .filter((item) => item.kind !== "audio")
      .map((item) => {
        const localFrames = playheadFrame - item.startFrame;
        const srcFrame =
          item.kind === "video"
            ? Math.round(item.srcInFrame + localFrames * item.playbackRate)
            : 0;
        let fadeFactor = 1;
        if (item.fadeInFrames > 0 && localFrames < item.fadeInFrames) {
          fadeFactor *= Math.max(0, Math.min(1, localFrames / item.fadeInFrames));
        }
        const rem = item.durationInFrames - localFrames;
        if (item.fadeOutFrames > 0 && rem < item.fadeOutFrames) {
          fadeFactor *= Math.max(0, Math.min(1, rem / item.fadeOutFrames));
        }
        return [
          item.id,
          item.trackId,
          item.kind,
          item.sourceAssetId ?? "",
          srcFrame,
          item.text ?? "",
          item.transform.x,
          item.transform.y,
          item.transform.scaleX,
          item.transform.scaleY,
          item.transform.rotation,
          item.transform.opacity,
          Math.round(fadeFactor * 100),
          item.filters.brightness,
          item.filters.contrast,
          item.filters.saturation,
          item.filters.blur,
        ].join(":");
      });
    return `${renderDims.targetW}x${renderDims.targetH}@${timeline.fps}|${layers.join("|")}`;
  }, [activeItems, playheadFrame, renderDims.targetH, renderDims.targetW, timeline.fps]);

  const pumpRenderQueue = useCallback(() => {
    if (inFlightRef.current) return;
    const job = pendingJobRef.current;
    if (!job) return;
    pendingJobRef.current = null;
    inFlightRef.current = true;

    const docToSend = lastSentDocRef.current === job.doc ? null : job.doc;
    desktopBridge
      .renderPreviewFrame(docToSend, job.frame, job.width, job.height)
      .then((res) => {
        if (!mountedRef.current) return;
        if (res) {
          lastSentDocRef.current = job.doc;
          lastRenderedKeyRef.current = job.key;
          setGpuFrame(res);
          setGpuError(null);
        }
      })
      .catch((err) => {
        // 失败时下次重新下发完整工程，防止后端快照缺失或过期
        lastSentDocRef.current = null;
        if (!mountedRef.current) return;
        setGpuError(String(err));
      })
      .finally(() => {
        inFlightRef.current = false;
        if (mountedRef.current && pendingJobRef.current) {
          pumpRenderQueue();
        }
      });
  }, []);

  // Rust wgpu 逐帧精确合成渲染（仅在用户切换到 wgpu 模式或 MKV 等特殊容器自动回退时触发）
  useEffect(() => {
    if (!effectiveUseGpu) return;
    if (visualRenderKey === lastRenderedKeyRef.current && !pendingJobRef.current) return;

    pendingJobRef.current = {
      key: visualRenderKey,
      doc,
      frame: playheadFrame,
      width: renderDims.targetW,
      height: renderDims.targetH,
    };
    pumpRenderQueue();
  }, [
    doc,
    effectiveUseGpu,
    playheadFrame,
    pumpRenderQueue,
    renderDims.targetH,
    renderDims.targetW,
    visualRenderKey,
  ]);

  // 把 GPU 合成帧的原始 RGBA 直接写入 canvas
  useEffect(() => {
    const canvas = gpuCanvasRef.current;
    if (!canvas || !gpuFrame) return;
    if (canvas.width !== gpuFrame.width) canvas.width = gpuFrame.width;
    if (canvas.height !== gpuFrame.height) canvas.height = gpuFrame.height;
    canvas.getContext("2d")?.putImageData(gpuFrame.pixels, 0, 0);
  }, [gpuFrame]);

  // 销毁时释放独立音频流池
  useEffect(() => {
    const engine = getAudioEngine();
    return () => {
      engine.dispose();
      if (audioEngineRef.current === engine) {
        audioEngineRef.current = null;
      }
    };
  }, [getAudioEngine]);

  // 硬件直出 60fps 连续播放、原生流式有声同步与 A/B 备用槽位预热
  const syncVideoElements = useCallback(() => {
    if (effectiveUseGpu) {
      for (const el of videoElMapRef.current.values()) {
        el.muted = true;
        if (!el.paused) el.pause();
      }
      return;
    }

    const fps = Math.max(1, timeline.fps);
    for (const trackPlan of trackVideoSlots) {
      const track = timeline.tracks[trackPlan.trackId];
      trackPlan.slots.forEach((binding, slotIdx) => {
        const slotKey = `${trackPlan.trackId}:${slotIdx}`;
        const el = videoElMapRef.current.get(slotKey);
        if (!el) return;

        if (!binding || binding.mode === "idle") {
          el.muted = true;
          if (!el.paused) el.pause();
          lastSyncedClipBySlotRef.current.delete(slotKey);
          lastPrerollTargetRef.current.delete(slotKey);
          return;
        }

        const item = binding.clip;

        // 备用预热槽位：提前 4 秒一次性 seek 就位，并在切点前 140ms 静音热滑入（彻底消除 AVPlayer.play() 冷启动卡顿）
        if (binding.mode === "preroll") {
          if (!el.muted) el.muted = true;
          lastSyncedClipBySlotRef.current.set(slotKey, `preroll:${item.id}`);
          const prerollSec = Math.max(0, item.srcInFrame / fps);
          const maxT =
            Number.isFinite(el.duration) && el.duration > 0
              ? Math.max(0, el.duration - 0.03)
              : prerollSec;
          const canWarmRun = isPlaying && playbackSpeed > 0 && prerollSec >= 0.2;
          const warmLeadSec = canWarmRun ? 0.14 : 0;
          const standBySec = Math.min(Math.max(0, prerollSec - warmLeadSec), maxT);
          const prerollSig = `${item.id}:${standBySec.toFixed(2)}`;
          const framesToCut = item.startFrame - playheadFrame;
          const secToCut = framesToCut / (fps * Math.max(0.25, playbackSpeed));

          if (
            el.readyState >= 1 &&
            !el.seeking &&
            lastPrerollTargetRef.current.get(slotKey) !== prerollSig
          ) {
            if (!el.paused) el.pause();
            lastPrerollTargetRef.current.set(slotKey, prerollSig);
            if (Math.abs(el.currentTime - standBySec) > 0.05) {
              try {
                el.currentTime = standBySec;
              } catch {
                // ignore
              }
            }
          }

          // 切点前 150ms 内：提前静音启动硬件解码管线热滑进精确入点
          if (
            canWarmRun &&
            secToCut > 0 &&
            secToCut <= 0.16 &&
            el.readyState >= 2 &&
            !el.seeking &&
            lastPrerollTargetRef.current.get(slotKey) === prerollSig
          ) {
            const baseRate = Math.max(0.25, Math.min(4, item.playbackRate * playbackSpeed));
            if (Math.abs(el.playbackRate - baseRate) > 0.01) {
              try {
                el.playbackRate = baseRate;
              } catch {
                // ignore
              }
            }
            if (el.paused) {
              el.play().catch(() => {});
            }
          } else if (!el.paused) {
            el.pause();
          }
          return;
        }

        // 活跃播放槽位：原生流式输出音画，音画 100% 硬件同源锁死
        lastPrerollTargetRef.current.delete(slotKey);
        const prevSyncedTag = lastSyncedClipBySlotRef.current.get(slotKey);
        const wasPreroll = prevSyncedTag === `preroll:${item.id}`;
        const clipSwitched = prevSyncedTag !== `active:${item.id}`;
        lastSyncedClipBySlotRef.current.set(slotKey, `active:${item.id}`);

        const localFrames = playheadFrame - item.startFrame;
        const targetSec = Math.max(
          0,
          (item.srcInFrame + localFrames * item.playbackRate) / fps
        );
        const maxT =
          Number.isFinite(el.duration) && el.duration > 0
            ? Math.max(0, el.duration - 0.03)
            : targetSec;
        const clampedTarget = Math.min(targetSec, maxT);

        let fadeEnv = 1;
        if (item.fadeInFrames > 0 && localFrames < item.fadeInFrames) {
          fadeEnv *= Math.max(0, Math.min(1, localFrames / item.fadeInFrames));
        }
        const remFrames = item.durationInFrames - localFrames;
        if (item.fadeOutFrames > 0 && remFrames < item.fadeOutFrames) {
          fadeEnv *= Math.max(0, Math.min(1, remFrames / item.fadeOutFrames));
        }

        const shouldBeAudible =
          isPlaying &&
          playbackSpeed > 0 &&
          !masterMuted &&
          masterVolume > 0 &&
          !item.disabled &&
          !track?.muted &&
          item.volume > 0;
        const targetVol = shouldBeAudible
          ? Math.max(0, Math.min(1, item.volume * fadeEnv * masterVolume))
          : 0;

        if (isPlaying && playbackSpeed > 0) {
          const baseRate = Math.max(0.25, Math.min(4, item.playbackRate * playbackSpeed));
          const drift = clampedTarget - el.currentTime;
          const nowMs = performance.now();

          const desiredMuted = !shouldBeAudible;
          if (el.muted !== desiredMuted) {
            el.muted = desiredMuted;
          }
          if (Math.abs(el.volume - targetVol) > 0.01) {
            el.volume = targetVol;
          }

          // 跨入跳剪后的新片段：若命中已预热/热滑入的 A/B 备用槽且偏差在 0.30s 内，绝不二次 seek 破坏预热；否则立即精准 seek 到新片段入点
          const seekThreshold = wasPreroll ? 0.3 : 0.08;
          if (clipSwitched && el.readyState >= 1 && Math.abs(drift) > seekThreshold) {
            try {
              el.currentTime = clampedTarget;
              lastVideoSeekMsRef.current.set(slotKey, nowMs);
            } catch {
              // ignore
            }
          }

          if (el.paused) {
            if (!clipSwitched && el.readyState >= 1 && Math.abs(drift) > 0.08) {
              try {
                el.currentTime = clampedTarget;
                lastVideoSeekMsRef.current.set(slotKey, nowMs);
              } catch {
                // ignore
              }
            }
            if (Math.abs(el.playbackRate - baseRate) > 0.01) {
              try {
                el.playbackRate = baseRate;
              } catch {
                // ignore
              }
            }
            const p = el.play();
            if (p) {
              p.then(() => {
                if (videoAudioBlocked) setVideoAudioBlocked(false);
              }).catch(() => {
                // 若非静音自动播放被 WKWebView 策略拦截，降级静音保证画面继续播并弹出解锁提示
                if (!el.muted) {
                  setVideoAudioBlocked(true);
                  el.muted = true;
                  el.play().catch(() => {});
                }
              });
            }
          } else if (el.readyState >= 1 && !clipSwitched && !el.seeking) {
            // 播放期间严格锁死在用户指定倍速（严禁反复微调 1.06/0.94 触发 CoreAudio 重采样卡音！）
            if (Math.abs(el.playbackRate - baseRate) > 0.01) {
              try {
                el.playbackRate = baseRate;
              } catch {
                // ignore
              }
            }
            // 主视频槽位本身即硬件音频主时钟，不再强行 seek 打断音频缓冲；仅非主轨极端漂移 (>1.5s) 时兜底校准
            const isMaster = activeMasterSlotRef.current?.slotKey === slotKey;
            const lastSeek = lastVideoSeekMsRef.current.get(slotKey) ?? 0;
            if (!isMaster && Math.abs(drift) > 1.5 && nowMs - lastSeek > 3000) {
              try {
                el.currentTime = clampedTarget;
                lastVideoSeekMsRef.current.set(slotKey, nowMs);
              } catch {
                // ignore
              }
            }
          }
        } else {
          el.muted = true;
          if (!el.paused) {
            el.pause();
          }
          if (el.readyState >= 1 && Math.abs(el.currentTime - clampedTarget) > 0.03) {
            try {
              el.currentTime = clampedTarget;
            } catch {
              // ignore
            }
          }
        }
      });
    }
  }, [
    effectiveUseGpu,
    isPlaying,
    masterMuted,
    masterVolume,
    playbackSpeed,
    playheadFrame,
    timeline.fps,
    timeline.tracks,
    trackVideoSlots,
    videoAudioBlocked,
  ]);

  const unlockVideoAndAudio = useCallback(() => {
    getAudioEngine().unlock();
    setVideoAudioBlocked(false);
    for (const trackPlan of trackVideoSlots) {
      const track = timeline.tracks[trackPlan.trackId];
      trackPlan.slots.forEach((binding, slotIdx) => {
        if (!binding || binding.mode !== "active") return;
        const el = videoElMapRef.current.get(`${trackPlan.trackId}:${slotIdx}`);
        if (!el) return;
        const shouldBeAudible =
          !masterMuted && masterVolume > 0 && !binding.clip.disabled && !track?.muted && binding.clip.volume > 0;
        if (shouldBeAudible) {
          el.muted = false;
          el.volume = Math.max(0, Math.min(1, binding.clip.volume * masterVolume));
          if (isPlaying && playbackSpeed > 0) {
            el.play().catch(() => {});
          }
        }
      });
    }
  }, [getAudioEngine, isPlaying, masterMuted, masterVolume, playbackSpeed, timeline.tracks, trackVideoSlots]);

  // 锁定当前活跃主视频槽位，向 App 暴露硬件音频主时钟（消除墙钟抢跑 → 强 seek → 声音卡顿）
  const activeSlotInfo = useMemo(() => {
    let found: { slotKey: string; binding: VideoSlotBinding } | null = null;
    for (const trackPlan of trackVideoSlots) {
      for (let i = 0; i < trackPlan.slots.length; i++) {
        const b = trackPlan.slots[i];
        if (b && b.mode === "active") {
          found = { slotKey: `${trackPlan.trackId}:${i}`, binding: b };
        }
      }
    }
    return found;
  }, [trackVideoSlots]);

  activeMasterSlotRef.current = activeSlotInfo
    ? { slotKey: activeSlotInfo.slotKey, clip: activeSlotInfo.binding.clip }
    : null;

  const activeSlotSig = activeSlotInfo
    ? `${activeSlotInfo.slotKey}|${activeSlotInfo.binding.asset.id}|${activeSlotInfo.binding.url}`
    : "";

  useEffect(() => {
    if (!masterClockRef) return;
    const fps = Math.max(1, timeline.fps);
    masterClockRef.current = () => {
      if (effectiveUseGpu) return null;
      const master = activeMasterSlotRef.current;
      if (!master) return null;
      const el = videoElMapRef.current.get(master.slotKey);
      if (!el || el.paused || el.seeking || el.readyState < 2) return null;
      const clip = master.clip;
      const rate = Math.max(0.05, clip.playbackRate);
      const localFrames = (el.currentTime * fps - clip.srcInFrame) / rate;
      // 刚切入新段但 seek 尚未到位时（无论向前或向后跳剪导致的超界旧时间），暂不回传错误时间
      if (localFrames < -fps * 0.25 || localFrames > clip.durationInFrames + fps * 0.5) {
        return null;
      }
      if (localFrames >= clip.durationInFrames - 0.5) {
        return clip.startFrame + clip.durationInFrames;
      }
      return clip.startFrame + Math.max(0, localFrames);
    };
    return () => {
      masterClockRef.current = null;
    };
  }, [effectiveUseGpu, masterClockRef, timeline.fps]);

  useEffect(() => {
    syncVideoElements();
  }, [syncVideoElements]);

  // 监测活跃 <video> 是否真实出帧（按稳定槽位签名监听，绝不在播放期间每 40ms 重建定时器）
  useEffect(() => {
    if (effectiveUseGpu || !activeSlotSig) {
      setVideoDiag(null);
      return;
    }
    const [slotKey, assetId] = activeSlotSig.split("|");
    if (!slotKey || !assetId) return;

    const checkNow = () => {
      const el = videoElMapRef.current.get(slotKey);
      if (!el) return false;
      if (el.error) {
        setVideoDiag(`视频解码异常 code=${el.error.code}`);
        setUnsupportedVideoAssets((prev) => {
          if (prev.has(assetId)) return prev;
          const next = new Set(prev);
          next.add(assetId);
          return next;
        });
        return true;
      }
      if (el.readyState >= 2 && el.videoWidth > 0) {
        setVideoDiag(null);
        return true;
      }
      setVideoDiag("视频缓冲中…");
      return false;
    };

    if (checkNow()) return;
    const pollId = window.setInterval(checkNow, 300);
    const stallTimer = window.setTimeout(() => {
      const el = videoElMapRef.current.get(slotKey);
      if (!el || el.readyState < 2 || el.videoWidth === 0) {
        setVideoDiag(
          el
            ? `硬解超时 rs=${el.readyState} ns=${el.networkState} w=${el.videoWidth} → 已切 wgpu`
            : "视频槽未挂载 → 已切 wgpu"
        );
        setUnsupportedVideoAssets((prev) => {
          if (prev.has(assetId)) return prev;
          const next = new Set(prev);
          next.add(assetId);
          return next;
        });
      }
    }, 3500);

    return () => {
      window.clearInterval(pollId);
      window.clearTimeout(stallTimer);
    };
  }, [activeSlotSig, effectiveUseGpu]);

  // 画布直接拖拽定位（所见即拖）
  const startCanvasMove = (e: React.PointerEvent, item: TimelineItem) => {
    if (e.button !== 0 || previewingDraft) return;
    const rect = canvasBoxRef.current?.getBoundingClientRect();
    if (!rect || rect.width <= 0 || rect.height <= 0) return;
    e.stopPropagation();
    onBeginGesture();

    const originX = e.clientX;
    const originY = e.clientY;
    const baseTx = item.transform.x;
    const baseTy = item.transform.y;
    let rafId = 0;
    let latestEv: PointerEvent | null = null;

    const flush = () => {
      rafId = 0;
      const ev = latestEv;
      if (!ev) return;
      const dxPct = ((ev.clientX - originX) / rect.width) * 100;
      const dyPct = ((ev.clientY - originY) / rect.height) * 100;
      let nextX = Math.max(-100, Math.min(100, baseTx + dxPct));
      let nextY = Math.max(-100, Math.min(100, baseTy + dyPct));
      if (Math.abs(nextX) < 1.5) nextX = 0;
      if (Math.abs(nextY) < 1.5) nextY = 0;
      onUpdateItem(item.id, {
        transform: {
          ...item.transform,
          x: Math.round(nextX * 10) / 10,
          y: Math.round(nextY * 10) / 10,
        },
      });
    };

    const onMove = (ev: PointerEvent) => {
      latestEv = ev;
      if (!rafId) rafId = requestAnimationFrame(flush);
    };
    const onUp = () => {
      if (rafId) {
        cancelAnimationFrame(rafId);
        flush();
      }
      onEndGesture();
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
  };

  // 画布四角手柄等比缩放
  const startCanvasScale = (e: React.PointerEvent, item: TimelineItem) => {
    if (e.button !== 0 || previewingDraft) return;
    const rect = canvasBoxRef.current?.getBoundingClientRect();
    if (!rect || rect.width <= 0 || rect.height <= 0) return;
    e.stopPropagation();
    onBeginGesture();

    const cx = rect.left + rect.width * (0.5 + item.transform.x / 100);
    const cy = rect.top + rect.height * (0.5 + item.transform.y / 100);
    const baseDist = Math.max(12, Math.hypot(e.clientX - cx, e.clientY - cy));
    const baseScale = item.transform.scaleX;
    let rafId = 0;
    let latestEv: PointerEvent | null = null;

    const flush = () => {
      rafId = 0;
      const ev = latestEv;
      if (!ev) return;
      const curDist = Math.max(6, Math.hypot(ev.clientX - cx, ev.clientY - cy));
      const nextScale = Math.max(
        0.1,
        Math.min(3.5, Math.round(baseScale * (curDist / baseDist) * 100) / 100)
      );
      onUpdateItem(item.id, {
        transform: { ...item.transform, scaleX: nextScale, scaleY: nextScale },
      });
    };

    const onMove = (ev: PointerEvent) => {
      latestEv = ev;
      if (!rafId) rafId = requestAnimationFrame(flush);
    };
    const onUp = () => {
      if (rafId) {
        cancelAnimationFrame(rafId);
        flush();
      }
      onEndGesture();
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
  };

  const endFrame = Math.max(timeline.fps * 5, getTimelineEndFrame(timeline));

  const mediaStyle = (item: TimelineItem) => {
    const localFrames = playheadFrame - item.startFrame;
    let fadeEnv = 1;
    if (item.fadeInFrames > 0 && localFrames < item.fadeInFrames) {
      fadeEnv *= Math.max(0, Math.min(1, localFrames / item.fadeInFrames));
    }
    const remFrames = item.durationInFrames - localFrames;
    if (item.fadeOutFrames > 0 && remFrames < item.fadeOutFrames) {
      fadeEnv *= Math.max(0, Math.min(1, remFrames / item.fadeOutFrames));
    }
    const finalOpacity = Math.max(0, Math.min(1, item.transform.opacity * fadeEnv));
    const hasTransform =
      item.transform.x !== 0 ||
      item.transform.y !== 0 ||
      item.transform.scaleX !== 1 ||
      item.transform.scaleY !== 1 ||
      item.transform.rotation !== 0;
    const hasFilter =
      item.filters.brightness !== 1 ||
      item.filters.contrast !== 1 ||
      item.filters.saturation !== 1 ||
      item.filters.blur !== 0;

    // 默认无滤镜/无变换时不挂载 CSS filter/transform，确保 WKWebView 走零拷贝硬件直通图层
    return {
      ...(hasTransform
        ? {
            transform: `translate(${item.transform.x}%, ${item.transform.y}%) scale(${item.transform.scaleX}, ${item.transform.scaleY}) rotate(${item.transform.rotation}deg)`,
          }
        : {}),
      ...(finalOpacity < 0.999 ? { opacity: finalOpacity } : {}),
      ...(hasFilter
        ? {
            filter: `brightness(${item.filters.brightness}) contrast(${item.filters.contrast}) saturate(${item.filters.saturation}) blur(${
              canvasDisplayWidth > 0
                ? (item.filters.blur * canvasDisplayWidth) / Math.max(1, timeline.width)
                : item.filters.blur
            }px)`,
          }
        : {}),
    };
  };

  return (
    <section className="panel preview-stage">
      <div className="panel-header">
        <span className="monitor-title-row">
          <span>监视器 · {timeline.width}×{timeline.height} @</span>
          {onChangeFps ? (
            <select
              className="quality-select"
              value={[24, 25, 30, 50, 60].includes(timeline.fps) ? timeline.fps : 30}
              onChange={(e) => onChangeFps(Number(e.target.value))}
              title="切换时间轴工程帧率（所有片段自动按比例对齐，时长不变）"
            >
              {[24, 25, 30, 50, 60].map((f) => (
                <option key={f} value={f}>
                  {f}fps
                </option>
              ))}
            </select>
          ) : (
            <span>{timeline.fps}fps</span>
          )}
        </span>
        <div className="header-actions">
          {previewingDraft && <span className="save-pill saving">Draft 草稿预览中</span>}
          {buildingVideoProxyIds.size > 0 && (
            <span className="save-pill saving" title="正在将视频无损重封装为 Apple 硬解 faststart 格式，完成后自动切回 60fps 硬件直出">
              硬解代理准备中…
            </span>
          )}
          {!effectiveUseGpu && (
            <span className="save-pill saved" title="VideoToolbox 原画硬件解码直出（零 PNG 编码开销）">
              ⚡ 硬件直出 · 原画 {timeline.fps}fps
            </span>
          )}
          {videoDiag && (
            <span className="save-pill saving" title={videoDiag}>
              {videoDiag}
            </span>
          )}
          {effectiveUseGpu && gpuFrame && (
            <span className="save-pill saved">
              Rust wgpu ({gpuFrame.backend}) · {gpuFrame.width}×{gpuFrame.height} ·{" "}
              {gpuFrame.renderMs.toFixed(1)}ms
            </span>
          )}
          {gpuError && effectiveUseGpu && <span className="save-pill error">GPU 回退</span>}
          {isTauriRuntime() && effectiveUseGpu && (
            <select
              className="quality-select"
              value={previewQuality}
              onChange={(e) => setPreviewQuality(e.target.value as "1080p" | "720p" | "540p")}
              title="切换 Rust wgpu 逐帧合成画质"
            >
              <option value="1080p">1080p 高清</option>
              <option value="720p">720p 流畅</option>
              <option value="540p">540p 极速</option>
            </select>
          )}
          {isTauriRuntime() && (
            <button
              className={`btn-xs ${useGpuEngine ? "active" : ""}`}
              onClick={() => setUseGpuEngine((v) => !v)}
              title="切换 硬件直出（1080p 60fps 流畅播放） / Rust wgpu 逐帧精绘（像素级校验）"
            >
              {useGpuEngine ? "🎨 wgpu 精绘" : "⚡ 硬件直出"}
            </button>
          )}
        </div>
      </div>

      <div className="preview-viewport-wrap">
        <div
          ref={canvasBoxRef}
          className="preview-canvas"
          style={{ aspectRatio: `${timeline.width} / ${timeline.height}` }}
        >
          {effectiveUseGpu && gpuFrame ? (
            <canvas ref={gpuCanvasRef} aria-label="GPU 合成帧" className="preview-media" />
          ) : (
            <>
              {/* 持久化 A/B 双缓冲视频槽位：切点零销毁、提前预热下一段首帧，彻底消除剪辑后的黑色闪烁 */}
              {trackVideoSlots.map((trackPlan) =>
                trackPlan.slots.map((binding, slotIdx) => {
                  const slotKey = `${trackPlan.trackId}:${slotIdx}`;
                  if (!binding) return null;
                  const isActive = binding.mode === "active";
                  const style = isActive
                    ? { ...mediaStyle(binding.clip), zIndex: trackPlan.zBase + 2 }
                    : {
                        opacity: 0,
                        pointerEvents: "none" as const,
                        zIndex: trackPlan.zBase,
                      };
                  const proxyPath = videoProxyMap[binding.asset.id];

                  return (
                    <video
                      key={`${slotKey}-${proxyPath ? "proxy" : "raw"}`}
                      src={binding.url}
                      crossOrigin="anonymous"
                      playsInline
                      preload="auto"
                      className="preview-media"
                      style={style}
                      onLoadedMetadata={syncVideoElements}
                      onLoadedData={syncVideoElements}
                      onCanPlay={syncVideoElements}
                      onError={() => {
                        const badId = binding.asset.id;
                        setUnsupportedVideoAssets((prev) => {
                          if (prev.has(badId)) return prev;
                          const next = new Set(prev);
                          next.add(badId);
                          return next;
                        });
                        if (!proxyPath) {
                          requestPlayableVideoProxy(binding.asset);
                        }
                      }}
                      ref={(node) => {
                        if (node) {
                          videoElMapRef.current.set(slotKey, node);
                        } else {
                          videoElMapRef.current.delete(slotKey);
                        }
                      }}
                    />
                  );
                })
              )}

              {/* 图片与纯色层 */}
              {visualLayers.map((layer, idx) => {
                if (layer.kind === "video") return null;
                const asset = layer.sourceAssetId ? assetMap.get(layer.sourceAssetId) : null;
                const url = resolveStreamUrl(asset);
                const style = { ...mediaStyle(layer), zIndex: (idx + 1) * 4 + 3 };

                if (layer.kind === "image" && url) {
                  return (
                    <img
                      key={layer.id}
                      src={url}
                      alt={layer.label ?? ""}
                      className="preview-media"
                      style={style}
                    />
                  );
                }
                if (layer.kind === "solid") {
                  return (
                    <div key={layer.id} className="preview-media preview-solid" style={style} />
                  );
                }
                return null;
              })}

              {visualLayers.length === 0 && (
                <div className="preview-empty">
                  <span>{activeItems.length === 0 ? "当前帧无视觉片段" : "音频 / 字幕层活跃中"}</span>
                </div>
              )}
            </>
          )}

          {!(effectiveUseGpu && gpuFrame) &&
            textOverlays.map((item) => (
              <div key={item.id} className="preview-text-overlay" style={mediaStyle(item)}>
                {item.text || item.label || "文字层"}
              </div>
            ))}

          {/* 所见即拖：选中画面直接拖拽定位与四角缩放控制框 */}
          {selectedActiveVisual && !previewingDraft && (
            <div
              className="canvas-transform-box"
              style={{
                transform: `translate(${selectedActiveVisual.transform.x}%, ${selectedActiveVisual.transform.y}%) scale(${selectedActiveVisual.transform.scaleX}, ${selectedActiveVisual.transform.scaleY}) rotate(${selectedActiveVisual.transform.rotation}deg)`,
              }}
              onPointerDown={(e) => startCanvasMove(e, selectedActiveVisual)}
              title="直接拖动移动画面位置，拖动四角控制点缩放"
            >
              {(["tl", "tr", "bl", "br"] as const).map((corner) => (
                <span
                  key={corner}
                  className={`corner-handle ${corner}`}
                  onPointerDown={(e) => startCanvasScale(e, selectedActiveVisual)}
                />
              ))}
            </div>
          )}

          {selectedActiveVisual && !previewingDraft && (
            <div className="canvas-hud-pill">
              <span className="mono">
                X:{selectedActiveVisual.transform.x.toFixed(0)}% Y:
                {selectedActiveVisual.transform.y.toFixed(0)}% ·{" "}
                {Math.round(selectedActiveVisual.transform.scaleX * 100)}%
              </span>
              <button
                className="btn-xs"
                onClick={() =>
                  onUpdateItem(selectedActiveVisual.id, {
                    transform: defaultClipTransform(),
                    filters: defaultClipFilters(),
                  })
                }
              >
                重置
              </button>
            </div>
          )}
        </div>
      </div>

      <div className="transport-bar">
        <div className="transport-controls">
          <button className="btn-xs" onClick={() => onSeekFrame(0)} title="回到起点">
            ⏮
          </button>
          <button
            className="btn-xs"
            onClick={() => onSeekFrame(Math.max(0, playheadFrame - 1))}
            title="上一帧 (←)"
          >
            ◀
          </button>
          <button
            className="btn-xs primary"
            onClick={() => {
              unlockVideoAndAudio();
              onTogglePlay();
            }}
            title="播放 / 暂停 (Space)"
          >
            {isPlaying ? "⏸ 暂停" : "▶ 播放"}
          </button>
          {isPlaying && playbackSpeed !== 1 && (
            <span className="save-pill saving mono">
              {playbackSpeed > 0 ? `${playbackSpeed}x ▶` : `${playbackSpeed}x ◀`}
            </span>
          )}
          <button
            className="btn-xs"
            onClick={() => onSeekFrame(playheadFrame + 1)}
            title="下一帧 (→)"
          >
            ▶
          </button>
        </div>

        <div className="timecode-readout">
          <strong className="mono">{formatTimecode(playheadFrame, timeline.fps)}</strong>
          <span className="mono muted">/ {formatTimecode(endFrame, timeline.fps)}</span>
        </div>

        <div className="transport-right">
          <div className="preview-volume-ctrl">
            <button
              className={`btn-xs ${masterMuted || masterVolume === 0 ? "danger" : ""}`}
              onClick={() => {
                unlockVideoAndAudio();
                setMasterMuted((m) => !m);
              }}
              title={masterMuted ? "取消预览静音" : "静音预览"}
              aria-label={masterMuted ? "已静音" : "声音开启"}
            >
              {masterMuted || masterVolume === 0 ? "静音" : "声音"}
            </button>
            <input
              type="range"
              className="volume-slider"
              min={0}
              max={1}
              step={0.05}
              value={masterMuted ? 0 : masterVolume}
              onChange={(e) => {
                unlockVideoAndAudio();
                const v = Number(e.target.value);
                setMasterVolume(v);
                if (v > 0 && masterMuted) setMasterMuted(false);
              }}
              title={`预览主音量 ${Math.round((masterMuted ? 0 : masterVolume) * 100)}%`}
            />
            {(videoAudioBlocked || audioStatus.autoplayBlocked) && (
              <button
                type="button"
                className="btn-xs primary"
                onClick={unlockVideoAndAudio}
                title="WebView 自动播放策略拦截了声音，点击立即解锁"
              >
                🔊 解锁声音
              </button>
            )}
            {audioStatus.loadingCount > 0 && (
              <span className="save-pill saving" title="正在后台准备音频流">
                音频加载中…
              </span>
            )}
            {audioStatus.lastError && audioStatus.loadingCount === 0 && (
              <span className="save-pill error" title={audioStatus.lastError}>
                音频异常
              </span>
            )}
          </div>
          <div className="active-layer-count muted">
            活跃层：{effectiveUseGpu && gpuFrame ? gpuFrame.activeLayers : activeItems.length}
          </div>
        </div>
      </div>
    </section>
  );
});
