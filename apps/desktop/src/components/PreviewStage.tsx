import {
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type MutableRefObject,
  type CSSProperties,
} from "react";
import {
  IconGpu,
  IconPause,
  IconPlay,
  IconSkipStart,
  IconStepBack,
  IconStepForward,
  IconVolume,
  IconVolumeMute,
} from "./Icons";
import { aspectOf, CANVAS_ASPECTS, portraitInLandscape } from "../editor/canvas";
import { captionCss, captionPreset, captionStyleOf } from "../editor/captions";
import { TextLayerCache, textLayerRequest, upcomingTextItems, type RenderedText } from "../editor/textLayers";
import { evalFilters, evalTransform, setPropValue, valueAt } from "../editor/keyframes";
import { PROXY_MODES, type ProxyMode } from "../editor/proxies";
import { playbackDiag } from "../editor/playbackDiag";
import { cropClipPath } from "../editor/crop";
import { rateAt, srcOffset } from "../editor/speedCurve";
import { AudioMeter } from "./AudioMeter";
import { clampToPicture, PAUSED_SEEK_TOLERANCE_SEC, pausedSourceSec, planTrackSlots, prerollTarget } from "../editor/videoSlots";
import { resolveTransitions } from "../editor/transitions";
import { PreviewAudioEngine } from "../audio/previewAudioEngine";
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
  usesCaptionStyle,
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
  /** 换画幅（"9:16" 等） */
  onChangeCanvas?: (aspect: string) => void;
  masterClockRef?: MutableRefObject<(() => number | null) | null>;
  /** 剪辑代理（素材 ID → 代理路径，关闭代理时为空）：短 GOP 720p，拖动播放头 / 倒放更流畅 */
  editProxyMap?: Record<string, string>;
  useEditProxies?: boolean;
  pendingProxyCount?: number;
  onToggleEditProxies?: () => void;
  proxyMode?: ProxyMode;
  onChangeProxyMode?: (mode: ProxyMode) => void;
}

const NO_PROXIES: Record<string, string> = {};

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
  /** 第一帧画面的时间（秒） */
  firstFrameSec: number;
  mode: "active" | "preroll" | "idle";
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

/** 播放中 seek 视频时预留的解码延迟（实测 WebKit 播放中 seek 到出帧约 40–130ms） */
const VIDEO_SEEK_LEAD_SEC = 0.08;
/** 画面与声音时钟偏差超过该值才 seek，否则用倍速微调追赶 */
const VIDEO_RESEEK_DRIFT_SEC = 0.25;
/** 偏差在该范围内视为同步，不调整倍速 */
const VIDEO_DRIFT_DEADBAND_SEC = 0.02;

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
  onChangeCanvas,
  masterClockRef,
  editProxyMap = NO_PROXIES,
  useEditProxies = false,
  pendingProxyCount = 0,
  onToggleEditProxies,
  proxyMode = "auto",
  onChangeProxyMode,
}: PreviewStageProps) {
  const renderStartMs = performance.now();
  const canvasAspect = aspectOf(timeline.width, timeline.height);
  const needsPortrait = useMemo(() => portraitInLandscape(timeline, assets), [timeline, assets]);
  // 暂停时拖动播放头：上一次 seek 尚未完成时只记下最新目标，seeked 后再跳过去（不打断正在进行的解码）
  const pendingSeekRef = useRef<WeakMap<HTMLVideoElement, number>>(new WeakMap());
  // 每个视频上次微移到的时间。系统 WebKit 在刚加载完、或停在没有画面的位置之后，单独一次定位完成时
  // 可能不刷新画面（一直是黑的），直到再定位一次；因此停稳后补一次 1 毫秒的微移（仍是同一帧）
  const nudgedToRef = useRef<WeakMap<HTMLVideoElement, number>>(new WeakMap());
  const videoElMapRef = useRef<Map<string, HTMLVideoElement>>(new Map());
  const lastVideoSeekMsRef = useRef<Map<string, number>>(new Map());
  const lastSyncedClipBySlotRef = useRef<Map<string, string>>(new Map());
  const lastPrerollTargetRef = useRef<Map<string, string>>(new Map());
  const trackSlotAllocRef = useRef<Map<string, Array<string | null>>>(new Map());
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
  /** gpuFrame 对应的时间轴帧，用于判断叠加层是否跟得上播放头 */
  const [gpuFrameAt, setGpuFrameAt] = useState(-1);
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
  const [, setAudioTick] = useState(0);
  const audioEngineRef = useRef<PreviewAudioEngine | null>(null);

  const getAudioEngine = useCallback(() => {
    if (!audioEngineRef.current) {
      audioEngineRef.current = new PreviewAudioEngine(() => {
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

  // 素材重新链接（路径变化）后清掉旧文件的失败标记与播放代理，按新文件重新尝试硬件直出
  const assetPathRef = useRef<Map<string, string>>(new Map());
  useEffect(() => {
    const changed: string[] = [];
    for (const a of assets) {
      const p = a.originalFilePath || a.src;
      const prev = assetPathRef.current.get(a.id);
      if (prev !== undefined && prev !== p) changed.push(a.id);
      assetPathRef.current.set(a.id, p);
    }
    if (changed.length === 0) return;
    for (const id of changed) requestedVideoProxyRef.current.delete(id);
    setUnsupportedVideoAssets((prev) => {
      if (!changed.some((id) => prev.has(id))) return prev;
      const next = new Set(prev);
      changed.forEach((id) => next.delete(id));
      return next;
    });
    setVideoProxyMap((prev) => {
      if (!changed.some((id) => id in prev)) return prev;
      const next = { ...prev };
      changed.forEach((id) => delete next[id]);
      return next;
    });
  }, [assets]);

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
  // 选中画面在播放头处的实际变换（含关键帧动画），控制框与读数按它绘制
  const selectedLiveTransform = useMemo(
    () =>
      selectedActiveVisual
        ? evalTransform(selectedActiveVisual.transform, Math.max(0, playheadFrame - selectedActiveVisual.startFrame))
        : null,
    [playheadFrame, selectedActiveVisual]
  );

  const textOverlays = useMemo(
    () => activeItems.filter((i) => i.kind === "text"),
    [activeItems]
  );

  // 文字直接用导出同一套光栅化画好的图，预览与导出的换行 / 字号 / 底框 / emoji 完全一致；
  // 提前 3 秒画好，播放时不用等
  const [, setTextLayerTick] = useState(0);
  const textCacheRef = useRef<TextLayerCache | null>(null);
  if (!textCacheRef.current) {
    textCacheRef.current = new TextLayerCache(
      (r) => desktopBridge.renderTextLayer(r.text, r.style, r.width, r.height),
      () => mountedRef.current && setTextLayerTick((n) => n + 1)
    );
  }
  const textAheadFrom = Math.floor(playheadFrame / Math.max(1, timeline.fps));
  const textItemKey = textOverlays.map((i) => i.id).join(",");
  useEffect(() => {
    if (!isTauriRuntime()) return;
    const from = textAheadFrom * Math.max(1, timeline.fps);
    const soon = upcomingTextItems(timeline.items, from, timeline.fps * 4);
    // 正在显示的最先画
    const wanted = [...textOverlays, ...soon.filter((i) => !textOverlays.some((t) => t.id === i.id))];
    textCacheRef.current?.want(wanted.flatMap((i) => textLayerRequest(i, timeline) ?? []));
    // textOverlays 每帧都是新数组，只看其中有哪些条目
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [timeline, textAheadFrom, textItemKey]);

  // 正在改字 / 调样式时新图还没画好：先留着这条文字的上一张，避免闪烁
  const lastTextLayerRef = useRef(new Map<string, RenderedText>());
  const textLayerFor = (item: TimelineItem): RenderedText | null | "failed" => {
    if (!isTauriRuntime()) return "failed";
    const req = textLayerRequest(item, timeline);
    if (!req) return null;
    const hit = textCacheRef.current?.get(req.key);
    if (hit === undefined) return lastTextLayerRef.current.get(item.id) ?? null;
    if (hit && hit !== "failed") lastTextLayerRef.current.set(item.id, hit);
    else lastTextLayerRef.current.delete(item.id);
    return hit;
  };
  useEffect(() => {
    const showing = new Set(textOverlays.map((i) => i.id));
    for (const id of lastTextLayerRef.current.keys()) if (!showing.has(id)) lastTextLayerRef.current.delete(id);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [textItemKey]);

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
        return (
          requiresPlayableVideoProxy(rawPath) &&
          !videoProxyMap[item.sourceAssetId] &&
          !editProxyMap[item.sourceAssetId]
        );
      }),
    [assetMap, editProxyMap, unsupportedVideoAssets, videoProxyMap, visualLayers]
  );
  const effectiveUseGpu = isTauriRuntime() && (useGpuEngine || needsWgpuFallback);

  // 转场 / 3D LUT 无法用 <video> + CSS 呈现：播放头处于转场时间窗、或画面里有套 LUT 的片段时，
  // 在视频上方叠加 wgpu 精确帧（底下的视频照常播放，离开该区域无缝切回，无需重新 seek）
  const resolvedTransitions = useMemo(() => resolveTransitions(timeline), [timeline]);
  const activeTransitions = useMemo(
    () =>
      resolvedTransitions.filter(
        (t) =>
          playheadFrame >= t.startFrame &&
          playheadFrame < t.endFrame &&
          !timeline.tracks[t.outgoing.trackId]?.hidden
      ),
    [playheadFrame, resolvedTransitions, timeline.tracks]
  );
  const gpuOverlayActive =
    isTauriRuntime() &&
    !effectiveUseGpu &&
    (activeTransitions.length > 0 ||
      visualLayers.some((i) => Boolean(i.filters.lutPath) && (i.filters.lutStrength ?? 1) > 0.001));
  // 精绘帧落后播放头太多时（播放中渲染跟不上）先显示底层视频，避免画面冻住
  const showGpuOverlay =
    gpuOverlayActive &&
    gpuFrame !== null &&
    Math.abs(gpuFrameAt - playheadFrame) <= (isPlaying ? Math.max(3, Math.round(timeline.fps / 8)) : 0);

  // 正在用的视频文件的第一帧时间：读到之前按 0 处理，读到后自动重新对位
  const [firstFrameSec, setFirstFrameSec] = useState<Record<string, number>>({});
  const requestedFirstFrameRef = useRef(new Set<string>());
  useEffect(() => {
    if (!isTauriRuntime()) return;
    for (const asset of assets) {
      const path = videoProxyMap[asset.id] ?? editProxyMap[asset.id] ?? (asset.originalFilePath || asset.src);
      if (asset.kind !== "video" || !path || requestedFirstFrameRef.current.has(path)) continue;
      requestedFirstFrameRef.current.add(path);
      desktopBridge
        .getVideoFirstFrameSec(path)
        .then((sec) => {
          if (mountedRef.current && sec > 0) setFirstFrameSec((prev) => ({ ...prev, [path]: sec }));
        })
        .catch(() => requestedFirstFrameRef.current.delete(path));
    }
  }, [assets, editProxyMap, videoProxyMap]);

  // A/B 双缓冲常驻视频槽位规划：按轨道持久化复用 2 个 <video> 节点，彻底消灭剪辑切点间的黑屏闪烁
  // 每条轨道的视频片段（按开始帧排序）：只在时间轴变化时重算，播放中每次提交只做查找
  const videosByTrack = useMemo(() => {
    const map = new Map<string, TimelineItem[]>();
    for (const i of timeline.items) {
      if (i.kind !== "video" || i.disabled || !i.sourceAssetId) continue;
      const list = map.get(i.trackId) ?? [];
      list.push(i);
      map.set(i.trackId, list);
    }
    for (const list of map.values()) list.sort((a, b) => a.startFrame - b.startFrame);
    return map;
  }, [timeline.items]);

  // 常驻视频槽位规划：每条轨道 SLOTS_PER_TRACK 个 <video>，当前片段 + 接下来的片段提前静音预跑，切点只切换显示
  const trackVideoSlots = useMemo(() => {
    const fps = Math.max(1, timeline.fps);
    const orderedTracksBottomUp = [...timeline.trackOrder].reverse();
    const result: Array<{
      trackId: string;
      zBase: number;
      slots: Array<VideoSlotBinding | null>;
    }> = [];

    orderedTracksBottomUp.forEach((trackId, trackIdx) => {
      const track = timeline.tracks[trackId];
      if (!track || track.hidden) return;
      const trackVideos = videosByTrack.get(trackId) ?? [];
      if (trackVideos.length === 0) return;
      const byId = new Map(trackVideos.map((c) => [c.id, c]));

      const buildBinding = (clip: TimelineItem, mode: VideoSlotBinding["mode"]): VideoSlotBinding | null => {
        if (!clip.sourceAssetId) return null;
        const asset = assetMap.get(clip.sourceAssetId);
        if (!asset) return null;
        const rawPath = asset.originalFilePath || asset.src;
        // 播放兼容代理（MKV 等）优先；否则使用剪辑代理（已生成且开启时）
        const proxyPath = videoProxyMap[asset.id] ?? editProxyMap[asset.id];
        if (requiresPlayableVideoProxy(rawPath) && !proxyPath) return null;
        const url = resolveStreamUrl(asset, proxyPath);
        if (!url) return null;
        return { clip, asset, url, firstFrameSec: firstFrameSec[proxyPath ?? rawPath] ?? 0, mode };
      };

      const prev = trackSlotAllocRef.current.get(trackId) ?? [];
      const plan = planTrackSlots(trackVideos, playheadFrame, fps, prev);
      trackSlotAllocRef.current.set(
        trackId,
        plan.map((p) => p?.clipId ?? null)
      );
      result.push({
        trackId,
        zBase: (trackIdx + 1) * 4,
        slots: plan.map((p) => {
          const clip = p ? byId.get(p.clipId) : undefined;
          return clip && p ? buildBinding(clip, p.mode) : null;
        }),
      });
    });

    return result;
  }, [assetMap, firstFrameSec, playheadFrame, resolveStreamUrl, timeline.fps, timeline.trackOrder, timeline.tracks, videoProxyMap, editProxyMap, videosByTrack]);

  // 时间轴声音统一由 Rust 混音 + Web Audio 排队播放（与导出一致，跳剪点采样级连续），并作为预览主时钟。
  // 只在播放状态 / 倍速 / 工程内容 / 音量变化时同步；起播帧取当下的播放头。
  const playheadFrameRef = useRef(playheadFrame);
  playheadFrameRef.current = playheadFrame;
  useLayoutEffect(() => {
    getAudioEngine().sync({
      isPlaying,
      playbackSpeed,
      frame: playheadFrameRef.current,
      fps: timeline.fps,
      doc,
      volume: masterVolume,
      muted: masterMuted,
    });
  }, [doc, getAudioEngine, isPlaying, masterMuted, masterVolume, playbackSpeed, timeline.fps]);

  // 首次用户交互即创建并恢复 AudioContext（WebView 自动播放策略要求在用户手势内启动音频）
  useEffect(() => {
    const unlock = () => getAudioEngine().unlock();
    window.addEventListener("pointerdown", unlock, { once: true, capture: true });
    window.addEventListener("keydown", unlock, { once: true, capture: true });
    return () => {
      window.removeEventListener("pointerdown", unlock, { capture: true });
      window.removeEventListener("keydown", unlock, { capture: true });
    };
  }, [getAudioEngine]);

  const audioStatus = audioEngineRef.current?.getStatus() ?? {
    blocked: false,
    lastError: null,
    playing: false,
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
            ? Math.round(item.srcInFrame + srcOffset(item, localFrames))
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
          ...(() => {
            // 关键帧动画（推拉缩放）按当前帧求值，动画进行中每帧都要重绘
            const t = evalTransform(item.transform, localFrames);
            return [t.x.toFixed(2), t.y.toFixed(2), t.scaleX.toFixed(4), t.scaleY.toFixed(4), t.rotation, t.opacity];
          })(),
          Math.round(fadeFactor * 100),
          ...(() => {
            // 调色关键帧同样逐帧求值
            const f = evalFilters(item, Math.max(0, localFrames));
            return [f.brightness.toFixed(3), f.contrast.toFixed(3), f.saturation.toFixed(3)];
          })(),
          item.filters.blur,
          item.filters.lutPath ?? "",
          item.filters.lutStrength ?? 1,
        ].join(":");
      });
    // 转场进度随帧变化（两侧为静态图片时画面同样要重绘）
    const transitions = activeTransitions.map(
      (t) => `${t.transition.id}:${t.transition.type}:${playheadFrame - t.startFrame}/${t.endFrame - t.startFrame}`
    );
    // 代理开关 / 新代理就绪后 Rust 端改用代理解码，需要重绘
    const proxyKey = Object.keys(editProxyMap).sort().join(",");
    return `${renderDims.targetW}x${renderDims.targetH}@${timeline.fps}|${proxyKey}|${layers.join("|")}|${transitions.join("|")}`;
  }, [activeItems, activeTransitions, editProxyMap, playheadFrame, renderDims.targetH, renderDims.targetW, timeline.fps]);

  const pumpRenderQueue = useCallback(() => {
    if (inFlightRef.current) return;
    const job = pendingJobRef.current;
    if (!job) return;
    pendingJobRef.current = null;
    inFlightRef.current = true;

    const docToSend = lastSentDocRef.current === job.doc ? null : job.doc;
    const gpuStart = performance.now();
    desktopBridge
      .renderPreviewFrame(docToSend, job.frame, job.width, job.height)
      .then((res) => {
        playbackDiag.gpuFrame(performance.now() - gpuStart);
        if (!mountedRef.current) return;
        if (res) {
          lastSentDocRef.current = job.doc;
          lastRenderedKeyRef.current = job.key;
          setGpuFrame(res);
          setGpuFrameAt(job.frame);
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

  // Rust wgpu 逐帧精确合成渲染（wgpu 模式 / MKV 等特殊容器回退 / 转场与 LUT 叠加层）
  useEffect(() => {
    if (!effectiveUseGpu && !gpuOverlayActive) return;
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
    gpuOverlayActive,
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
  }, [gpuFrame, showGpuOverlay]);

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

        // 预跑槽位：切点前 PREROLL_RUN_SEC 开始静音播放，并按声音时钟对齐到「切点时恰好到入点」的位置；
        // 到切点只切换显示，不再临时 play()（系统播放器起播要 0.2~0.3 秒，临时起播每个切点都会停一下）
        if (binding.mode === "preroll") {
          if (!el.muted) el.muted = true;
          lastSyncedClipBySlotRef.current.set(slotKey, `preroll:${item.id}`);
          const maxT =
            Number.isFinite(el.duration) && el.duration > 0 ? Math.max(0, el.duration - 0.03) : Number.POSITIVE_INFINITY;
          const holdAt = (at: number) => {
            const sec = clampToPicture(at, binding.firstFrameSec, maxT);
            if (!el.paused) el.pause();
            const sig = `${item.id}:${sec.toFixed(2)}`;
            if (el.readyState >= 1 && !el.seeking && lastPrerollTargetRef.current.get(slotKey) !== sig) {
              lastPrerollTargetRef.current.set(slotKey, sig);
              if (el.currentTime < binding.firstFrameSec || Math.abs(el.currentTime - sec) > 0.05) {
                try {
                  el.currentTime = Math.min(maxT, sec);
                } catch {
                  // ignore
                }
              }
            }
          };
          if (!(isPlaying && playbackSpeed > 0)) {
            // 暂停：停在入点（拖动播放头进入该片段时立刻有画面）
            holdAt(pausedSourceSec(item.srcInFrame, fps));
            return;
          }
          const liveFrame = audioEngineRef.current?.clockFrame() ?? playheadFrame;
          const pt = prerollTarget(item, liveFrame, fps, playbackSpeed);
          if (!pt.running) {
            holdAt(pt.startSec);
            return;
          }
          lastPrerollTargetRef.current.delete(slotKey);
          // 预跑在入点之前：按入点处的瞬时倍速（速度曲线）跑
          const baseRate = Math.max(0.1, Math.min(8, rateAt(item, 0) * playbackSpeed));
          const target = clampToPicture(pt.sec, binding.firstFrameSec, maxT);
          const drift = target - el.currentTime;
          const secToCut = (item.startFrame - liveFrame) / fps / Math.max(0.25, playbackSpeed);
          const nowMs = performance.now();
          const lastSeek = lastVideoSeekMsRef.current.get(slotKey) ?? 0;
          const seekAhead = (why: string) => {
            if (el.seeking) return;
            playbackDiag.note(`预跑${why} drift=${drift.toFixed(3)}s`);
            try {
              // 起播 / seek 后出帧有延迟：从略靠后的位置起跑
              el.currentTime = Math.min(maxT, target + VIDEO_SEEK_LEAD_SEC * baseRate);
              lastVideoSeekMsRef.current.set(slotKey, nowMs);
            } catch {
              // ignore
            }
          };
          if (el.paused) {
            if (el.readyState >= 1 && Math.abs(drift) > 0.08) seekAhead("起跑");
            if (Math.abs(el.playbackRate - baseRate) > 0.01) {
              try {
                el.playbackRate = baseRate;
              } catch {
                // ignore
              }
            }
            el.play().catch(() => {});
          } else if (el.readyState >= 1 && !el.seeking) {
            // 隐藏状态下对齐不影响画面：偏差大且离切点还够远就直接 seek，否则用较大幅度的倍速追
            if (Math.abs(drift) > 0.12 && secToCut > 0.35 && nowMs - lastSeek > 400) {
              seekAhead("对齐");
            } else {
              const nudge =
                Math.abs(drift) > VIDEO_DRIFT_DEADBAND_SEC ? Math.max(-0.15, Math.min(0.15, drift * 1.2)) : 0;
              const desiredRate = baseRate * (1 + nudge);
              if (Math.abs(el.playbackRate - desiredRate) > 0.004) {
                try {
                  el.playbackRate = desiredRate;
                } catch {
                  // ignore
                }
              }
            }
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
        const targetSec = pausedSourceSec(item.srcInFrame + srcOffset(item, localFrames), fps);
        const maxT =
          Number.isFinite(el.duration) && el.duration > 0
            ? Math.max(0, el.duration - 0.03)
            : Math.max(targetSec, binding.firstFrameSec + 0.001);
        const clampedTarget = clampToPicture(targetSec, binding.firstFrameSec, maxT);

        // 声音统一由预览混音输出：视频元素永远静音，只负责画面，因此可以自由微调倍速追时钟而不产生音频重采样
        if (!el.muted) el.muted = true;

        if (isPlaying && playbackSpeed > 0) {
          // 以声音主时钟（每次调用实时读取）为准计算画面应处位置，而不是 25fps 节流后的播放头
          const liveFrame = audioEngineRef.current?.clockFrame() ?? playheadFrame;
          // 速度曲线：倍速随片段内位置变化，每次同步按当前位置的瞬时倍速设置
          const baseRate = Math.max(0.1, Math.min(8, rateAt(item, liveFrame - item.startFrame) * playbackSpeed));
          const liveTarget = clampToPicture(
            (item.srcInFrame + srcOffset(item, liveFrame - item.startFrame)) / fps,
            binding.firstFrameSec,
            maxT
          );
          const drift = liveTarget - el.currentTime;
          const nowMs = performance.now();
          if (!clipSwitched) playbackDiag.drift(drift);
          const seekTo = (t: number, why: string) => {
            playbackDiag.seek(`${why} drift=${drift.toFixed(3)}s rs=${el.readyState}`);
            try {
              el.currentTime = Math.min(maxT, t);
              lastVideoSeekMsRef.current.set(slotKey, nowMs);
            } catch {
              // ignore
            }
          };

          if (clipSwitched) playbackDiag.cutDrift(drift, wasPreroll);
          // 跨入跳剪后的新片段：命中已预热的 A/B 备用槽且偏差在 0.30s 内则不再 seek；否则立即 seek（预留解码延迟）
          const seekThreshold = wasPreroll ? 0.3 : 0.08;
          if (clipSwitched && el.readyState >= 1 && Math.abs(drift) > seekThreshold) {
            seekTo(liveTarget + VIDEO_SEEK_LEAD_SEC * baseRate, "换片段");
          }

          if (el.paused) {
            if (!clipSwitched && el.readyState >= 1 && Math.abs(drift) > 0.08) {
              seekTo(liveTarget + VIDEO_SEEK_LEAD_SEC * baseRate, "暂停态起播");
            }
            if (Math.abs(el.playbackRate - baseRate) > 0.01) {
              try {
                el.playbackRate = baseRate;
              } catch {
                // ignore
              }
            }
            el.play().catch(() => {});
          } else if (el.readyState >= 1 && !clipSwitched && !el.seeking) {
            const lastSeek = lastVideoSeekMsRef.current.get(slotKey) ?? 0;
            if (Math.abs(drift) > VIDEO_RESEEK_DRIFT_SEC && nowMs - lastSeek > 1000) {
              seekTo(liveTarget + VIDEO_SEEK_LEAD_SEC * baseRate, "漂移过大");
            } else {
              // 小幅漂移用倍速微调平滑追赶（静音视频，无副作用），避免 seek 造成画面停顿
              const nudge =
                Math.abs(drift) > VIDEO_DRIFT_DEADBAND_SEC
                  ? Math.max(-0.08, Math.min(0.08, drift * 0.8))
                  : 0;
              const desiredRate = baseRate * (1 + nudge);
              if (Math.abs(el.playbackRate - desiredRate) > 0.004) {
                playbackDiag.rateChange();
                try {
                  el.playbackRate = desiredRate;
                } catch {
                  // ignore
                }
              }
            }
          }
        } else {
          el.muted = true;
          if (!el.paused) {
            el.pause();
          }
          const beforePicture = el.currentTime < binding.firstFrameSec;
          if (el.readyState >= 1 && (beforePicture || Math.abs(el.currentTime - clampedTarget) > PAUSED_SEEK_TOLERANCE_SEC)) {
            if (el.seeking) {
              pendingSeekRef.current.set(el, clampedTarget);
            } else {
              try {
                el.currentTime = clampedTarget;
              } catch {
                // ignore
              }
            }
          }
        }
      });
    }
  }, [effectiveUseGpu, isPlaying, playbackSpeed, playheadFrame, timeline.fps, trackVideoSlots]);

  const getMeterLevels = useCallback(() => audioEngineRef.current?.levels() ?? null, []);

  const unlockVideoAndAudio = useCallback(() => {
    getAudioEngine().unlock();
  }, [getAudioEngine]);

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
      // 声音主时钟优先；音频被拦截 / 未就绪时才退回视频元素时钟
      const audioFrame = audioEngineRef.current?.clockFrame() ?? null;
      if (audioFrame !== null) return audioFrame;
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

  // 在绘制前同步视频槽位：跨切点时与播放头提交同一帧完成换槽，不再晚一帧
  useLayoutEffect(() => {
    const t0 = performance.now();
    syncVideoElements();
    if (playbackDiag.enabled) playbackDiag.measure("视频同步", performance.now() - t0);
  }, [syncVideoElements]);

  // 播放诊断：渲染耗时（本组件渲染到布局副作用完成）
  useLayoutEffect(() => {
    if (playbackDiag.enabled && isPlaying) playbackDiag.render(performance.now() - renderStartMs);
  });
  // 播放诊断：每秒采样视频丢帧；记录预览模式
  useEffect(() => {
    if (!playbackDiag.enabled || !isPlaying) return;
    playbackDiag.note(effectiveUseGpu ? "预览模式: wgpu 逐帧渲染" : gpuOverlayActive ? "预览模式: 视频 + wgpu 叠加" : "预览模式: 硬件视频");
    const id = window.setInterval(() => {
      playbackDiag.sampleVideo(Array.from(videoElMapRef.current.values()));
      const st = audioEngineRef.current?.getStatus();
      if (st?.blocked) playbackDiag.note("音频被自动播放策略拦截：主时钟退回视频 / 墙钟");
      if (st?.lastError) playbackDiag.note(`音频混音错误: ${st.lastError.slice(0, 80)}`);
    }, 1000);
    return () => window.clearInterval(id);
  }, [effectiveUseGpu, gpuOverlayActive, isPlaying]);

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
        playbackDiag.note(`解码错误降级 wgpu: ${assetId} code=${el.error.code}`);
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
        playbackDiag.note(`看门狗降级 wgpu: ${assetId} rs=${el?.readyState ?? "无"}`);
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
    // 有关键帧动画时以播放头处的实际值为起点，并在播放头处自动打点
    const local = Math.max(0, Math.min(item.durationInFrames - 1, playheadFrame - item.startFrame));
    const baseTx = valueAt(item, "x", local);
    const baseTy = valueAt(item, "y", local);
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
      const withX = setPropValue(item, "x", Math.round(nextX * 10) / 10, local);
      onUpdateItem(item.id, {
        transform: setPropValue(withX, "y", Math.round(nextY * 10) / 10, local).transform,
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

    const local = Math.max(0, Math.min(item.durationInFrames - 1, playheadFrame - item.startFrame));
    const cx = rect.left + rect.width * (0.5 + valueAt(item, "x", local) / 100);
    const cy = rect.top + rect.height * (0.5 + valueAt(item, "y", local) / 100);
    const baseDist = Math.max(12, Math.hypot(e.clientX - cx, e.clientY - cy));
    const baseScale = valueAt(item, "scale", local);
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
        transform: setPropValue(item, "scale", nextScale, local).transform,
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
    // 关键帧（推拉缩放）按当前帧求值
    const tr = evalTransform(item.transform, Math.max(0, localFrames));
    const finalOpacity = Math.max(0, Math.min(1, tr.opacity * fadeEnv));
    const hasTransform =
      tr.x !== 0 ||
      tr.y !== 0 ||
      tr.scaleX !== 1 ||
      tr.scaleY !== 1 ||
      tr.rotation !== 0;
    // 画面裁剪：按素材在画布中的实际区域换算（与导出一致）
    const srcAsset = item.sourceAssetId ? assetMap.get(item.sourceAssetId) : undefined;
    const clipPath = cropClipPath(item.transform, srcAsset?.width, srcAsset?.height, timeline.width, timeline.height);
    // 亮度 / 对比度 / 饱和度关键帧按当前帧求值
    const fl = evalFilters(item, Math.max(0, localFrames));
    const hasFilter = fl.brightness !== 1 || fl.contrast !== 1 || fl.saturation !== 1 || fl.blur !== 0;

    // 默认无滤镜/无变换时不挂载 CSS filter/transform，确保 WKWebView 走零拷贝硬件直通图层
    return {
      ...(hasTransform
        ? {
            transform: `translate(${tr.x}%, ${tr.y}%) scale(${tr.scaleX}, ${tr.scaleY}) rotate(${tr.rotation}deg)`,
          }
        : {}),
      ...(finalOpacity < 0.999 ? { opacity: finalOpacity } : {}),
      ...(clipPath ? { clipPath, WebkitClipPath: clipPath } : {}),
      ...(hasFilter
        ? {
            filter: `brightness(${fl.brightness}) contrast(${fl.contrast}) saturate(${fl.saturation}) blur(${
              canvasDisplayWidth > 0 ? (fl.blur * canvasDisplayWidth) / Math.max(1, timeline.width) : fl.blur
            }px)`,
          }
        : {}),
    };
  };

  return (
    <section className="panel preview-stage">
      <div className={`panel-header preview-header ${effectiveUseGpu ? "gpu-on" : ""}`}>
        <span className="monitor-title-row">
          {onChangeCanvas ? (
            <select
              className="quality-select canvas-select"
              value={canvasAspect ?? ""}
              onChange={(e) => onChangeCanvas(e.target.value)}
              title={`画幅：发抖音 / 视频号选 9:16，发 B 站选 16:9。当前画布 ${timeline.width}×${timeline.height}`}
            >
              {canvasAspect === null && <option value="">{`${timeline.width}×${timeline.height}`}</option>}
              {CANVAS_ASPECTS.map((a) => (
                <option key={a.id} value={a.id}>
                  {a.label}
                </option>
              ))}
            </select>
          ) : (
            <span className="monitor-res mono">
              {timeline.width}×{timeline.height}
            </span>
          )}
          {onChangeCanvas && needsPortrait && (
            <button className="btn-pill canvas-hint" onClick={() => onChangeCanvas("9:16")} title="素材是竖拍的，画布却是横屏，两侧会是黑边。点击改成 9:16 竖屏（⌘Z 可撤回）">
              <span className="wide-only">素材是竖拍，</span>改成竖屏
            </button>
          )}
          {onChangeFps ? (
            <select
              className="quality-select"
              value={[24, 25, 30, 50, 60].includes(timeline.fps) ? timeline.fps : 30}
              onChange={(e) => onChangeFps(Number(e.target.value))}
              title="切换时间轴工程帧率（所有片段自动按比例对齐，时长不变）"
            >
              {[24, 25, 30, 50, 60].map((f) => (
                <option key={f} value={f}>
                  {f} fps
                </option>
              ))}
            </select>
          ) : (
            <span className="monitor-res mono">{timeline.fps} fps</span>
          )}
          <span
            className={`engine-dot-pill ${effectiveUseGpu ? "gpu" : "hw"}`}
            title={
              effectiveUseGpu && gpuFrame
                ? `Rust wgpu (${gpuFrame.backend}) · ${gpuFrame.width}×${gpuFrame.height} · ${gpuFrame.renderMs.toFixed(1)}ms`
                : `原画硬件直出 ${timeline.fps}fps`
            }
          >
            <span className="status-dot-sm" />
            <span>{effectiveUseGpu ? "wgpu" : "硬件直出"}</span>
          </span>
          {previewingDraft && <span className="save-pill saving">草稿预览</span>}
          {buildingVideoProxyIds.size > 0 && (
            <span className="save-pill saving" title="正在把视频转成可以流畅播放的格式">
              硬解准备中…
            </span>
          )}
          {videoDiag && (
            <span className="save-pill saving" title={videoDiag}>
              {videoDiag}
            </span>
          )}
          {gpuError && effectiveUseGpu && <span className="save-pill error">GPU 回退</span>}
        </span>
        <div className="header-actions">
          {isTauriRuntime() && effectiveUseGpu && (
            <select
              className="quality-select"
              value={previewQuality}
              onChange={(e) => setPreviewQuality(e.target.value as "1080p" | "720p" | "540p")}
              title="切换 Rust wgpu 逐帧合成画质"
            >
              <option value="1080p">1080p</option>
              <option value="720p">720p</option>
              <option value="540p">540p</option>
            </select>
          )}
          {isTauriRuntime() && onToggleEditProxies && (
            <button
              className={`btn-pill ${useEditProxies ? "active" : ""}`}
              onClick={onToggleEditProxies}
              title="剪辑代理：为 4K / HEVC 等素材生成 720p 短 GOP 代理，拖动与倒放更流畅（导出始终使用原片）"
            >
              代理{pendingProxyCount > 0 && <span className="wide-only">({pendingProxyCount})</span>}
            </button>
          )}
          {isTauriRuntime() && onChangeProxyMode && useEditProxies && (
            <select
              className="quality-select proxy-mode-select"
              value={proxyMode}
              onChange={(e) => onChangeProxyMode(e.target.value as ProxyMode)}
              title={PROXY_MODES.find((m) => m.value === proxyMode)?.hint}
            >
              {PROXY_MODES.map((m) => (
                <option key={m.value} value={m.value} title={m.hint}>
                  {m.label}
                </option>
              ))}
            </select>
          )}
          {isTauriRuntime() && (
            <button
              className={`btn-pill engine-toggle ${useGpuEngine ? "active" : ""}`}
              aria-label={useGpuEngine ? "切换到硬件直出" : "切换到 wgpu 精绘"}
              onClick={() => setUseGpuEngine((v) => !v)}
              title="切换 硬件直出（60fps 流畅播放） / Rust wgpu 逐帧精绘（像素级校验）"
            >
              <IconGpu size={12} />
              <span>{useGpuEngine ? "wgpu" : "精绘"}</span>
            </button>
          )}
        </div>
      </div>

      <div className="preview-viewport-wrap">
        <div
          ref={canvasBoxRef}
          className="preview-canvas"
          style={{ aspectRatio: `${timeline.width} / ${timeline.height}`, "--canvas-ratio": timeline.width / timeline.height } as CSSProperties}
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
                  const proxyPath = videoProxyMap[binding.asset.id] ?? editProxyMap[binding.asset.id];

                  const onUnplayable = () => {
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
                  };
                  return (
                    <video
                      key={`${slotKey}-${proxyPath ? "proxy" : "raw"}`}
                      onLoadStart={(e) => nudgedToRef.current.delete(e.currentTarget)}
                      onSeeked={(e) => {
                        const el = e.currentTarget;
                        const target = pendingSeekRef.current.get(el);
                        pendingSeekRef.current.delete(el);
                        const nudged = nudgedToRef.current.get(el);
                        let next: number | null = null;
                        if (target !== undefined && el.paused && Math.abs(el.currentTime - target) > PAUSED_SEEK_TOLERANCE_SEC) {
                          next = target;
                        } else if (nudged === undefined || (el.paused && Math.abs(el.currentTime - nudged) > 0.0005)) {
                          // 播放中只在刚加载后补一次，避免打断播放
                          next = el.currentTime + 0.001;
                          nudgedToRef.current.set(el, next);
                        }
                        if (next === null) return;
                        try {
                          el.currentTime = next;
                        } catch {
                          // ignore
                        }
                      }}
                      src={binding.url}
                      crossOrigin="anonymous"
                      playsInline
                      preload="auto"
                      className="preview-media"
                      style={style}
                      onWaiting={() => playbackDiag.waiting()}
                      onLoadedMetadata={(e) => {
                        // Windows 上解不了画面（如 HEVC）时不报错，只播声音：宽度为 0
                        if (e.currentTarget.videoWidth === 0) onUnplayable();
                        syncVideoElements();
                      }}
                      onLoadedData={syncVideoElements}
                      onCanPlay={syncVideoElements}
                      onError={onUnplayable}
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
              {showGpuOverlay && (
                <canvas
                  ref={gpuCanvasRef}
                  aria-label="GPU 精绘叠加帧（转场 / LUT）"
                  className="preview-media gpu-overlay"
                />
              )}
            </>
          )}

          {/* 精绘帧已包含字幕光栅化，叠加层显示时不再重复绘制 DOM 字幕 */}
          {!(effectiveUseGpu && gpuFrame) &&
            !showGpuOverlay &&
            textOverlays.map((item) => {
              const style = { ...mediaStyle(item), zIndex: 30, pointerEvents: "none" as const };
              const layer = textLayerFor(item);
              if (layer === "failed") {
                return (
                  <div key={item.id} className="preview-media" style={style}>
                    <div
                      className="preview-text-overlay"
                      style={captionCss(
                        usesCaptionStyle(timeline, item.trackId) ? captionStyleOf(timeline) : captionPreset("boxed"),
                        canvasDisplayWidth * (timeline.height / Math.max(1, timeline.width))
                      )}
                    >
                      {item.text ?? item.label ?? ""}
                    </div>
                  </div>
                );
              }
              if (!layer) return null;
              return (
                <div key={item.id} className="preview-media" style={style}>
                  <img
                    src={layer.dataUrl}
                    alt={item.text ?? item.label ?? ""}
                    draggable={false}
                    style={{
                      position: "absolute",
                      left: `${layer.left * 100}%`,
                      top: `${layer.top * 100}%`,
                      width: `${layer.width * 100}%`,
                      height: `${layer.height * 100}%`,
                      maxWidth: "none",
                    }}
                  />
                </div>
              );
            })}

          {/* 所见即拖：选中画面直接拖拽定位与四角缩放控制框 */}
          {selectedActiveVisual && !previewingDraft && (
            <div
              className="canvas-transform-box"
              style={{
                transform: `translate(${selectedLiveTransform?.x ?? 0}%, ${selectedLiveTransform?.y ?? 0}%) scale(${selectedLiveTransform?.scaleX ?? 1}, ${selectedLiveTransform?.scaleY ?? 1}) rotate(${selectedLiveTransform?.rotation ?? 0}deg)`,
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
                X:{(selectedLiveTransform?.x ?? 0).toFixed(0)}% Y:
                {(selectedLiveTransform?.y ?? 0).toFixed(0)}% ·{" "}
                {Math.round((selectedLiveTransform?.scaleX ?? 1) * 100)}%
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
        <div className="timecode-readout">
          <strong className="mono timecode-cur">{formatTimecode(playheadFrame, timeline.fps)}</strong>
          <span className="mono timecode-total">/ {formatTimecode(endFrame, timeline.fps)}</span>
        </div>

        <div className="transport-controls">
          <button className="btn-icon" onClick={() => onSeekFrame(0)} title="回到起点 (Home)" aria-label="回到起点">
            <IconSkipStart size={14} />
          </button>
          <button
            className="btn-icon"
            onClick={() => onSeekFrame(Math.max(0, playheadFrame - 1))}
            title="上一帧 (←)"
            aria-label="上一帧"
          >
            <IconStepBack size={15} />
          </button>
          <button
            className={`btn-play-main ${isPlaying ? "playing" : ""}`}
            onClick={() => {
              unlockVideoAndAudio();
              onTogglePlay();
            }}
            title="播放 / 暂停 (Space)"
            aria-label={isPlaying ? "暂停" : "播放"}
          >
            {isPlaying ? <IconPause size={14} /> : <IconPlay size={14} />}
          </button>
          <button
            className="btn-icon"
            onClick={() => onSeekFrame(playheadFrame + 1)}
            title="下一帧 (→)"
            aria-label="下一帧"
          >
            <IconStepForward size={15} />
          </button>
          {isPlaying && playbackSpeed !== 1 && (
            <span className="speed-pill mono">
              {playbackSpeed}×
            </span>
          )}
        </div>

        <div className="transport-right">
          <AudioMeter getLevels={getMeterLevels} active={isPlaying} />
          <div className="preview-volume-ctrl">
            <button
              className={`btn-icon ${masterMuted || masterVolume === 0 ? "danger-icon" : ""}`}
              onClick={() => {
                unlockVideoAndAudio();
                setMasterMuted((m) => !m);
              }}
              title={masterMuted ? "取消预览静音" : "静音预览"}
              aria-label={masterMuted ? "已静音" : "声音开启"}
            >
              {masterMuted || masterVolume === 0 ? <IconVolumeMute size={15} /> : <IconVolume size={15} />}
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
            {audioStatus.blocked && (
              <button
                type="button"
                className="btn-pill active"
                onClick={unlockVideoAndAudio}
                title="WebView 自动播放策略拦截了声音，点击立即解锁"
              >
                解锁声音
              </button>
            )}
            {audioStatus.lastError && (
              <span className="save-pill error" title={audioStatus.lastError}>
                音频异常
              </span>
            )}
          </div>
        </div>
      </div>
    </section>
  );
});
