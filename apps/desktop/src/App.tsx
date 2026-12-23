import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { useCallback, useEffect, useMemo, useRef, useState, useLayoutEffect } from "react";
import type { DraftProposal } from "./agent/planner";
import {
  DEFAULT_ASR_SETTINGS,
  desktopBridge,
  isTauriRuntime,
  type AsrSettings,
  type CaptionCue,
  type ExportProgress,
  type ExportSummary,
  type LocalAsrStatus,
  type McpConnectionInfo,
  type SystemDiagnostics,
} from "./bridge";
import { AgentPanel } from "./components/AgentPanel";
import {
  IconExport,
  IconHistory,
  IconKeyboard,
  IconMore,
  IconPlus,
  IconRedo,
  IconSettings,
  IconTrash,
  IconUndo,
} from "./components/Icons";
import { InspectorPanel } from "./components/InspectorPanel";
import { MediaPool } from "./components/MediaPool";
import { PreviewStage } from "./components/PreviewStage";
import {
  TimelinePanel,
  type AssetDropPreview,
  type DraggingAssetState,
} from "./components/TimelinePanel";
import { buildClipFromAsset, buildTextClip } from "./editor/commands";
import { captionStyleOf } from "./editor/captions";
import { ProjectSaver, SaveConflictError } from "./editor/projectSaver";
import { findNextAdjacent } from "./editor/transitions";
import { createPlayheadStore, WithPlayhead } from "./editor/playheadStore";
import { waveformBucketsFor, type WaveformData } from "./editor/timelineView";
import type { TranscriptEditPayload, TranscriptView } from "./editor/transcriptView";
import { playbackDiag } from "./editor/playbackDiag";
import { relativeTime, snapshotTitle } from "./editor/versions";
import { srcLength, srcOffset } from "./editor/speedCurve";
import { AsrModelDownloads } from "./components/AsrModelDownloads";
import { TrashModal } from "./components/TrashModal";
import { compoundPath, flattenTimeline, frameInAncestor, frameInsideCompound } from "./editor/compound";
import {
  BITRATE_OPTIONS,
  BUILTIN_PRESETS,
  FPS_OPTIONS,
  RESOLUTION_OPTIONS,
  describeSettings,
  exportDims,
  loadUserPresets,
  outputExtension,
  saveUserPresets,
  type ExportPreset,
  type ExportSettings,
} from "./editor/exportPresets";
import { VersionsModal } from "./components/VersionsModal";
import { assetUsage, removeAssetWarning } from "./editor/assetUsage";
import {
  durationMismatchSec,
  localAssetPath,
  offlineAssetsInUse,
  relinkPath,
  relinkTargets,
} from "./editor/relink";
import { TranscriptPanel } from "./components/TranscriptPanel";
import { CaptionListPanel } from "./components/CaptionListPanel";
import {
  assetSourcePath,
  editProxyMap,
  pendingProxyCount,
  type ProxyMode,
  type ProxyStatus,
} from "./editor/proxies";
import {
  createEditorHistory,
  historyReduce,
  MUTATING_ACTION_TYPES,
  type AnyAction,
  type AtomicAction,
  type HistoryControlAction,
} from "./editor/reducer";
import {
  findAdjacentEditPoint,
  JIANYING_SHORTCUTS,
  type EditorToolMode,
} from "./editor/shortcuts";
import {
  createLocalProjectDoc,
  formatTimecode,
  getActiveTimeline,
  getTimelineEndFrame,
  type MediaAsset,
  type ProjectDoc,
  type ProjectSummary,
  type TimelineItem,
} from "./editor/types";

type SaveStatus = "idle" | "saving" | "saved" | "error";

/** 用户发起的时间轴编辑（AI Agent 运行期间需拦截） */
function isUserEditAction(action: AnyAction | HistoryControlAction): boolean {
  return (
    action.type === "batch" ||
    action.type === "undo" ||
    action.type === "redo" ||
    MUTATING_ACTION_TYPES.has(action.type as AtomicAction["type"])
  );
}

/** 保存没成功时离开工程 / 退出的确认文字：冲突时修改已存进历史版本，不能说「会丢失」 */
function leaveWarning(err: unknown, verb: string): string {
  return err instanceof SaveConflictError
    ? `${err.message}。\n\n仍要${verb}吗？以后可以在这个工程的「历史版本」里恢复。`
    : `工程保存失败（${String(err)}），仍要${verb}吗？未保存的修改会丢失。`;
}

export function App() {
  const appRenderStart = performance.now();
  useLayoutEffect(() => {
    if (playbackDiag.enabled) playbackDiag.measure("App 渲染", performance.now() - appRenderStart);
  });
  const [history, setHistory] = useState(() => createEditorHistory(createLocalProjectDoc("正在加载…")));
  // 编辑状态以 ref 为准、每次操作立即更新：保存与后台任务读到的总是最新修改，不必等 React 重新渲染
  const historyRef = useRef(history);
  const rawDispatch = useCallback((action: AnyAction | HistoryControlAction) => {
    historyRef.current = historyReduce(historyRef.current, action);
    setHistory(historyRef.current);
  }, []);
  // 外部 AI Agent 执行期间时间轴只读：用户改动会与 Agent 的 MCP 写入产生版本冲突并被覆盖
  const agentRunningRef = useRef(false);
  const [agentRunning, setAgentRunning] = useState(false);
  const dispatch = useCallback((action: AnyAction | HistoryControlAction) => {
    if (agentRunningRef.current && isUserEditAction(action)) {
      setStatusMessage("AI 剪辑进行中，时间轴暂时只读（可在 AI 面板点 ■ 停止）");
      return;
    }
    rawDispatch(action);
  }, [rawDispatch]);
  const handleAgentRunningChange = useCallback((running: boolean) => {
    agentRunningRef.current = running;
    setAgentRunning(running);
  }, []);
  const [projects, setProjects] = useState<ProjectSummary[]>([]);
  const [ready, setReady] = useState(false);
  const [saveStatus, setSaveStatus] = useState<SaveStatus>("idle");
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [importing, setImporting] = useState(false);
  const playheadStore = useMemo(() => createPlayheadStore(0), []);
  /** 最新播放头帧（播放循环中每个 rAF 都更新，可能领先于已提交到 UI 的值） */
  const playheadFrameRef = useRef(0);
  const setPlayheadFrame = useCallback(
    (next: number | ((prev: number) => number)) => {
      const resolved = typeof next === "function" ? next(playheadStore.get()) : next;
      playheadFrameRef.current = resolved;
      playheadStore.set(resolved);
    },
    [playheadStore]
  );
  const getPlayheadFrame = useCallback(() => playheadFrameRef.current, []);
  /** 硬件视频音频主时钟回调（有活跃视频出声时让时间轴跟随 CoreAudio 时钟，避免墙钟抢跑强行 seek 导致声音卡顿） */
  const masterClockRef = useRef<(() => number | null) | null>(null);
  const [isPlaying, setIsPlaying] = useState(false);
  const [playbackSpeed, setPlaybackSpeed] = useState(1);
  const [toolMode, setToolMode] = useState<EditorToolMode>("select");
  const [snapEnabled, setSnapEnabled] = useState(true);
  const [zoomCommand, setZoomCommand] = useState<{
    seq: number;
    kind: "in" | "out" | "fit";
  } | null>(null);
  const [showShortcutsModal, setShowShortcutsModal] = useState(false);
  const [showVersions, setShowVersions] = useState(false);
  const [showProjectMenu, setShowProjectMenu] = useState(false);
  const [showTrash, setShowTrash] = useState(false);
  const [layoutSizes, setLayoutSizes] = useState(() => {
    try {
      const raw = localStorage.getItem("opencut.layoutSizes.v3");
      if (raw) {
        const parsed = JSON.parse(raw);
        return {
          agent: Math.min(540, Math.max(260, Number(parsed.agent) || 340)),
          media: Math.min(400, Math.max(180, Number(parsed.media) || 248)),
          right: Math.min(480, Math.max(240, Number(parsed.right) || 296)),
          timeline: Math.min(520, Math.max(200, Number(parsed.timeline) || 296)),
        };
      }
    } catch {
      // ignore
    }
    return { agent: 340, media: 248, right: 296, timeline: 296 };
  });
  useEffect(() => {
    try {
      localStorage.setItem("opencut.layoutSizes.v3", JSON.stringify(layoutSizes));
    } catch {
      // ignore
    }
  }, [layoutSizes]);
  useEffect(() => {
    if (!showProjectMenu) return;
    const onDown = (e: PointerEvent) => {
      if (!(e.target as HTMLElement)?.closest(".project-menu-wrap")) {
        setShowProjectMenu(false);
      }
    };
    window.addEventListener("pointerdown", onDown);
    return () => window.removeEventListener("pointerdown", onDown);
  }, [showProjectMenu]);

  const startLayoutResize = useCallback(
    (axis: "agent" | "media" | "right" | "timeline", e: React.PointerEvent) => {
      e.preventDefault();
      const startX = e.clientX;
      const startY = e.clientY;
      const init = layoutSizes;
      document.body.style.cursor = axis === "timeline" ? "ns-resize" : "ew-resize";
      const onMove = (ev: PointerEvent) => {
        if (axis === "agent") {
          setLayoutSizes((prev) => ({
            ...prev,
            agent: Math.min(540, Math.max(260, Math.round(init.agent + (ev.clientX - startX)))),
          }));
        } else if (axis === "media") {
          setLayoutSizes((prev) => ({
            ...prev,
            media: Math.min(400, Math.max(180, Math.round(init.media + (ev.clientX - startX)))),
          }));
        } else if (axis === "right") {
          setLayoutSizes((prev) => ({
            ...prev,
            right: Math.min(480, Math.max(240, Math.round(init.right - (ev.clientX - startX)))),
          }));
        } else {
          setLayoutSizes((prev) => ({
            ...prev,
            timeline: Math.min(520, Math.max(200, Math.round(init.timeline - (ev.clientY - startY)))),
          }));
        }
      };
      const onUp = () => {
        document.body.style.cursor = "";
        window.removeEventListener("pointermove", onMove);
        window.removeEventListener("pointerup", onUp);
      };
      window.addEventListener("pointermove", onMove);
      window.addEventListener("pointerup", onUp);
    },
    [layoutSizes]
  );
  const [showSettingsModal, setShowSettingsModal] = useState(false);
  const [settingsTab, setSettingsTab] = useState<"asr" | "mcp" | "system">("asr");
  const [diag, setDiag] = useState<SystemDiagnostics | null>(null);
  const [asrStatus, setAsrStatus] = useState<LocalAsrStatus | null>(null);
  const [asrSettings, setAsrSettings] = useState<AsrSettings>(DEFAULT_ASR_SETTINGS);
  const [asrDraft, setAsrDraft] = useState<AsrSettings>(DEFAULT_ASR_SETTINGS);
  const [showAsrApiKey, setShowAsrApiKey] = useState(false);
  const [savingAsr, setSavingAsr] = useState(false);
  const [mcpInfo, setMcpInfo] = useState<McpConnectionInfo | null>(null);
  const [showExportModal, setShowExportModal] = useState(false);
  // 导出设置：上次用的设置记在本机；预设 = 内置 + 我的预设
  const [exportSettings, setExportSettings] = useState<ExportSettings>(() => {
    try {
      const raw = localStorage.getItem("opencut.exportSettings");
      return raw ? { ...BUILTIN_PRESETS[0].settings, ...(JSON.parse(raw) as Partial<ExportSettings>) } : BUILTIN_PRESETS[0].settings;
    } catch {
      return BUILTIN_PRESETS[0].settings;
    }
  });
  const [userExportPresets, setUserExportPresets] = useState<ExportPreset[]>(() => loadUserPresets());
  useEffect(() => {
    localStorage.setItem("opencut.exportSettings", JSON.stringify(exportSettings));
  }, [exportSettings]);
  const [exporting, setExporting] = useState(false);
  const [exportProgress, setExportProgress] = useState<ExportProgress | null>(null);
  // 剪辑代理：源文件路径 → 状态；开关存本机偏好
  const [proxyStatuses, setProxyStatuses] = useState<Record<string, ProxyStatus>>({});
  const [useEditProxies, setUseEditProxies] = useState(
    () => localStorage.getItem("opencut.useEditProxies") !== "0"
  );
  const requestedProxyPathsRef = useRef<Set<string>>(new Set());
  // 代理自动生成规则：auto 只为拖动不流畅的素材生成；all 为所有视频生成；manual 只在素材池手动生成
  const [proxyMode, setProxyMode] = useState<ProxyMode>(() => {
    const v = localStorage.getItem("opencut.proxyMode");
    return v === "all" || v === "manual" ? v : "auto";
  });
  // 离线素材（文件被移动 / 改名 / 删除）
  const [offlineAssetIds, setOfflineAssetIds] = useState<Set<string>>(new Set());
  const [exportSummary, setExportSummary] = useState<ExportSummary | null>(null);
  const [rightTab, setRightTab] = useState<"inspector" | "transcript" | "captions">("inspector");
  const [pendingProposal, setPendingProposal] = useState<DraftProposal | null>(null);
  const pendingProposalRef = useRef<DraftProposal | null>(null);
  pendingProposalRef.current = pendingProposal;
  const [previewingDraft, setPreviewingDraft] = useState(false);
  const [transcribingAssetId, setTranscribingAssetId] = useState<string | null>(null);
  const [waveforms, setWaveforms] = useState<Record<string, WaveformData>>({});
  const [clipboardItems, setClipboardItems] = useState<TimelineItem[]>([]);
  const [draggingAsset, setDraggingAsset] = useState<DraggingAssetState | null>(null);
  const assetDropPreviewRef = useRef<AssetDropPreview | null>(null);
  const floatingDragRef = useRef<HTMLDivElement | null>(null);

  const doc = history.present;
  const previewDoc = previewingDraft && pendingProposal ? pendingProposal.resultDoc : doc;
  const timeline = useMemo(() => getActiveTimeline(doc), [doc]);
  const compoundCrumbs = useMemo(() => (timeline.isCompound ? compoundPath(doc, timeline.id) : undefined), [doc, timeline]);
  // 预览用展开后的时间轴：复合片段展开成虚拟片段，预跑播放 / 混音机制直接复用
  const previewTimeline = useMemo(() => flattenTimeline(previewDoc, getActiveTimeline(previewDoc)), [previewDoc]);
  const selectedItem = useMemo(
    () => timeline.items.find((i) => i.id === timeline.selectedId) ?? null,
    [timeline]
  );
  // 选中片段与同轨下一片段之间的转场（属性面板用）
  const selectedTransition = useMemo(() => {
    if (!selectedItem) return null;
    const t = (timeline.transitions ?? []).find((x) => x.outgoingItemId === selectedItem.id && x.enabled);
    return t ? { type: t.type, durationInFrames: t.durationInFrames } : null;
  }, [selectedItem, timeline]);
  const selectedCanTransition = useMemo(
    () => Boolean(selectedItem && findNextAdjacent(timeline, selectedItem)),
    [selectedItem, timeline]
  );

  const requestedWaveformsRef = useRef<Set<string>>(new Set());

  // 后台异步为音视频资产生成并缓存 FFmpeg 波形 Peaks
  useEffect(() => {
    if (!isTauriRuntime()) return;
    for (const asset of doc.assets) {
      if (asset.kind !== "audio" && asset.kind !== "video") continue;
      const path = asset.originalFilePath || asset.src;
      // 按「素材 + 路径」记录：重新链接到新文件后会重新生成波形
      const waveKey = `${asset.id}|${path}`;
      if (!path || requestedWaveformsRef.current.has(waveKey)) continue;
      requestedWaveformsRef.current.add(waveKey);
      desktopBridge
        .getAssetWaveform(path, waveformBucketsFor(asset.durationSec))
        .then((peaks) => {
          if (peaks.length > 0 && asset.durationSec && asset.durationSec > 0) {
            const data: WaveformData = { peaks, durationSec: asset.durationSec };
            setWaveforms((prev) => ({ ...prev, [asset.id]: data }));
          }
        })
        .catch(() => {});
    }
  }, [doc.assets]);

  const refreshProjectList = useCallback(async () => {
    const t0 = performance.now();
    const list = await desktopBridge.listProjects();
    playbackDiag.measure("刷新工程列表", performance.now() - t0);
    setProjects(list);
  }, []);

  // 所有写入都经过保存器串行执行（带 revision CAS）；冲突时本地未保存的修改先存成历史版本再载入磁盘版本
  const saver = useMemo(
    () =>
      new ProjectSaver({
        getDoc: () => historyRef.current.present,
        save: async (target, expectedRevision) => {
          const saveStart = performance.now();
          const saved = await desktopBridge.saveProject(target, expectedRevision);
          playbackDiag.measure("自动保存", performance.now() - saveStart);
          return saved;
        },
        load: (id) => desktopBridge.loadProject(id),
        keepCopy: (target) => desktopBridge.keepLocalCopy(target),
        onSaved: ({ revision, updatedAt }) => {
          rawDispatch({ type: "doc.syncRevision", revision, updatedAt });
          void refreshProjectList().catch(() => {});
        },
        onExternal: (latest, keptLocal) => {
          rawDispatch({ type: "doc.applyExternal", doc: latest });
          setStatusMessage(
            keptLocal
              ? "工程被别处修改，已载入最新版本；你未保存的修改已存进「历史版本」，也可按 ⌘Z 找回"
              : `已同步 AI 剪辑改动（r${latest.revision}，按 ⌘Z 可一键撤回）`
          );
        },
        onStatus: (status, message) => {
          setSaveStatus(status);
          if (message) setStatusMessage(`保存失败: ${message}`);
        },
      }),
    [rawDispatch, refreshProjectList]
  );

  // 发送给 AI、调用工程级工具、离开工程前：确认最新修改已写入 SQLite（冲突或失败时抛错）
  const flushSaveNow = useCallback(async (): Promise<ProjectDoc> => {
    await saver.flush();
    return historyRef.current.present;
  }, [saver]);

  // 500ms 防抖自动保存
  useEffect(() => {
    if (!ready) return;
    if (!saver.isDirty()) {
      setSaveStatus("saved"); // 撤回到已保存的内容时不会再触发写入
      return;
    }
    setSaveStatus("saving");
    const timer = window.setTimeout(() => {
      saver.flush().catch(() => {});
    }, 500);
    return () => window.clearTimeout(timer);
  }, [doc, ready, saver]);

  // 启动加载最近工程（或创建首支默认工程）
  useEffect(() => {
    let cancelled = false;
    async function bootstrap() {
      try {
        const [list, lastId] = await Promise.all([
          desktopBridge.listProjects(),
          desktopBridge.getLastProjectId(),
        ]);
        let initial = lastId ? await desktopBridge.loadProject(lastId) : null;
        if (!initial && list.length > 0) {
          initial = await desktopBridge.loadProject(list[0].id);
        }
        if (!initial) {
          initial = await desktopBridge.createProject("我的第一个剪辑工程");
        }
        if (cancelled) return;
        dispatch({ type: "doc.load", doc: initial });
        saver.open(initial);
        setReady(true);
        desktopBridge
          .getAsrSettings()
          .then((s) => {
            if (!cancelled) {
              setAsrSettings(s);
              setAsrDraft(s);
            }
          })
          .catch(() => {});
        await refreshProjectList();
      } catch (err) {
        if (!cancelled) {
          setStatusMessage(`初始化工程失败: ${String(err)}`);
          setReady(true);
        }
      }
    }
    bootstrap();
    return () => {
      cancelled = true;
    };
  }, [refreshProjectList]);

  // 关闭窗口 / ⌘Q：后端先通知这里把未保存的修改写入，再真正退出
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let unlisten: (() => void) | null = null;
    listen("app-exit-requested", async () => {
      await desktopBridge.ackExit().catch(() => {});
      try {
        // 保存最多等 10 秒，避免磁盘异常时无法退出
        await Promise.race([
          flushSaveNow(),
          new Promise((_, reject) => window.setTimeout(() => reject(new Error("保存超时")), 10_000)),
        ]);
      } catch (err) {
        if (!window.confirm(leaveWarning(err, "退出"))) {
          await desktopBridge.cancelExit().catch(() => {});
          return;
        }
      }
      await desktopBridge.exitApp();
    })
      .then((fn) => {
        unlisten = fn;
      })
      .catch(() => {});
    return () => unlisten?.();
  }, []);

  // 监听 Tauri 2 原生系统文件拖放（零拷贝注册）
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let unlisten: (() => void) | null = null;
    getCurrentWebview()
      .onDragDropEvent(async (event) => {
        if (event.payload.type !== "drop") return;
        const paths = event.payload.paths;
        if (!paths || paths.length === 0) return;
        setImporting(true);
        try {
          const imported = await desktopBridge.importLocalMediaPaths(paths);
          if (imported.length > 0) {
            dispatch({ type: "asset.add", assets: imported });
            setStatusMessage(`已零拷贝导入 ${imported.length} 个本地素材`);
          }
        } catch (err) {
          setStatusMessage(`拖拽导入失败: ${String(err)}`);
        } finally {
          setImporting(false);
        }
      })
      .then((fn) => {
        unlisten = fn;
      })
      .catch(() => {});
    return () => {
      unlisten?.();
    };
  }, []);

  // 监听外部 MCP Server 修改工程后的实时广播事件，自动同步桌面端时间轴
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let unlisten: (() => void) | null = null;
    listen<string>("project-updated", async (event) => {
      const changedId = event.payload;
      await refreshProjectList();
      await saver.externalChange(changedId).catch(() => {});
    })
      .then((fn) => {
        unlisten = fn;
      })
      .catch(() => {});
    return () => {
      unlisten?.();
    };
  }, [refreshProjectList, saver]);

  // AI 草稿会话变化：把草稿作为待审阅提案展示（预览 / 应用 / 放弃）
  const refreshDraftProposal = useCallback(async (projectId: string) => {
    const view = await desktopBridge.getEditSession(projectId).catch(() => null);
    if (view && view.summary.changed) {
      setPendingProposal({
        id: `mcp-draft-${view.baseRevision}`,
        title: "AI 草稿修改",
        summary: view.summary.steps.join("；"),
        steps: view.summary.steps,
        actions: [],
        baseRevision: view.baseRevision,
        resultDoc: view.doc,
        engine: "mcp-draft",
      });
    } else if (pendingProposalRef.current?.engine === "mcp-draft") {
      // 草稿已被应用 / 放弃：撤下审阅卡片与草稿预览（不影响本地规划器的提案）
      setPendingProposal(null);
      setPreviewingDraft(false);
    }
  }, []);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    void refreshDraftProposal(doc.id);
    let unlisten: (() => void) | null = null;
    listen<string>("project-draft-updated", (event) => {
      if (event.payload === doc.id) void refreshDraftProposal(doc.id);
    })
      .then((fn) => {
        unlisten = fn;
      })
      .catch(() => {});
    return () => unlisten?.();
  }, [doc.id, refreshDraftProposal]);

  // 素材离线检测：素材变化与窗口重新获得焦点时检查文件是否还在
  const refreshOfflineAssets = useCallback(async (): Promise<Set<string>> => {
    const locals = doc.assets
      .map((a) => ({ id: a.id, path: localAssetPath(a) }))
      .filter((x): x is { id: string; path: string } => Boolean(x.path));
    let exists: boolean[];
    try {
      exists = await desktopBridge.checkMediaPaths(locals.map((x) => x.path));
    } catch {
      return new Set();
    }
    const next = new Set(locals.filter((_, i) => !exists[i]).map((x) => x.id));
    // 旧工程素材没有指纹：在线时后台补算，以后文件被改名也能找回
    const missingFp = locals.filter(
      (x, i) => exists[i] && !doc.assets.find((a) => a.id === x.id)?.sourceContentHash
    );
    if (missingFp.length > 0) {
      desktopBridge
        .fingerprintFiles(missingFp.map((x) => x.path))
        .then((fps) => {
          const fingerprints: Record<string, string> = {};
          missingFp.forEach((x, i) => {
            if (fps[i]) fingerprints[x.id] = fps[i] as string;
          });
          if (Object.keys(fingerprints).length > 0) dispatch({ type: "asset.setFingerprints", fingerprints });
        })
        .catch(() => {});
    }
    setOfflineAssetIds((prev) =>
      prev.size === next.size && Array.from(next).every((id) => prev.has(id)) ? prev : next
    );
    return next;
  }, [doc.assets]);

  useEffect(() => {
    void refreshOfflineAssets();
    const onFocus = () => void refreshOfflineAssets();
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, [refreshOfflineAssets]);

  // 校正素材宽高：旧版本把带旋转信息的竖屏视频 / 照片记成了横屏。每个文件每次启动只读一次；
  // 撤销会带回旧尺寸，所以素材列表变化时用已读到的结果再核对一遍
  const mediaSizesRef = useRef(new Map<string, [number, number] | null>());
  useEffect(() => {
    let cancelled = false;
    const visuals = doc.assets
      .filter((a) => a.kind === "video" || a.kind === "image")
      .map((a) => ({ id: a.id, path: localAssetPath(a) }))
      .filter((x): x is { id: string; path: string } => Boolean(x.path));
    const known = mediaSizesRef.current;
    const unread = [...new Set(visuals.map((x) => x.path).filter((p) => !known.has(p)))];
    void (async () => {
      try {
        const sizes = await desktopBridge.probeMediaSizes(unread);
        // 读不到的（离线）不记录，重新链接或文件恢复后再读
        unread.forEach((p, i) => sizes[i] && known.set(p, sizes[i]));
      } catch {
        return;
      }
      if (cancelled) return;
      const next: Record<string, [number, number]> = {};
      for (const { id, path } of visuals) {
        const size = known.get(path);
        if (size) next[id] = size;
      }
      dispatch({ type: "asset.setSizes", sizes: next });
    })();
    return () => {
      cancelled = true;
    };
  }, [doc.assets, dispatch]);

  const handleRemoveAsset = useCallback(
    (assetId: string) => {
      const current = historyRef.current.present;
      const asset = current.assets.find((a) => a.id === assetId);
      if (!asset) return;
      if (agentRunningRef.current) {
        setStatusMessage("AI 剪辑进行中，时间轴暂时只读（可在 AI 面板点 ■ 停止）");
        return;
      }
      const usage = assetUsage(current, assetId);
      if (usage.locked > 0) {
        setStatusMessage(`「${asset.name}」有 ${usage.locked} 个片段在锁定的轨道上，请先解锁轨道再移除`);
        return;
      }
      const warning = removeAssetWarning(asset.name, usage);
      if (warning && !window.confirm(warning)) return;
      dispatch({ type: "asset.remove", assetId, withClips: true });
      setStatusMessage(
        usage.clips > 0 ? `已移除「${asset.name}」和 ${usage.clips} 个片段（⌘Z 可撤回）` : `已移除「${asset.name}」（⌘Z 可撤回）`
      );
    },
    [dispatch]
  );

  const handleRelinkAsset = useCallback(
    async (asset: MediaAsset) => {
      try {
        const path = await desktopBridge.pickRelinkFile(asset.name);
        if (!path) return;
        const probed = await desktopBridge.probeRelinkFile(path);
        const diff = durationMismatchSec(asset, probed);
        if (
          diff > 0.5 &&
          !window.confirm(
            `新文件时长与原素材相差 ${diff.toFixed(1)} 秒，可能不是同一个文件，时间轴上的片段会错位。仍要链接吗？`
          )
        ) {
          return;
        }
        dispatch({ type: "asset.relink", relinks: [{ assetId: asset.id, path: relinkPath(path, probed), probed }] });
        setStatusMessage(`已重新链接「${asset.name}」（⌘Z 可撤回）`);
      } catch (err) {
        setStatusMessage(`重新链接失败: ${String(err)}`);
      }
    },
    [dispatch]
  );

  const handleRelinkFromFolder = useCallback(async () => {
    try {
      const offline = await refreshOfflineAssets();
      if (offline.size === 0) return;
      const folder = await desktopBridge.pickFolder("选择包含离线素材的文件夹（会递归查找子文件夹）");
      if (!folder) return;
      setStatusMessage("正在查找离线素材…");
      const report = await desktopBridge.findRelinkCandidates(folder, relinkTargets(doc.assets, offline));
      const relinks = await Promise.all(
        report.matches.map(async (m) => ({
          assetId: m.assetId,
          path: m.path,
          probed: await desktopBridge.probeRelinkFile(m.path).catch(() => undefined),
        }))
      );
      if (relinks.length > 0) dispatch({ type: "asset.relink", relinks });
      const left = offline.size - relinks.length;
      setStatusMessage(
        `扫描 ${report.scannedFiles} 个文件，重新链接 ${relinks.length} 个素材` +
          (left > 0 ? `，仍有 ${left} 个找不到（可单独点「重新链接」）` : "") +
          (report.truncated ? "；文件夹过大只扫描了一部分" : "")
      );
    } catch (err) {
      setStatusMessage(`查找离线素材失败: ${String(err)}`);
    }
  }, [dispatch, doc.assets, refreshOfflineAssets]);

  // 剪辑代理：开关同步到后端（Rust wgpu 预览同样改用代理）
  useEffect(() => {
    localStorage.setItem("opencut.useEditProxies", useEditProxies ? "1" : "0");
    desktopBridge.setPreviewUseProxies(useEditProxies).catch(() => {});
  }, [useEditProxies]);

  // 剪辑代理进度推送
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let unlisten: (() => void) | null = null;
    listen<{ sourcePath: string; status: ProxyStatus }>("proxy-status", (event) => {
      const { sourcePath, status } = event.payload;
      setProxyStatuses((prev) => ({ ...prev, [sourcePath]: status }));
    })
      .then((fn) => {
        unlisten = fn;
      })
      .catch(() => {});
    return () => {
      unlisten?.();
    };
  }, []);

  /** 合并请求返回的状态：不让较早的「排队中」覆盖事件已推送的「已就绪 / 失败」 */
  const mergeProxyStatuses = useCallback((res: Record<string, ProxyStatus>) => {
    setProxyStatuses((prev) => {
      const next = { ...prev };
      for (const [path, status] of Object.entries(res)) {
        const cur = prev[path];
        if (!cur || cur.state === "none" || status.state === "ready" || status.state === "notNeeded") {
          next[path] = status;
        }
      }
      return next;
    });
  }, []);

  useEffect(() => {
    localStorage.setItem("opencut.proxyMode", proxyMode);
    // 规则变了：重新评估所有素材
    requestedProxyPathsRef.current.clear();
  }, [proxyMode]);

  // 开启代理时按规则自动排队生成：auto 只为拖动不流畅的视频（4K / HEVC / ProRes / 高帧率），all 为所有视频
  useEffect(() => {
    if (!isTauriRuntime() || !useEditProxies || proxyMode === "manual") return;
    const paths = doc.assets
      .filter((a) => a.kind === "video")
      .map(assetSourcePath)
      .filter((p) => p && !requestedProxyPathsRef.current.has(p));
    if (paths.length === 0) return;
    paths.forEach((p) => requestedProxyPathsRef.current.add(p));
    desktopBridge.requestEditProxies(paths, proxyMode === "all").then(mergeProxyStatuses).catch(() => {});
  }, [doc.assets, mergeProxyStatuses, proxyMode, useEditProxies]);

  const previewEditProxies = useMemo(
    () => editProxyMap(previewDoc.assets, proxyStatuses, useEditProxies),
    [previewDoc.assets, proxyStatuses, useEditProxies]
  );

  // 监听导出进度事件
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let unlisten: (() => void) | null = null;
    listen<ExportProgress>("export-progress", (event) => {
      setExportProgress(event.payload);
    })
      .then((fn) => {
        unlisten = fn;
      })
      .catch(() => {});
    return () => {
      unlisten?.();
    };
  }, []);

  // 硬件音频主时钟优先 + 墙钟平滑续接（避免 JS 墙钟抢跑强拉 <video> 导致 CoreAudio 反复 seek/重采样卡音；
  // 附带 50ms 定时器兜底，防止 macOS WKWebView 后台/非激活窗口暂停 requestAnimationFrame）
  useEffect(() => {
    if (!isPlaying) return;
    let rafId = 0;
    let stopped = false;
    let anchorWallMs = performance.now();
    let anchorFrame = playheadFrameRef.current;
    let lastUiCommitMs = anchorWallMs;
    let lastCommittedFrame = anchorFrame;
    const fps = Math.max(1, timeline.fps);
    const endFrame = Math.max(fps * 5, getTimelineEndFrame(timeline));
    // 收集全部视觉/音频片段起止切点，跨切点时绕过 40ms UI 节流实现 0ms 零延迟翻槽
    const cutBounds: number[] = Array.from(
      new Set(
        timeline.items
          .filter((i) => !i.disabled && (i.kind === "video" || i.kind === "audio"))
          .flatMap((i) => [i.startFrame, i.startFrame + i.durationInFrames])
      )
    ).sort((a, b) => a - b);

    const crossedCut = (prevF: number, curF: number): boolean => {
      if (curF === prevF) return false;
      const lo = Math.min(prevF, curF);
      const hi = Math.max(prevF, curF);
      for (let i = 0; i < cutBounds.length; i += 1) {
        const b = cutBounds[i];
        if (b > lo && b <= hi) return true;
        if (b > hi) break;
      }
      return false;
    };

    const advanceClock = (now: number) => {
      if (stopped) return;
      let exactFrame: number;
      const masterFrame = playbackSpeed > 0 ? masterClockRef.current?.() ?? null : null;
      if (masterFrame !== null && Number.isFinite(masterFrame)) {
        exactFrame = masterFrame;
        anchorWallMs = now;
        anchorFrame = masterFrame;
      } else {
        const elapsedSec = (now - anchorWallMs) / 1000;
        exactFrame = anchorFrame + elapsedSec * fps * playbackSpeed;
      }
      if (playbackSpeed < 0 && exactFrame <= 0) {
        stopped = true;
        playheadFrameRef.current = 0;
        setPlayheadFrame(0);
        setIsPlaying(false);
        setPlaybackSpeed(1);
        return;
      }
      if (playbackSpeed > 0 && exactFrame >= endFrame) {
        stopped = true;
        playheadFrameRef.current = endFrame;
        setPlayheadFrame(endFrame);
        setIsPlaying(false);
        setPlaybackSpeed(1);
        return;
      }
      const nextFrame = Math.max(0, Math.floor(exactFrame));
      playheadFrameRef.current = nextFrame;
      // 跨切点时 0ms 立即提交（绝不拖延到下一个 40ms 周期），其余时刻 25fps 节流以减轻重渲染负载
      const hitCut = crossedCut(lastCommittedFrame, nextFrame);
      if (nextFrame !== lastCommittedFrame && (hitCut || now - lastUiCommitMs >= 40)) {
        lastUiCommitMs = now;
        lastCommittedFrame = nextFrame;
        setPlayheadFrame(nextFrame);
      }
    };

    const tick = (now: number) => {
      const t0 = performance.now();
      advanceClock(now);
      if (playbackDiag.enabled) playbackDiag.measure("播放头推进", performance.now() - t0);
      playbackDiag.raf(now, playheadFrameRef.current);
      if (!stopped) {
        rafId = requestAnimationFrame(tick);
      }
    };
    rafId = requestAnimationFrame(tick);
    const fallbackTimer = window.setInterval(() => {
      advanceClock(performance.now());
    }, 50);
    return () => {
      stopped = true;
      cancelAnimationFrame(rafId);
      window.clearInterval(fallbackTimer);
    };
  }, [isPlaying, playbackSpeed, timeline]);

  // 播放诊断：开始播放时开始统计，停止时写报告（diagnostics/playback-latest.json）
  const diagContextRef = useRef<() => unknown>(() => null);
  diagContextRef.current = () => ({
    projectName: doc.name,
    timeline: {
      fps: timeline.fps,
      size: `${timeline.width}x${timeline.height}`,
      items: timeline.items.length,
      videoItems: timeline.items.filter((i) => i.kind === "video").length,
      transitions: (timeline.transitions ?? []).length,
      lutItems: timeline.items.filter((i) => i.filters.lutPath).length,
      keyframedItems: timeline.items.filter((i) => i.transform.keyframes?.length).length,
      captions: timeline.items.filter((i) => i.kind === "text").length,
    },
    assets: doc.assets.map((a) => ({
      name: a.name,
      kind: a.kind,
      size: a.width && a.height ? `${a.width}x${a.height}` : null,
      fps: a.fps,
      durationSec: a.durationSec,
      proxy: proxyStatuses[a.originalFilePath || a.src]?.state ?? "unknown",
    })),
    useEditProxies,
    devicePixelRatio: window.devicePixelRatio,
    userAgent: navigator.userAgent,
  });
  useEffect(() => {
    if (!playbackDiag.enabled) return;
    if (isPlaying) {
      playbackDiag.begin();
      return;
    }
    const report = playbackDiag.end();
    if (report && report.seconds.length > 0) {
      void desktopBridge
        .writePlaybackDiag({ ...report, context: diagContextRef.current(), writtenAt: new Date().toISOString() })
        .then((path) => path && setStatusMessage(`播放诊断报告已写入 ${path}`))
        .catch(() => {});
    }
  }, [isPlaying]);

  // 自动复现：OPENCUT_PLAYBACK_DIAG=秒数 启动时，打开工程后从指定帧自动播放并写诊断报告
  const diagAutoRanRef = useRef(false);
  useEffect(() => {
    if (!ready || diagAutoRanRef.current) return;
    diagAutoRanRef.current = true;
    void desktopBridge.playbackDiagConfig().then((cfg) => {
      if (!cfg) return;
      playbackDiag.enabled = true;
      setStatusMessage(`播放诊断：${cfg.seconds}s 后自动停止并写报告`);
      window.setTimeout(() => {
        setPlayheadFrame(cfg.startFrame);
        setPlaybackSpeed(1);
        setIsPlaying(true);
        window.setTimeout(() => {
          setIsPlaying(false);
          if (cfg.exitAfter) window.setTimeout(() => void desktopBridge.exitApp(), 2500);
        }, cfg.seconds * 1000);
      }, 4000);
    });
  }, [ready, setPlayheadFrame]);

  // 手动开关播放诊断：⇧⌘D（之后每次停止播放都会写报告）
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key.toLowerCase() === "d" && e.shiftKey && (e.metaKey || e.ctrlKey)) {
        e.preventDefault();
        playbackDiag.enabled = !playbackDiag.enabled;
        setStatusMessage(playbackDiag.enabled ? "播放诊断已开启：播放一段后暂停即写报告" : "播放诊断已关闭");
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  // 全局素材卡片指针拖拽：直接操纵浮窗 GPU transform，拖动全程 App 0 次重渲染
  useEffect(() => {
    if (!draggingAsset) return;
    const onMove = (ev: PointerEvent) => {
      if (floatingDragRef.current) {
        floatingDragRef.current.style.transform = `translate3d(${ev.clientX + 12}px, ${ev.clientY + 12}px, 0)`;
      }
    };
    const onUp = () => {
      const preview = assetDropPreviewRef.current;
      const currentDoc = historyRef.current.present;
      if (preview && preview.compatible) {
        const currentTl = getActiveTimeline(currentDoc);
        const snapAssetFps =
          currentTl.items.length === 0 && draggingAsset.asset.kind === "video" && draggingAsset.asset.fps
            ? [24, 25, 30, 50, 60].reduce((best, cand) =>
                Math.abs(cand - (draggingAsset.asset.fps ?? 30)) <
                Math.abs(best - (draggingAsset.asset.fps ?? 30))
                  ? cand
                  : best
              )
            : null;
        if (snapAssetFps && snapAssetFps !== currentTl.fps) {
          dispatch({ type: "tl.setFps", fps: snapAssetFps });
        }
        const effectiveDoc =
          snapAssetFps && snapAssetFps !== currentTl.fps
            ? {
                ...currentDoc,
                timelines: currentDoc.timelines.map((t) =>
                  t.id === currentTl.id ? { ...t, fps: snapAssetFps } : t
                ),
              }
            : currentDoc;

        if (preview.newTrackKind) {
          const clip = buildClipFromAsset(effectiveDoc, draggingAsset.asset, {
            startFrame: preview.startFrame,
          });
          dispatch({
            type: "item.addToNewTrack",
            kind: preview.newTrackKind,
            item: clip,
          });
          setStatusMessage(
            `已新建 ${preview.newTrackKind.toUpperCase()} 轨并放入「${draggingAsset.asset.name}」`
          );
        } else if (preview.trackId) {
          const clip = buildClipFromAsset(effectiveDoc, draggingAsset.asset, {
            trackId: preview.trackId,
            startFrame: preview.startFrame,
          });
          dispatch({ type: "item.add", item: clip });
        }
      }
      assetDropPreviewRef.current = null;
      setDraggingAsset(null);
    };
    window.addEventListener("pointermove", onMove, { passive: true });
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onUp);
    return () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onUp);
    };
  }, [draggingAsset]);

  const handleAssetDropPreviewChange = useCallback((p: AssetDropPreview | null) => {
    assetDropPreviewRef.current = p;
  }, []);

  const handleImportClick = useCallback(async () => {
    setImporting(true);
    try {
      const imported = await desktopBridge.pickAndImportLocalMedia();
      if (imported.length > 0) {
        dispatch({ type: "asset.add", assets: imported });
        setStatusMessage(`已零拷贝导入 ${imported.length} 个本地素材`);
      }
    } catch (err) {
      setStatusMessage(String(err));
    } finally {
      setImporting(false);
    }
  }, []);

  const handleTrimLeftToPlayhead = useCallback(() => {
    // 剪映 Q 左裁后，若目标片段波纹左移，播放头同步归位到该片段起始帧
    const curFrame = playheadFrameRef.current;
    const selectedSet = new Set(timeline.selectedIds);
    const orderIdx = new Map(timeline.trackOrder.map((id, idx) => [id, idx]));
    const target = timeline.items
      .filter(
        (i) =>
          !timeline.tracks[i.trackId]?.locked &&
          curFrame > i.startFrame &&
          curFrame < i.startFrame + i.durationInFrames &&
          (selectedSet.size === 0 || selectedSet.has(i.id))
      )
      .sort((a, b) => (orderIdx.get(a.trackId) ?? 999) - (orderIdx.get(b.trackId) ?? 999))[0];
    if (!target) return;
    dispatch({ type: "item.trimToPlayheadLeft", frame: curFrame, ripple: true });
    setPlayheadFrame(target.startFrame);
  }, [timeline]);

  const handleCutSelected = useCallback(() => {
    if (timeline.selectedIds.length === 0) return;
    const set = new Set(timeline.selectedIds);
    const picked = timeline.items.filter((i) => set.has(i.id));
    setClipboardItems(picked);
    dispatch({ type: "item.remove", itemIds: timeline.selectedIds });
    setStatusMessage(`已剪切 ${picked.length} 个片段`);
  }, [timeline.items, timeline.selectedIds]);

  const loadSettingsTabData = useCallback(
    async (tab: "asr" | "mcp" | "system") => {
      try {
        if (tab === "asr") {
          const [settings, status] = await Promise.all([
            desktopBridge.getAsrSettings(),
            desktopBridge.getLocalAsrStatus(),
          ]);
          setAsrSettings(settings);
          setAsrDraft(settings);
          setAsrStatus(status);
        } else if (tab === "mcp") {
          const info = await desktopBridge.getMcpConnectionInfo();
          setMcpInfo(info);
        } else if (tab === "system") {
          const [d, a] = await Promise.all([
            diag ? Promise.resolve(diag) : desktopBridge.getSystemDiagnostics(),
            desktopBridge.getLocalAsrStatus(),
          ]);
          if (d) setDiag(d);
          setAsrStatus(a);
        }
      } catch (err) {
        setStatusMessage(`读取设置信息失败: ${String(err)}`);
      }
    },
    [diag]
  );

  const handleOpenSettingsModal = useCallback(
    (tab: "asr" | "mcp" | "system" = "asr") => {
      setSettingsTab(tab);
      setShowSettingsModal(true);
      void loadSettingsTabData(tab);
    },
    [loadSettingsTabData]
  );

  const handleSwitchSettingsTab = (tab: "asr" | "mcp" | "system") => {
    setSettingsTab(tab);
    void loadSettingsTabData(tab);
  };

  // 完整剪映专业版快捷键系统（Mac: ⌘ / Win: Ctrl）
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      // 弹窗（导出 / 设置 / 历史版本 / 回收站 / 快捷键）打开时，快捷键不作用于后面的时间轴
      if (document.querySelector(".modal-backdrop")) return;
      const target = e.target as HTMLElement | null;
      if (
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable)
      ) {
        return;
      }
      const mod = e.metaKey || e.ctrlKey;
      const key = e.key.toLowerCase();

      // 撤销 / 重做 (⌘Z / ⇧⌘Z)
      if (mod && key === "z") {
        e.preventDefault();
        dispatch({ type: e.shiftKey ? "redo" : "undo" });
      }
      // 打开设置中心 (⌘,)
      else if (mod && e.key === ",") {
        e.preventDefault();
        handleOpenSettingsModal("asr");
      }
      // 一键缩放适配整屏 (⇧Z)
      else if (!mod && e.shiftKey && key === "z") {
        e.preventDefault();
        setZoomCommand((prev) => ({ seq: (prev?.seq ?? 0) + 1, kind: "fit" }));
      }
      // 放大 / 缩小时间轴 (⌘+ / ⌘-)
      else if (mod && (e.key === "=" || e.key === "+")) {
        e.preventDefault();
        setZoomCommand((prev) => ({ seq: (prev?.seq ?? 0) + 1, kind: "in" }));
      } else if (mod && e.key === "-") {
        e.preventDefault();
        setZoomCommand((prev) => ({ seq: (prev?.seq ?? 0) + 1, kind: "out" }));
      }
      // 分割选中 (⌘B) / 批量全轨分割 (⇧⌘B)
      else if (mod && key === "b") {
        e.preventDefault();
        dispatch({
          type: "item.splitAtPlayhead",
          frame: playheadFrameRef.current,
          allTracks: e.shiftKey,
        });
      }
      // 选择工具 (A) / 剃刀工具 (B)
      else if (!mod && !e.shiftKey && key === "a") {
        e.preventDefault();
        setToolMode("select");
      } else if (!mod && !e.shiftKey && key === "b") {
        e.preventDefault();
        setToolMode("blade");
      }
      // 向左快裁 (Q) / 向右快裁 (W)
      else if (!mod && !e.shiftKey && key === "q") {
        e.preventDefault();
        handleTrimLeftToPlayhead();
      } else if (!mod && !e.shiftKey && key === "w") {
        e.preventDefault();
        dispatch({
          type: "item.trimToPlayheadRight",
          frame: playheadFrameRef.current,
          ripple: true,
        });
      }
      // 启用 / 停用片段 (V)
      else if (!mod && !e.shiftKey && key === "v") {
        if (timeline.selectedIds.length > 0) {
          e.preventDefault();
          dispatch({ type: "item.toggleDisabled", itemIds: timeline.selectedIds });
        }
      }
      // 磁性吸附开关 (N)
      else if (!mod && !e.shiftKey && key === "n") {
        e.preventDefault();
        setSnapEnabled((prev) => {
          setStatusMessage(`磁性吸附：${!prev ? "已开启" : "已关闭"}`);
          return !prev;
        });
      }
      // 添加标记 (M)
      else if (!mod && !e.shiftKey && key === "m") {
        e.preventDefault();
        const curFrame = playheadFrameRef.current;
        dispatch({ type: "marker.add", fromFrame: curFrame });
        setStatusMessage(`已在第 ${curFrame} 帧添加时间轴标记`);
      }
      // 复制 / 剪切 / 粘贴 / 全选 / 快速副本 (⌘C / ⌘X / ⌘V / ⌘A / ⌘D)
      else if (mod && key === "c") {
        if (timeline.selectedIds.length > 0) {
          e.preventDefault();
          const set = new Set(timeline.selectedIds);
          const picked = timeline.items.filter((i) => set.has(i.id));
          setClipboardItems(picked);
          setStatusMessage(`已复制 ${picked.length} 个片段`);
        }
      } else if (mod && key === "x") {
        e.preventDefault();
        handleCutSelected();
      } else if (mod && key === "v") {
        if (clipboardItems.length > 0) {
          e.preventDefault();
          dispatch({
            type: "item.paste",
            items: clipboardItems,
            atFrame: playheadFrameRef.current,
          });
        }
      } else if (mod && key === "a") {
        e.preventDefault();
        dispatch({ type: "selectAll" });
      } else if (mod && !e.shiftKey && key === "d") {
        if (timeline.selectedId) {
          e.preventDefault();
          dispatch({ type: "item.duplicate", itemId: timeline.selectedId });
        }
      }
      // 导入媒体 (⌘I) / 导出 MP4 (⌘E)
      else if (mod && key === "i") {
        e.preventDefault();
        handleImportClick();
      } else if (mod && key === "e") {
        e.preventDefault();
        setExportSummary(null);
        setShowExportModal(true);
      }
      // 播放与变速导航 (Space / J / K / L)
      else if (e.code === "Space") {
        e.preventDefault();
        setPlaybackSpeed(1);
        setIsPlaying((p) => !p);
      } else if (!mod && !e.shiftKey && key === "j") {
        e.preventDefault();
        setIsPlaying(true);
        setPlaybackSpeed((s) => (s === -1 ? -2 : s === -2 ? -4 : -1));
      } else if (!mod && !e.shiftKey && key === "k") {
        e.preventDefault();
        setIsPlaying(false);
        setPlaybackSpeed(1);
      } else if (!mod && !e.shiftKey && key === "l") {
        e.preventDefault();
        setIsPlaying(true);
        setPlaybackSpeed((s) => (s === 1 ? 2 : s === 2 ? 4 : 1));
      }
      // 删除 / 波纹删除 (Delete / ⇧Delete)
      else if (e.key === "Delete" || e.key === "Backspace") {
        if (timeline.selectedIds.length > 0) {
          e.preventDefault();
          dispatch({
            type: e.shiftKey ? "item.rippleDelete" : "item.remove",
            itemIds: timeline.selectedIds,
          });
        }
      }
      // 逐帧 / 5 帧跳转 (← / → / ⇧← / ⇧→)
      else if (e.key === "ArrowLeft") {
        e.preventDefault();
        setIsPlaying(false);
        setPlaybackSpeed(1);
        const step = e.shiftKey ? 5 : 1;
        setPlayheadFrame((f) => Math.max(0, f - step));
      } else if (e.key === "ArrowRight") {
        e.preventDefault();
        setIsPlaying(false);
        setPlaybackSpeed(1);
        const step = e.shiftKey ? 5 : 1;
        setPlayheadFrame((f) => f + step);
      }
      // 跳上一个 / 下一个剪辑点 (↑ / ↓)
      else if (e.key === "ArrowUp") {
        e.preventDefault();
        setIsPlaying(false);
        setPlaybackSpeed(1);
        setPlayheadFrame(findAdjacentEditPoint(timeline, playheadFrameRef.current, "prev"));
      } else if (e.key === "ArrowDown") {
        e.preventDefault();
        setIsPlaying(false);
        setPlaybackSpeed(1);
        setPlayheadFrame(findAdjacentEditPoint(timeline, playheadFrameRef.current, "next"));
      }
      // 跳开头 / 跳结尾 (Home / End)
      else if (e.key === "Home") {
        e.preventDefault();
        setIsPlaying(false);
        setPlaybackSpeed(1);
        setPlayheadFrame(0);
      } else if (e.key === "End") {
        e.preventDefault();
        setIsPlaying(false);
        setPlaybackSpeed(1);
        setPlayheadFrame(getTimelineEndFrame(timeline));
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    clipboardItems,
    handleCutSelected,
    handleImportClick,
    handleOpenSettingsModal,
    handleTrimLeftToPlayhead,
    timeline,
  ]);

  // 跳剪推近作用于选中片段所在轨；未选中时取视频片段最多的轨道（通常是口播主轨）
  const handleZoomJumpCuts = useCallback(() => {
    const counts = new Map<string, number>();
    for (const i of timeline.items) {
      if (i.kind === "video" && !i.disabled) counts.set(i.trackId, (counts.get(i.trackId) ?? 0) + 1);
    }
    const trackId =
      selectedItem && selectedItem.kind === "video"
        ? selectedItem.trackId
        : [...counts.entries()].sort((a, b) => b[1] - a[1])[0]?.[0];
    if (!trackId) {
      setStatusMessage("时间轴上没有视频片段");
      return;
    }
    dispatch({ type: "zoom.jumpCuts", trackId, preset: "punch-in" });
    setStatusMessage(`已在 ${trackId} 轨的跳剪处交替推近（⌘Z 可撤回）`);
  }, [dispatch, selectedItem, timeline]);

  const handleReframe = useCallback(async () => {
    try {
      await flushSaveNow();
      setStatusMessage("正在分析人脸位置并生成竖屏时间轴（首次分析长视频需要几十秒）…");
      const raw = await desktopBridge.runProjectTool(doc.id, "reframe_timeline", { aspect: "9:16" });
      if (!raw) return;
      const res = JSON.parse(raw) as { name?: string; followedClips?: number; fittedClips?: number };
      setStatusMessage(
        `已生成「${res.name}」：${res.followedClips ?? 0} 段跟随人脸，${res.fittedClips ?? 0} 段完整保留画面（可在工具栏切换时间轴）`
      );
    } catch (err) {
      setStatusMessage(`转竖屏失败: ${String(err)}`);
    }
  }, [doc.id, flushSaveNow]);

  const handleNormalizeLoudness = useCallback(async () => {
    try {
      await flushSaveNow();
      setStatusMessage("正在按 EBU R128 测量素材响度…");
      const raw = await desktopBridge.runProjectTool(doc.id, "normalize_loudness");
      if (!raw) return;
      const res = JSON.parse(raw) as { adjustedClipCount?: number };
      setStatusMessage(
        `已标准化 ${res.adjustedClipCount ?? 0} 个片段：人声 -16 LUFS、背景音乐（闪避轨）-28 LUFS（⌘Z 可撤回）`
      );
    } catch (err) {
      setStatusMessage(`响度标准化失败: ${String(err)}`);
    }
  }, [doc.id, flushSaveNow]);

  const handleAutoPlaceCaptions = useCallback(async () => {
    try {
      await flushSaveNow();
      setStatusMessage("正在抽样画面检测人脸…");
      const raw = await desktopBridge.runProjectTool(doc.id, "auto_place_captions");
      if (!raw) return;
      const res = JSON.parse(raw) as {
        changed?: boolean;
        positionY?: number;
        conflictsBefore?: number;
        conflictsAfter?: number;
        framesWithFaces?: number;
      };
      setStatusMessage(
        res.framesWithFaces === 0
          ? "抽样画面中未检测到人脸，字幕位置保持不变"
          : res.changed
            ? `字幕已移到 ${Math.round((res.positionY ?? 0) * 100)}% 高度，压脸处 ${res.conflictsBefore} → ${res.conflictsAfter}（⌘Z 可撤回）`
            : `当前字幕位置已不压脸（冲突 ${res.conflictsAfter ?? 0} 处）`
      );
    } catch (err) {
      setStatusMessage(`字幕避脸失败: ${String(err)}`);
    }
  }, [doc.id, flushSaveNow]);

  // 逐字稿编辑器：读取前先落盘本地未保存的修改，保证逐字稿与时间轴一致
  const loadTranscriptView = useCallback(async (): Promise<TranscriptView> => {
    await flushSaveNow();
    const raw = await desktopBridge.runProjectTool(doc.id, "read_transcript_view");
    if (!raw) throw new Error("仅桌面端支持逐字稿编辑");
    return JSON.parse(raw) as TranscriptView;
  }, [doc.id, flushSaveNow]);

  const handleApplyTranscriptEdits = useCallback(
    async (stamp: string, edits: TranscriptEditPayload) => {
      await flushSaveNow();
      setStatusMessage("正在按文字剪辑…");
      const raw = await desktopBridge.runProjectTool(doc.id, "apply_transcript_edits", { stamp, ...edits });
      const res = raw
        ? (JSON.parse(raw) as { savedSec?: number; deletedWordCount?: number; restoredWordCount?: number })
        : {};
      const parts: string[] = [];
      if (res.deletedWordCount) parts.push(`剪掉 ${res.deletedWordCount} 个词`);
      if (res.restoredWordCount) parts.push(`恢复 ${res.restoredWordCount} 个词`);
      if (edits.order) parts.push("调整了段落顺序");
      const saved = res.savedSec ?? 0;
      setStatusMessage(
        `${parts.join("，") || "已更新"}${saved ? `，${saved > 0 ? "缩短" : "加长"} ${Math.abs(saved)}s` : ""}（⌘Z 可撤回）`
      );
    },
    [doc.id, flushSaveNow]
  );

  const seekPaused = useCallback((f: number) => {
    setIsPlaying(false);
    setPlaybackSpeed(1);
    setPlayheadFrame(Math.max(0, f));
  }, []);

  // 定格帧：截取播放头所在帧（原片原分辨率），在播放头处插入 3 秒静帧
  const handleFreezeFrame = useCallback(
    async (itemId?: string) => {
      const frame = playheadFrameRef.current;
      const inClip = (i: TimelineItem) => frame >= i.startFrame && frame < i.startFrame + i.durationInFrames;
      const orderIdx = new Map(timeline.trackOrder.map((id, idx) => [id, idx]));
      const item =
        (itemId ? timeline.items.find((i) => i.id === itemId) : undefined) ??
        timeline.items.find((i) => i.id === timeline.selectedId && i.kind === "video" && inClip(i)) ??
        timeline.items
          .filter((i) => i.kind === "video" && !i.disabled && inClip(i))
          .sort((a, b) => (orderIdx.get(a.trackId) ?? 99) - (orderIdx.get(b.trackId) ?? 99))[0];
      if (!item || item.kind !== "video" || !inClip(item)) {
        setStatusMessage("把播放头移到要定格的视频片段上再定格");
        return;
      }
      const asset = doc.assets.find((a) => a.id === item.sourceAssetId);
      const path = asset?.originalFilePath || asset?.src;
      if (!asset || !path) return;
      try {
        setStatusMessage("正在截取定格帧…");
        const srcSec = (item.srcInFrame + srcOffset(item, frame - item.startFrame)) / Math.max(1, timeline.fps);
        const stillPath = await desktopBridge.extractStillFrame(path, srcSec, asset.width ?? timeline.width, asset.height ?? timeline.height);
        if (!stillPath) return;
        const stillAsset: MediaAsset = {
          id: `asset_still_${crypto.randomUUID().replace(/-/g, "")}`,
          kind: "image",
          name: `定格 ${formatTimecode(frame, timeline.fps)}.png`,
          src: stillPath,
          originalFilePath: stillPath,
          width: asset.width,
          height: asset.height,
        };
        dispatch({ type: "item.freezeFrame", itemId: item.id, frame, stillAsset, durationFrames: Math.round(timeline.fps * 3) });
        setStatusMessage("已插入 3 秒定格帧（可拖动边缘调整时长，⌘Z 撤回）");
      } catch (err) {
        setStatusMessage(`定格失败: ${String(err)}`);
      }
    },
    [dispatch, doc.assets, timeline]
  );

  // 倒放 / 取消倒放：生成片段源区间的倒序文件（画面与声音都倒放），片段改为指向它
  const reversingRef = useRef(false);
  const handleReverse = useCallback(
    async (itemId: string) => {
      const item = timeline.items.find((i) => i.id === itemId);
      if (!item || (item.kind !== "video" && item.kind !== "audio")) return;
      if (item.reversedFrom) {
        dispatch({ type: "item.unreverse", itemId });
        setStatusMessage("已取消倒放（⌘Z 撤回）");
        return;
      }
      const asset = doc.assets.find((a) => a.id === item.sourceAssetId);
      const path = asset?.originalFilePath || asset?.src;
      if (!asset || !path || reversingRef.current) return;
      const fps = Math.max(1, timeline.fps);
      const startSec = item.srcInFrame / fps;
      const durationSec = srcLength(item) / fps;
      reversingRef.current = true;
      let unlisten: (() => void) | null = null;
      try {
        unlisten = await listen<number>("reverse-progress", (e) =>
          setStatusMessage(`正在生成倒放片段… ${Math.round(e.payload * 100)}%`)
        );
        setStatusMessage("正在生成倒放片段…");
        const revPath = await desktopBridge.reverseClip(path, startSec, durationSec);
        if (!revPath) return;
        const reversedAsset: MediaAsset = {
          id: `asset_rev_${crypto.randomUUID().replace(/-/g, "")}`,
          kind: asset.kind,
          name: `倒放 · ${asset.name}`,
          src: revPath,
          originalFilePath: revPath,
          durationSec,
          width: asset.width,
          height: asset.height,
          fps: asset.fps,
        };
        dispatch({ type: "item.reverse", itemId, reversedAsset });
        setStatusMessage("已倒放（画面与声音都倒放，⌘Z 撤回或右键「取消倒放」）");
      } catch (err) {
        setStatusMessage(`倒放失败: ${String(err)}`);
      } finally {
        unlisten?.();
        reversingRef.current = false;
      }
    },
    [dispatch, doc.assets, timeline]
  );

  const handleRefineCuts = useCallback(async () => {
    try {
      await flushSaveNow();
      setStatusMessage("正在把切点吸附到真实静音…");
      const raw = await desktopBridge.refineTimelineCuts(doc.id);
      if (!raw) return;
      const res = JSON.parse(raw) as { clipCount?: number; addedSec?: number };
      setStatusMessage(
        `已修复 ${res.clipCount ?? 0} 个片段的切点，补回 ${res.addedSec ?? 0}s 被吞掉的字音（⌘Z 可撤回）`
      );
    } catch (err) {
      setStatusMessage(`切点修复失败: ${String(err)}`);
    }
  }, [doc.id, flushSaveNow]);

  /** 切换 / 新建工程前：AI 执行中不允许；先把当前工程未落盘的修改写入（防抖等待中的修改不会丢）。
   *  返回 false = 留在当前工程；"saved" = 已全部写入；"abandoned" = 没写进工程，但用户确认仍要离开 */
  const prepareLeaveProject = async (): Promise<false | "saved" | "abandoned"> => {
    if (agentRunningRef.current) {
      setStatusMessage("AI 正在修改当前工程，请等它完成或点「停止」后再切换工程");
      return false;
    }
    try {
      await flushSaveNow();
      return "saved";
    } catch (err) {
      return window.confirm(leaveWarning(err, "离开")) && "abandoned";
    }
  };

  /** 用目标工程替换编辑器内容。准备目标工程期间又改了当前工程时先补存；返回 false = 用户选择留下 */
  const replaceProject = async (target: ProjectDoc, leave: "saved" | "abandoned"): Promise<boolean> => {
    if (leave === "saved" && saver.isDirty() && !(await prepareLeaveProject())) return false;
    setIsPlaying(false);
    setPlayheadFrame(0);
    dispatch({ type: "doc.load", doc: target });
    saver.open(target);
    return true;
  };

  const handleSwitchProject = async (id: string) => {
    if (id === historyRef.current.present.id) return;
    const leave = await prepareLeaveProject();
    if (leave) await openProjectInEditor(id, leave);
  };

  /** 载入工程到编辑器（调用方负责先处理当前工程的保存） */
  const openProjectInEditor = async (id: string, leave: "saved" | "abandoned") => {
    const loaded = await desktopBridge.loadProject(id);
    if (loaded) await replaceProject(loaded, leave);
  };

  const handleCreateProject = async () => {
    const leave = await prepareLeaveProject();
    if (!leave) return;
    const names = new Set(projects.map((p) => p.name));
    let suggested = `新剪辑工程 ${projects.length + 1}`;
    for (let n = projects.length + 2; names.has(suggested); n += 1) suggested = `新剪辑工程 ${n}`;
    const name = window.prompt("新建工程名称", suggested)?.trim();
    if (!name) return;
    // 同名工程很容易在切换 / 删除时认错
    if (names.has(name) && !window.confirm(`已经有一个叫「${name}」的工程，同名工程在切换和删除时容易认错。仍要使用这个名字吗？`)) return;
    const created = await desktopBridge.createProject(name);
    await refreshProjectList();
    await replaceProject(created, leave);
  };

  const handleDeleteCurrentProject = async () => {
    if (agentRunningRef.current) {
      setStatusMessage("AI 正在修改当前工程，请等它完成或点「停止」后再删除");
      return;
    }
    // 确认框写清楚是哪个工程（片段数 / 时长 / 最后修改），同名工程也能区分
    const itemCount = doc.timelines.reduce((n, t) => n + t.items.length, 0);
    const activeTl = getActiveTimeline(doc);
    const endFrame = activeTl.items.reduce((m, i) => Math.max(m, i.startFrame + i.durationInFrames), 0);
    const durSec = Math.round(endFrame / Math.max(1, activeTl.fps));
    const summary = projects.find((p) => p.id === doc.id);
    const updated = summary ? new Date(summary.updatedAt).toLocaleString("zh-CN", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" }) : "";
    const sameName = projects.filter((p) => p.name === doc.name).length;
    if (
      !window.confirm(
        `把当前打开的工程「${doc.name}」移到回收站？\n\n` +
          `${itemCount} 个片段 · 时长 ${Math.floor(durSec / 60)}分${durSec % 60}秒 · ${doc.assets.length} 个素材${updated ? ` · 最后修改 ${updated}` : ""}\n` +
          (sameName > 1 ? `注意：还有 ${sameName - 1} 个同名工程，请确认删的是这一个。\n` : "") +
          `\n30 天内可在「工程管理 → 回收站」恢复。`
      )
    )
      return;
    const deletedName = doc.name;
    try {
      await flushSaveNow();
    } catch {
      // 保存失败也继续：回收站里保留的是最后一次成功保存的状态
    }
    await desktopBridge.deleteProject(doc.id);
    const remaining = await desktopBridge.listProjects();
    setProjects(remaining);
    if (remaining[0]) {
      await openProjectInEditor(remaining[0].id, "abandoned");
      setStatusMessage(`已把「${deletedName}」移到回收站（工程管理 → 回收站可恢复）。现在打开的是「${remaining[0].name}」`);
    } else {
      const created = await desktopBridge.createProject("新剪辑工程");
      await refreshProjectList();
      await openProjectInEditor(created.id, "abandoned");
      setStatusMessage(`已把「${deletedName}」移到回收站（工程管理 → 回收站可恢复）`);
    }
  };

  const handleAddToTimeline = (asset: MediaAsset) => {
    const activeTl = getActiveTimeline(doc);
    let targetDoc = doc;
    if (activeTl.items.length === 0 && asset.kind === "video" && asset.fps) {
      const snappedFps = [24, 25, 30, 50, 60].reduce((best, cand) =>
        Math.abs(cand - asset.fps!) < Math.abs(best - asset.fps!) ? cand : best
      );
      if (snappedFps !== activeTl.fps) {
        dispatch({ type: "tl.setFps", fps: snappedFps });
        targetDoc = {
          ...doc,
          timelines: doc.timelines.map((t) =>
            t.id === activeTl.id ? { ...t, fps: snappedFps } : t
          ),
        };
      }
    }
    const clip = buildClipFromAsset(targetDoc, asset);
    dispatch({ type: "item.add", item: clip });
  };

  const handleChangeTimelineFps = useCallback(
    (nextFps: number) => {
      if (nextFps === timeline.fps) return;
      const ratio = nextFps / Math.max(1, timeline.fps);
      dispatch({ type: "tl.setFps", fps: nextFps });
      setPlayheadFrame((f) => Math.max(0, Math.round(f * ratio)));
      setStatusMessage(`时间轴帧率已切换为 ${nextFps}fps（已自动保持各片段时长不变）`);
    },
    [timeline.fps]
  );

  const handleAddTextClip = () => {
    const clip = buildTextClip(doc, "OpenCut 文字层", playheadFrameRef.current, timeline.fps * 3);
    dispatch({ type: "item.add", item: clip });
  };

  const insertCuesAsCaptionTrack = useCallback(
    (cues: CaptionCue[]) => {
      if (cues.length === 0) return;
      const existingCaptionIds = timeline.items
        .filter((item) => item.trackId === "C1" && item.kind === "text")
        .map((item) => item.id);
      const addActions = cues.map((cue) => {
        const startFrame = Math.max(0, Math.round((cue.startMs / 1000) * timeline.fps));
        const endFrame = Math.max(
          startFrame + 1,
          Math.round((cue.endMs / 1000) * timeline.fps)
        );
        const clip = buildTextClip(doc, cue.text, startFrame, endFrame - startFrame);
        return { type: "item.add" as const, item: clip };
      });
      const actions =
        existingCaptionIds.length > 0
          ? [{ type: "item.remove" as const, itemIds: existingCaptionIds }, ...addActions]
          : addActions;
      dispatch({ type: "batch", actions });
    },
    [doc, timeline.fps, timeline.items]
  );

  const handleTranscribeAsset = async (asset: MediaAsset) => {
    const mediaPath = asset.originalFilePath || asset.src;
    if (!mediaPath) return;
    setTranscribingAssetId(asset.id);
    const localEngineLabel =
      asrStatus?.engine === "apple-speech" ? "Apple 离线语音" : "本地 Whisper";
    setStatusMessage(
      `正在通过${asrSettings.provider === "cloud" ? "云端 ASR" : localEngineLabel}转写「${asset.name}」…`
    );
    try {
      const res = await desktopBridge.transcribeMediaLocal(
        mediaPath,
        asrSettings.language || "auto",
        asset.id
      );
      // 识别可能要几分钟：期间工程可能已修改或切换，用最新状态写字幕（不能用开始转写时的旧工程）
      const done = `ASR 转写完成（${res.usedBackend}）`;
      const current = historyRef.current.present;
      if (!current.assets.some((a) => a.id === asset.id)) {
        setStatusMessage(`${done}，逐字稿已保存（工程已切换，没有写字幕）`);
        return;
      }
      if (agentRunningRef.current) {
        setStatusMessage(`${done}，逐字稿已保存。AI 正在修改工程，暂未写字幕，等它完成后再点一次转写`);
        return;
      }
      await flushSaveNow();
      const raw = await desktopBridge.runProjectTool(current.id, "edit_captions", {
        action: "sync_from_transcript",
        assetId: asset.id,
      });
      const r = raw
        ? (JSON.parse(raw) as { clipCount?: number; syncedCaptionCount?: number; keptManualCaptionCount?: number })
        : {};
      setStatusMessage(
        !r.clipCount
          ? `${done}，逐字稿已保存。素材还没放到时间轴，放入后再点一次转写即可生成字幕`
          : `${done}，已按时间轴位置写入 ${r.syncedCaptionCount ?? 0} 条字幕` +
              (r.keptManualCaptionCount ? `，保留 ${r.keptManualCaptionCount} 条人工字幕` : "") +
              "（⌘Z 可撤回）"
      );
    } catch (err) {
      setStatusMessage(`ASR 转写未完成：${String(err)}`);
    } finally {
      setTranscribingAssetId(null);
    }
  };

  const applyCloudAsrPreset = (preset: AsrSettings["cloudPreset"]) => {
    const presets: Record<
      AsrSettings["cloudPreset"],
      { baseUrl: string; model: string }
    > = {
      siliconflow: {
        baseUrl: "https://api.siliconflow.cn/v1",
        model: "FunAudioLLM/SenseVoiceSmall",
      },
      groq: {
        baseUrl: "https://api.groq.com/openai/v1",
        model: "whisper-large-v3-turbo",
      },
      openai: {
        baseUrl: "https://api.openai.com/v1",
        model: "whisper-1",
      },
      custom: {
        baseUrl: asrDraft.cloudBaseUrl,
        model: asrDraft.cloudModel,
      },
    };
    const p = presets[preset];
    setAsrDraft((prev) => ({
      ...prev,
      provider: "cloud",
      cloudPreset: preset,
      cloudBaseUrl: p.baseUrl,
      cloudModel: p.model,
    }));
  };

  const handleSaveAsrSettings = async () => {
    setSavingAsr(true);
    try {
      const saved = await desktopBridge.saveAsrSettings(asrDraft);
      setAsrSettings(saved);
      setAsrDraft(saved);
      setShowSettingsModal(false);
      setStatusMessage(
        saved.provider === "cloud"
          ? `已切换为云端 ASR（${saved.cloudModel}），素材转写与 AI Agent 均已生效`
          : "已切换为本地离线 Whisper ASR 模型"
      );
    } catch (err) {
      setStatusMessage(`保存 ASR 设置失败: ${String(err)}`);
    } finally {
      setSavingAsr(false);
    }
  };

  const handleImportSrt = async () => {
    try {
      const cues = await desktopBridge.pickAndImportSrt();
      if (cues.length > 0) {
        const existing = timeline.items.filter((i) => i.trackId === "C1" && i.kind === "text").length;
        if (existing > 0 && !window.confirm(`导入的 ${cues.length} 条字幕会替换字幕轨上现有的 ${existing} 条（包括人工校对过的），继续吗？`)) return;
        insertCuesAsCaptionTrack(cues);
        setStatusMessage(`已导入 ${cues.length} 条 SRT 字幕至时间轴`);
      }
    } catch (err) {
      setStatusMessage(String(err));
    }
  };

  const handleExportSrt = async () => {
    const textItems = timeline.items.filter(
      (i) => i.kind === "text" && (i.text || i.label)?.trim()
    );
    if (textItems.length === 0) {
      setStatusMessage("当前时间轴没有可导出的文字/字幕片段");
      return;
    }
    const cues: CaptionCue[] = textItems.map((item, idx) => ({
      id: `cue_${idx + 1}`,
      startMs: Math.round((item.startFrame / timeline.fps) * 1000),
      endMs: Math.round(((item.startFrame + item.durationInFrames) / timeline.fps) * 1000),
      text: (item.text || item.label || "").trim(),
    }));
    try {
      const dest = await desktopBridge.saveAndExportSrt(cues, `${doc.name}.srt`);
      if (dest) {
        setStatusMessage(`已导出 ${cues.length} 条字幕至 ${dest}`);
      }
    } catch (err) {
      setStatusMessage(String(err));
    }
  };

  const handleOpenMcpModal = () => handleOpenSettingsModal("mcp");

  const handleApproveProposal = async (proposal: DraftProposal) => {
    if (proposal.engine === "mcp-draft") {
      // AI 草稿：由后端按开启时的 revision 写回，前端随 project-updated 作为外部修改载入（可 ⌘Z）
      try {
        await desktopBridge.commitEditSession(doc.id);
        setPendingProposal(null);
        setPreviewingDraft(false);
        setStatusMessage("已应用 AI 草稿（⌘Z 可撤回）");
      } catch (err) {
        setStatusMessage(`应用草稿失败: ${String(err)}`);
      }
      return;
    }
    dispatch({ type: "batch", actions: proposal.actions });
    setPendingProposal(null);
    setPreviewingDraft(false);
    setStatusMessage(`已批准并应用 Agent 提案（单步可撤销）：${proposal.title}`);
  };

  const handleStartExport = async () => {
    try {
      // 时间轴用到离线素材时导出会失败或缺画面：先拦住并提示重新链接
      const missing = offlineAssetsInUse(doc, await refreshOfflineAssets());
      if (missing.length > 0) {
        setStatusMessage(
          `有 ${missing.length} 个素材离线，无法导出：${missing
            .slice(0, 3)
            .map((a) => a.name)
            .join("、")}${missing.length > 3 ? " 等" : ""}。请在素材池重新链接后再导出`
        );
        return;
      }
      const ext = outputExtension(exportSettings);
      const dest = await desktopBridge.pickExportPath(`${doc.name || "opencut"}.${ext}`, ext);
      if (!dest) return;
      const dims = exportDims(exportSettings, timeline.width, timeline.height) ?? {
        width: timeline.width,
        height: timeline.height,
      };

      setExporting(true);
      setExportProgress(null);
      setExportSummary(null);
      const summary = await desktopBridge.exportProjectMp4(doc, dest, {
        ...dims,
        useHardwareEncoder: exportSettings.useHw,
        fps: exportSettings.fps,
        videoBitrateKbps: exportSettings.bitrateMbps ? exportSettings.bitrateMbps * 1000 : null,
        audioOnly: exportSettings.audioOnly,
      });
      setExportSummary(summary);
      setStatusMessage(
        `导出成功（${summary.usedEncoder} · ${(summary.fileSizeBytes / 1024 / 1024).toFixed(2)} MB）`
      );
    } catch (err) {
      setStatusMessage(`导出未完成：${String(err)}`);
    } finally {
      setExporting(false);
    }
  };

  return (
    <div className="editor-shell editor-shell-split">
      <header className="topbar">
        <div className="topbar-left">
          <div className="brand-lockup">
            <img src="/opencut-icon.png" alt="OpenCut" className="brand-logo" />
            <strong className="brand-title">OpenCut</strong>
          </div>
          <span className="topbar-sep" aria-hidden="true" />
          <select
            className="project-select"
            value={doc.id}
            onChange={(e) => void handleSwitchProject(e.target.value)}
            disabled={agentRunning}
            title={agentRunning ? "AI 正在修改当前工程，完成后才能切换" : "切换工程"}
          >
            {projects.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name}
              </option>
            ))}
          </select>
          <div className="project-menu-wrap">
            <button
              className={`btn-icon ${showProjectMenu ? "active" : ""}`}
              onClick={() => setShowProjectMenu((v) => !v)}
              title="工程管理（新建 / 删除）"
              aria-label="工程管理"
            >
              <IconMore size={15} />
            </button>
            {showProjectMenu && (
              <div className="popover-menu">
                <button
                  onClick={() => {
                    setShowProjectMenu(false);
                    handleCreateProject();
                  }}
                >
                  <IconPlus size={13} />
                  <span>新建工程</span>
                </button>
                <button
                  onClick={() => {
                    setShowProjectMenu(false);
                    setShowTrash(true);
                  }}
                >
                  <IconTrash size={13} />
                  <span>回收站</span>
                </button>
                <div className="popover-divider" />
                <button
                  className="danger"
                  disabled={agentRunning}
                  onClick={() => {
                    setShowProjectMenu(false);
                    void handleDeleteCurrentProject();
                  }}
                >
                  <IconTrash size={13} />
                  <span>删除当前工程「{doc.name}」</span>
                </button>
              </div>
            )}
          </div>
        </div>

        <div className="topbar-center">
          <div className="icon-group">
            <button
              className="btn-icon"
              disabled={history.past.length === 0}
              onClick={() => dispatch({ type: "undo" })}
              title={`撤销 (⌘Z) · 可撤销 ${history.past.length} 步`}
              aria-label="撤销"
            >
              <IconUndo size={14} />
            </button>
            <button
              className="btn-icon"
              disabled={history.future.length === 0}
              onClick={() => dispatch({ type: "redo" })}
              title={`重做 (⇧⌘Z) · 可重做 ${history.future.length} 步`}
              aria-label="重做"
            >
              <IconRedo size={14} />
            </button>
          </div>
          <span
            className={`save-indicator ${saveStatus}`}
            title={
              saveStatus === "saving"
                ? "正在写入本地 SQLite 数据库…"
                : saveStatus === "saved"
                ? `SQLite 已保存 · 版本 r${doc.revision}`
                : saveStatus === "error"
                ? "保存冲突或写入异常"
                : "工程就绪"
            }
          >
            <span className="save-dot" />
            <span>
              {saveStatus === "saving"
                ? "保存中"
                : saveStatus === "saved"
                ? "已保存"
                : saveStatus === "error"
                ? "保存异常"
                : "就绪"}
            </span>
          </span>
        </div>

        <div className="topbar-right">
          {statusMessage && (
            <span className="status-toast" onClick={() => setStatusMessage(null)} title="点击关闭提示">
              {statusMessage}
            </span>
          )}
          <button
            className="btn-icon"
            onClick={() => setShowVersions(true)}
            title="历史版本：自动 / 手动保存的工程版本，可恢复"
            aria-label="历史版本"
          >
            <IconHistory size={15} />
          </button>
          <button
            className="btn-icon"
            onClick={() => setShowShortcutsModal(true)}
            title="快捷键一览（剪映专业版布局）"
            aria-label="快捷键"
          >
            <IconKeyboard size={15} />
          </button>
          <button
            className="btn-icon"
            onClick={() => handleOpenSettingsModal("asr")}
            title="设置中心（ASR / MCP / 系统硬件，⌘,）"
            aria-label="设置"
          >
            <IconSettings size={15} />
          </button>
          <button
            className="btn-export"
            onClick={() => {
              setExportSummary(null);
              setShowExportModal(true);
            }}
            title="导出 MP4 (⌘E)"
          >
            <IconExport size={13} />
            <span>导出</span>
          </button>
        </div>
      </header>

      <div
        className="workspace-split"
        style={{
          gridTemplateColumns: `${layoutSizes.agent}px 4px minmax(520px, 1fr)`,
        }}
      >
        <aside className="panel agent-sidebar">
          <div className="agent-sidebar-head">
            <span className="agent-sidebar-title">
              <span className="agent-sidebar-dot" aria-hidden="true" />
              <span>AI 剪辑</span>
              {pendingProposal && <span className="agent-draft-pill">待确认草稿</span>}
            </span>
            <div className="agent-sidebar-head-actions">
              {agentRunning && <span className="agent-live-tag">运行中</span>}
              <button
                type="button"
                className="btn-xs"
                onClick={handleOpenMcpModal}
                title="查看本地 MCP 连接详情"
              >
                MCP
              </button>
            </div>
          </div>
          <AgentPanel
            doc={doc}
            onRunningChange={handleAgentRunningChange}
            getPlayheadFrame={getPlayheadFrame}
            pendingProposal={pendingProposal}
            previewingDraft={previewingDraft}
            onSetPendingProposal={(p) => {
              setPendingProposal(p);
              setPreviewingDraft(Boolean(p));
            }}
            onTogglePreviewDraft={() => setPreviewingDraft((v) => !v)}
            onApproveProposal={handleApproveProposal}
            onDiscardProposal={() => {
              if (pendingProposal?.engine === "mcp-draft") {
                void desktopBridge.discardEditSession(doc.id);
                setStatusMessage("已放弃 AI 草稿，工程保持不变");
              }
              setPendingProposal(null);
              setPreviewingDraft(false);
            }}
            onBeforeExternalTurn={flushSaveNow}
          />
        </aside>

        <div
          className="resize-handle-v"
          onPointerDown={(e) => startLayoutResize("agent", e)}
          title="拖动调整 AI 剪辑面板宽度"
        />

        <div
          className="studio-main"
          style={{
            gridTemplateRows: `minmax(240px, 1fr) 4px ${layoutSizes.timeline}px`,
          }}
        >
          <div
            className="studio-upper"
            style={{
              gridTemplateColumns: `${layoutSizes.media}px 4px minmax(320px, 1fr) 4px ${layoutSizes.right}px`,
            }}
          >
            <MediaPool
              assets={doc.assets}
              importing={importing}
              transcribingAssetId={transcribingAssetId}
              proxyStatuses={proxyStatuses}
              offlineAssetIds={offlineAssetIds}
              onRelinkAsset={handleRelinkAsset}
              onRelinkFromFolder={handleRelinkFromFolder}
              onGenerateProxy={(asset) =>
                desktopBridge.requestEditProxies([assetSourcePath(asset)], true).then(mergeProxyStatuses).catch(() => {})
              }
              onCancelProxy={(asset) => desktopBridge.cancelEditProxy(assetSourcePath(asset)).catch(() => {})}
              onDeleteProxy={(asset) => desktopBridge.deleteEditProxy(assetSourcePath(asset)).catch(() => {})}
              onImportClick={handleImportClick}
              onAddToTimeline={handleAddToTimeline}
              onStartDragAsset={(asset, clientX, clientY) =>
                setDraggingAsset({ asset, startClientX: clientX, startClientY: clientY })
              }
              onTranscribeAsset={handleTranscribeAsset}
              onAddTextClip={handleAddTextClip}
              onRemoveAsset={handleRemoveAsset}
              onRevealAsset={(asset) => {
                if (asset.originalFilePath) {
                  desktopBridge.revealInFileManager(asset.originalFilePath).catch(() => {});
                }
              }}
            />

            <div
              className="resize-handle-v"
              onPointerDown={(e) => startLayoutResize("media", e)}
              title="拖动调整素材库宽度"
            />

            <WithPlayhead store={playheadStore}>
              {(frame) => (
                <PreviewStage
                  doc={previewDoc}
                  timeline={previewTimeline}
                  assets={previewDoc.assets}
                  playheadFrame={frame}
                  isPlaying={isPlaying}
                  playbackSpeed={playbackSpeed}
                  previewingDraft={previewingDraft}
                  masterClockRef={masterClockRef}
                  editProxyMap={previewEditProxies}
                  useEditProxies={useEditProxies}
                  pendingProxyCount={pendingProxyCount(proxyStatuses)}
                  onToggleEditProxies={() => setUseEditProxies((v) => !v)}
                  proxyMode={proxyMode}
                  onChangeProxyMode={setProxyMode}
                  onTogglePlay={() => {
                    setPlaybackSpeed(1);
                    setIsPlaying((p) => !p);
                  }}
                  onSeekFrame={(f) => {
                    setIsPlaying(false);
                    setPlaybackSpeed(1);
                    setPlayheadFrame(Math.max(0, f));
                  }}
                  onBeginGesture={() => dispatch({ type: "history.beginGesture" })}
                  onEndGesture={() => dispatch({ type: "history.endGesture" })}
                  onUpdateItem={(itemId, patch) => dispatch({ type: "item.update", itemId, patch })}
                  onChangeFps={handleChangeTimelineFps}
                />
              )}
            </WithPlayhead>

            <div
              className="resize-handle-v"
              onPointerDown={(e) => startLayoutResize("right", e)}
              title="拖动调整右侧面板宽度"
            />

            <aside className="panel right-dock">
              <div className="dock-tabs-wrap">
                <div className="dock-tabs" role="tablist">
                  <button
                    role="tab"
                    aria-selected={rightTab === "inspector"}
                    className={`dock-tab ${rightTab === "inspector" ? "active" : ""}`}
                    onClick={() => setRightTab("inspector")}
                  >
                    属性
                  </button>
                  <button
                    role="tab"
                    aria-selected={rightTab === "transcript"}
                    className={`dock-tab ${rightTab === "transcript" ? "active" : ""}`}
                    onClick={() => setRightTab("transcript")}
                    title="按文字剪辑：删字 = 剪掉对应画面与声音"
                  >
                    逐字稿
                  </button>
                  <button
                    role="tab"
                    aria-selected={rightTab === "captions"}
                    className={`dock-tab ${rightTab === "captions" ? "active" : ""}`}
                    onClick={() => setRightTab("captions")}
                    title="字幕逐条校对、查找替换"
                  >
                    字幕
                  </button>
                </div>
              </div>
              {rightTab === "transcript" ? (
                <WithPlayhead store={playheadStore}>
                  {(frame) => (
                    <TranscriptPanel
                      timeline={timeline}
                      playheadFrame={frame}
                      loadView={loadTranscriptView}
                      onSeek={seekPaused}
                      onApplyEdits={handleApplyTranscriptEdits}
                    />
                  )}
                </WithPlayhead>
              ) : rightTab === "captions" ? (
                <WithPlayhead store={playheadStore}>
                  {(frame) => (
                    <CaptionListPanel
                      timeline={timeline}
                      playheadFrame={frame}
                      onSeek={seekPaused}
                      onUpdateText={(itemId, text) =>
                        dispatch({ type: "item.update", itemId, patch: { text, label: text.slice(0, 20) } })
                      }
                      onDelete={(itemId) => dispatch({ type: "item.remove", itemIds: [itemId] })}
                      onReplaceAll={(patches) => {
                        dispatch({ type: "history.beginGesture" });
                        for (const p of patches) {
                          dispatch({ type: "item.update", itemId: p.itemId, patch: { text: p.text, label: p.text.slice(0, 20) } });
                        }
                        dispatch({ type: "history.endGesture" });
                        setStatusMessage(`已替换 ${patches.length} 条字幕（⌘Z 可撤回）`);
                      }}
                      onSetTiming={(itemId, startFrame, durationInFrames) =>
                        dispatch({ type: "item.update", itemId, patch: { startFrame, durationInFrames } })
                      }
                      onSplit={(itemId, frame, left, right) => {
                        const rightItemId = `clip_${crypto.randomUUID().replace(/-/g, "")}`;
                        dispatch({ type: "history.beginGesture" });
                        dispatch({ type: "item.split", itemId, splitFrame: frame, rightItemId });
                        dispatch({ type: "item.update", itemId, patch: { text: left, label: left.slice(0, 20) } });
                        dispatch({ type: "item.update", itemId: rightItemId, patch: { text: right, label: right.slice(0, 20) } });
                        dispatch({ type: "history.endGesture" });
                      }}
                      onMergeNext={(itemId, nextId, text, endFrame) => {
                        const it = timeline.items.find((i) => i.id === itemId);
                        if (!it) return;
                        dispatch({ type: "history.beginGesture" });
                        dispatch({ type: "item.remove", itemIds: [nextId] });
                        dispatch({
                          type: "item.update",
                          itemId,
                          patch: { text, label: text.slice(0, 20), durationInFrames: endFrame - it.startFrame },
                        });
                        dispatch({ type: "history.endGesture" });
                      }}
                    />
                  )}
                </WithPlayhead>
              ) : (
                <WithPlayhead store={playheadStore}>
                  {(frame) => (
                    <InspectorPanel
                      item={selectedItem}
                      fps={timeline.fps}
                      transition={selectedTransition}
                      canAddTransition={selectedCanTransition}
                      onSetTransition={(itemId, kind, durationInFrames) =>
                        dispatch({ type: "transition.set", outgoingItemId: itemId, kind, durationInFrames })
                      }
                      onPickLut={() => desktopBridge.pickLutFile()}
                      onApplyZoom={(itemId, preset) => dispatch({ type: "zoom.apply", itemIds: [itemId], preset })}
                      captionStyle={captionStyleOf(timeline)}
                      onAutoPlaceCaptions={handleAutoPlaceCaptions}
                      onSeekFrame={seekPaused}
                      onSetCaptionStyle={(preset, patch) =>
                        dispatch({ type: "captionStyle.set", preset: preset ?? undefined, patch })
                      }
                      playheadFrame={frame}
                      onBeginGesture={() => dispatch({ type: "history.beginGesture" })}
                      onEndGesture={() => dispatch({ type: "history.endGesture" })}
                      onUpdateItem={(itemId: string, patch: Partial<TimelineItem>) =>
                        dispatch({ type: "item.update", itemId, patch })
                      }
                      onSplitItem={(itemId) =>
                        dispatch({ type: "item.split", itemId, splitFrame: playheadFrameRef.current })
                      }
                      onToggleDisabled={(itemId) =>
                        dispatch({ type: "item.toggleDisabled", itemIds: [itemId] })
                      }
                      onDuplicateItem={(itemId) => dispatch({ type: "item.duplicate", itemId })}
                      onFreezeFrame={(itemId) => void handleFreezeFrame(itemId)}
                      onSetSpeedCurve={(itemId, curve) => dispatch({ type: "item.setSpeedCurve", itemId, curve })}
                      onDeleteItem={(itemId) => dispatch({ type: "item.remove", itemIds: [itemId] })}
                    />
                  )}
                </WithPlayhead>
              )}
            </aside>
          </div>

          <div
            className="resize-handle-h"
            onPointerDown={(e) => startLayoutResize("timeline", e)}
            title="拖动调整时间轴高度"
          />

          <div className={agentRunning ? "timeline-shell timeline-locked" : "timeline-shell"}>
        <TimelinePanel
          timeline={timeline}
          waveforms={waveforms}
          playheadStore={playheadStore}
          toolMode={toolMode}
          snapEnabled={snapEnabled}
          hasClipboard={clipboardItems.length > 0}
          zoomCommand={zoomCommand}
          draggingAsset={draggingAsset}
          onChangeToolMode={setToolMode}
          onAssetDropPreviewChange={handleAssetDropPreviewChange}
          onToggleSnap={() => setSnapEnabled((s) => !s)}
          onToggleMagnetic={() =>
            dispatch({ type: "tl.setMagnetic", enabled: getActiveTimeline(doc).magnetic === false })
          }
          onSeekFrame={(f) => {
            setIsPlaying(false);
            setPlaybackSpeed(1);
            setPlayheadFrame(Math.max(0, f));
          }}
          onSelectItems={(itemIds, solo) => dispatch({ type: "select", itemIds, solo })}
          onBeginGesture={() => dispatch({ type: "history.beginGesture" })}
          onEndGesture={() => dispatch({ type: "history.endGesture" })}
          onMoveItem={(itemId, startFrame, trackId, solo) =>
            dispatch({ type: "item.move", itemId, startFrame, trackId, solo })
          }
          onMoveBatch={(moves) => dispatch({ type: "item.moveBatch", moves })}
          onMoveItemToNewTrack={(itemId, kind, startFrame) =>
            dispatch({ type: "item.moveToNewTrack", itemId, kind, startFrame })
          }
          onTrimLeft={(itemId, newStartFrame, solo) =>
            dispatch({ type: "item.trimLeft", itemId, newStartFrame, solo })
          }
          onTrimRight={(itemId, newEndFrame, solo) =>
            dispatch({ type: "item.trimRight", itemId, newEndFrame, solo })
          }
          onRollCut={(leftItemId, rightItemId, deltaFrames) =>
            dispatch({ type: "item.roll", leftItemId, rightItemId, deltaFrames })
          }
          onDetachAudio={(itemIds) => dispatch({ type: "item.detachAudio", itemIds })}
          onReattachAudio={(itemIds) => dispatch({ type: "item.reattachAudio", itemIds })}
          onUnlinkItems={(itemIds) => dispatch({ type: "item.unlink", itemIds })}
          onJLCut={(itemId, mode) =>
            dispatch({ type: "item.jlCut", itemId, mode, frames: Math.round(timeline.fps / 2) })
          }
          onUpdateItem={(itemId, patch) => dispatch({ type: "item.update", itemId, patch })}
          onSplitClipAtFrame={(itemId, splitFrame) =>
            dispatch({ type: "item.split", itemId, splitFrame })
          }
          onRefineCuts={handleRefineCuts}
          onZoomJumpCuts={handleZoomJumpCuts}
          onNormalizeLoudness={handleNormalizeLoudness}
          timelineList={timeline.isCompound ? undefined : doc.timelines.filter((t) => !t.isCompound).map((t) => ({ id: t.id, name: t.name }))}
          onSwitchTimeline={(timelineId) => dispatch({ type: "tl.switch", timelineId })}
          onReframe={handleReframe}
          onSplitAtPlayhead={(allTracks = false) =>
            dispatch({ type: "item.splitAtPlayhead", frame: playheadFrameRef.current, allTracks })
          }
          onTrimToPlayheadLeft={handleTrimLeftToPlayhead}
          onTrimToPlayheadRight={() =>
            dispatch({ type: "item.trimToPlayheadRight", frame: playheadFrameRef.current, ripple: true })
          }
          onToggleDisabledSelected={() => {
            if (timeline.selectedIds.length > 0) {
              dispatch({ type: "item.toggleDisabled", itemIds: timeline.selectedIds });
            }
          }}
          onAddMarkerAtPlayhead={() => dispatch({ type: "marker.add", fromFrame: playheadFrameRef.current })}
          onRemoveMarker={(markerId) => dispatch({ type: "marker.remove", markerId })}
          onDeleteSelected={() => {
            if (timeline.selectedIds.length > 0) {
              dispatch({ type: "item.remove", itemIds: timeline.selectedIds });
            }
          }}
          onRippleDeleteSelected={() => {
            if (timeline.selectedIds.length > 0) {
              dispatch({ type: "item.rippleDelete", itemIds: timeline.selectedIds });
            }
          }}
          onCopySelected={() => {
            if (timeline.selectedIds.length > 0) {
              const set = new Set(timeline.selectedIds);
              const picked = timeline.items.filter((i) => set.has(i.id));
              setClipboardItems(picked);
              setStatusMessage(`已复制 ${picked.length} 个片段`);
            }
          }}
          onCutSelected={handleCutSelected}
          onPasteAtFrame={(frame) => {
            if (clipboardItems.length > 0) {
              dispatch({ type: "item.paste", items: clipboardItems, atFrame: frame });
            }
          }}
          onDuplicateItem={(itemId) => dispatch({ type: "item.duplicate", itemId })}
          onFreezeFrame={(itemId) => void handleFreezeFrame(itemId)}
          onReverse={(itemId) => void handleReverse(itemId)}
          onPackCompound={(itemIds) => {
            dispatch({ type: "item.packCompound", itemIds });
            setStatusMessage("已打包为复合片段（右键可解包，⌘Z 撤回）");
          }}
          onUnpackCompound={(itemId) => dispatch({ type: "item.unpackCompound", itemId })}
          onEnterCompound={(itemId) => {
            const c = timeline.items.find((i) => i.id === itemId);
            if (!c?.sourceAssetId || !doc.timelines.some((t) => t.id === c.sourceAssetId)) return;
            const inner = frameInsideCompound(doc, c, playheadFrameRef.current);
            dispatch({ type: "tl.switch", timelineId: c.sourceAssetId });
            setPlayheadFrame(inner);
          }}
          compoundPath={compoundCrumbs}
          onExitCompound={(timelineId) => {
            const outer = frameInAncestor(doc, timeline.id, timelineId, playheadFrameRef.current);
            dispatch({ type: "tl.switch", timelineId });
            if (outer !== null) setPlayheadFrame(outer);
          }}
          onAddTextAtFrame={(frame) => {
            const clip = buildTextClip(doc, "OpenCut 文字层", frame, timeline.fps * 3);
            dispatch({ type: "item.add", item: clip });
          }}
          onAddTrack={(kind) => dispatch({ type: "track.add", kind })}
          onRemoveTrack={(trackId) => dispatch({ type: "track.remove", trackId })}
          onToggleTrackFlag={(trackId, flag) =>
            dispatch({ type: "track.toggleFlag", trackId, flag })
          }
          onImportSrt={handleImportSrt}
          onExportSrt={handleExportSrt}
        />
        {agentRunning && <div className="timeline-lock-badge">AI 剪辑中 · 时间轴只读</div>}
          </div>
        </div>
      </div>

      {draggingAsset && (
        <div
          ref={floatingDragRef}
          className="asset-drag-floating"
          style={{
            transform: `translate3d(${draggingAsset.startClientX + 12}px, ${draggingAsset.startClientY + 12}px, 0)`,
          }}
        >
          <span className={`kind-tag ${draggingAsset.asset.kind}`}>
            {draggingAsset.asset.kind.toUpperCase()}
          </span>
          <strong>{draggingAsset.asset.name}</strong>
        </div>
      )}

      {showVersions && (
        <VersionsModal
          projectId={doc.id}
          list={(id) => desktopBridge.listSnapshots(id)}
          create={async (label) => {
            await flushSaveNow();
            await desktopBridge.createSnapshot(doc.id, label);
            setStatusMessage(label ? `已存版本「${label}」` : "已存一个版本");
          }}
          restore={async (s) => {
            const restored = await saver.afterFlush(async () => {
              const latest = await desktopBridge.restoreSnapshot(s.id);
              if (latest) {
                dispatch({ type: "doc.applyExternal", doc: latest });
                saver.open(latest);
              }
              return latest;
            });
            if (!restored) return;
            setShowVersions(false);
            setStatusMessage(`已恢复到「${snapshotTitle(s)}」（${relativeTime(s.createdAt)}），⌘Z 可撤回`);
          }}
          rename={(id, label) => desktopBridge.renameSnapshot(id, label)}
          remove={(id) => desktopBridge.deleteSnapshot(id)}
          onClose={() => setShowVersions(false)}
        />
      )}

      {showShortcutsModal && (
        <div className="modal-backdrop" onClick={() => setShowShortcutsModal(false)}>
          <div className="modal-card shortcuts-modal" onClick={(e) => e.stopPropagation()}>
            <div className="panel-header">
              <span>剪映专业版快捷键速查（Windows 对应 Ctrl）</span>
              <button className="btn-xs" onClick={() => setShowShortcutsModal(false)}>
                关闭
              </button>
            </div>
            <div className="panel-body shortcuts-grid">
              {(["工具模式", "核心剪辑", "播放与导航", "视图与辅助", "工程与导出"] as const).map(
                (cat) => (
                  <div key={cat} className="shortcut-cat">
                    <h4>{cat}</h4>
                    <ul>
                      {JIANYING_SHORTCUTS.filter((s) => s.category === cat).map((s) => (
                        <li key={`${cat}-${s.keys}`}>
                          <kbd>{s.keys}</kbd>
                          <span>{s.label}</span>
                        </li>
                      ))}
                    </ul>
                  </div>
                )
              )}
            </div>
          </div>
        </div>
      )}

      {showExportModal && (
        <div className="modal-backdrop" onClick={() => !exporting && setShowExportModal(false)}>
          <div className="modal-card" onClick={(e) => e.stopPropagation()}>
            <div className="panel-header">
              <span>导出</span>
              <button
                className="btn-xs"
                disabled={exporting}
                onClick={() => setShowExportModal(false)}
              >
                关闭
              </button>
            </div>
            <div className="panel-body mcp-modal-body">
              {(() => {
                const all = [...BUILTIN_PRESETS, ...userExportPresets];
                const same = (a: ExportSettings, b: ExportSettings) => JSON.stringify(a) === JSON.stringify(b);
                const current = all.find((p) => same(p.settings, exportSettings));
                const set = (patch: Partial<ExportSettings>) => setExportSettings((s) => ({ ...s, ...patch }));
                return (
                  <>
                    <div className="field-group">
                      <label>导出预设</label>
                      <div className="export-preset-row">
                        <select
                          className="project-select"
                          value={current?.id ?? "custom"}
                          disabled={exporting}
                          onChange={(e) => {
                            const p = all.find((x) => x.id === e.target.value);
                            if (p) setExportSettings(p.settings);
                          }}
                        >
                          {all.map((p) => (
                            <option key={p.id} value={p.id}>
                              {p.builtin ? p.name : `我的预设 · ${p.name}`}
                            </option>
                          ))}
                          {!current && <option value="custom">自定义</option>}
                        </select>
                        {current && !current.builtin ? (
                          <button
                            className="btn-xs danger"
                            disabled={exporting}
                            onClick={() => {
                              const next = userExportPresets.filter((p) => p.id !== current.id);
                              setUserExportPresets(next);
                              saveUserPresets(next);
                            }}
                          >
                            删除预设
                          </button>
                        ) : !current ? (
                          <button
                            className="btn-xs"
                            disabled={exporting}
                            onClick={() => {
                              const name = window.prompt("给这组导出设置起个名字（如「抖音 60 帧」）");
                              if (!name?.trim()) return;
                              const next = [...userExportPresets, { id: `user_${Date.now()}`, name: name.trim(), settings: exportSettings }];
                              setUserExportPresets(next);
                              saveUserPresets(next);
                            }}
                          >
                            存为我的预设
                          </button>
                        ) : null}
                      </div>
                      <p className="muted small-hint">
                        {describeSettings(exportSettings, timeline.width, timeline.height, timeline.fps)}
                      </p>
                    </div>
                    <div className="field-group">
                      <label>导出内容</label>
                      <select
                        className="project-select"
                        value={exportSettings.audioOnly ? exportSettings.audioFormat : "video"}
                        disabled={exporting}
                        onChange={(e) =>
                          e.target.value === "video"
                            ? set({ audioOnly: false })
                            : set({ audioOnly: true, audioFormat: e.target.value as "m4a" | "wav" })
                        }
                      >
                        <option value="video">视频 MP4（画面 + 声音）</option>
                        <option value="m4a">仅音频 M4A</option>
                        <option value="wav">仅音频 WAV（无损）</option>
                      </select>
                    </div>
                    {!exportSettings.audioOnly && (
                      <>
                        <div className="field-group">
                          <label>分辨率（保持工程画面比例）</label>
                          <select
                            className="project-select"
                            value={exportSettings.longSide ?? "source"}
                            disabled={exporting}
                            onChange={(e) => set({ longSide: e.target.value === "source" ? null : Number(e.target.value) })}
                          >
                            {RESOLUTION_OPTIONS.map((o) => (
                              <option key={o.label} value={o.value ?? "source"}>
                                {o.value === null ? `${o.label}（${timeline.width}×${timeline.height}）` : o.label}
                              </option>
                            ))}
                          </select>
                        </div>
                        <div className="field-group export-two-col">
                          <label>
                            帧率
                            <select
                              className="project-select"
                              value={exportSettings.fps ?? "auto"}
                              disabled={exporting}
                              onChange={(e) => set({ fps: e.target.value === "auto" ? null : Number(e.target.value) })}
                            >
                              {FPS_OPTIONS.map((f) => (
                                <option key={f ?? "auto"} value={f ?? "auto"}>
                                  {f === null ? `跟随工程（${timeline.fps}fps）` : `${f}fps`}
                                </option>
                              ))}
                            </select>
                          </label>
                          <label>
                            码率
                            <select
                              className="project-select"
                              value={exportSettings.bitrateMbps ?? "auto"}
                              disabled={exporting}
                              onChange={(e) => set({ bitrateMbps: e.target.value === "auto" ? null : Number(e.target.value) })}
                            >
                              {BITRATE_OPTIONS.map((b) => (
                                <option key={b ?? "auto"} value={b ?? "auto"}>
                                  {b === null ? "自动（按分辨率）" : `${b} Mbps`}
                                </option>
                              ))}
                            </select>
                          </label>
                        </div>
                        <label className="field-row">
                          <span>优先启用硬件编码（macOS VideoToolbox，失败自动改用软件编码）</span>
                          <input
                            type="checkbox"
                            checked={exportSettings.useHw}
                            disabled={exporting}
                            onChange={(e) => set({ useHw: e.target.checked })}
                          />
                        </label>
                      </>
                    )}
                  </>
                );
              })()}

              {exportProgress && (
                <div className="export-progress-box">
                  <div className="field-row">
                    <span>编码器：{exportProgress.encoder}</span>
                    <strong className="mono">
                      {exportProgress.currentFrame} / {exportProgress.totalFrames} 帧 (
                      {exportProgress.percent.toFixed(0)}%)
                    </strong>
                  </div>
                  <div className="progress-track">
                    <div
                      className="progress-fill"
                      style={{ width: `${exportProgress.percent}%` }}
                    />
                  </div>
                </div>
              )}

              {exportSummary && (
                <div className="draft-card">
                  <strong>导出完成</strong>
                  <div className="muted mono">{exportSummary.outputPath}</div>
                  <div className="field-row">
                    <span>编码器：{exportSummary.usedEncoder}</span>
                    <span>
                      {(exportSummary.fileSizeBytes / 1024 / 1024).toFixed(2)} MB ·{" "}
                      {(exportSummary.elapsedMs / 1000).toFixed(1)}s
                    </span>
                  </div>
                  <button
                    className="btn-xs primary"
                    onClick={() =>
                      desktopBridge.revealInFileManager(exportSummary.outputPath).catch(() => {})
                    }
                  >
                    在 Finder 中显示
                  </button>
                </div>
              )}

              <div className="header-actions">
                <button
                  className="btn-xs primary"
                  disabled={exporting}
                  onClick={handleStartExport}
                >
                  {exporting ? "正在 GPU 合成导出…" : "选择位置并开始导出"}
                </button>
                {exporting && (
                  <button
                    className="btn-xs danger"
                    onClick={() => desktopBridge.cancelExport().catch(() => {})}
                  >
                    取消导出
                  </button>
                )}
              </div>
            </div>
          </div>
        </div>
      )}

      {showTrash && (
        <TrashModal
          onClose={() => setShowTrash(false)}
          onRestored={async (id) => {
            setShowTrash(false);
            await refreshProjectList();
            const leave = await prepareLeaveProject();
            if (leave) await openProjectInEditor(id, leave);
            setStatusMessage("已从回收站恢复工程");
          }}
        />
      )}

      {showSettingsModal && (
        <div className="modal-backdrop" onClick={() => setShowSettingsModal(false)}>
          <div className="modal-card settings-modal" onClick={(e) => e.stopPropagation()}>
            <div className="panel-header">
              <span>⚙ 设置</span>
              <button className="btn-xs" onClick={() => setShowSettingsModal(false)}>
                关闭
              </button>
            </div>
            <div className="settings-layout">
              <nav className="settings-sidebar" aria-label="设置分类">
                <button
                  type="button"
                  className={`settings-nav-item ${settingsTab === "asr" ? "active" : ""}`}
                  onClick={() => handleSwitchSettingsTab("asr")}
                >
                  <span>🎙 ASR 语音转写</span>
                  <span className="settings-nav-badge">
                    {asrSettings.provider === "cloud" ? "云端" : "本地"}
                  </span>
                </button>
                <button
                  type="button"
                  className={`settings-nav-item ${settingsTab === "mcp" ? "active" : ""}`}
                  onClick={() => handleSwitchSettingsTab("mcp")}
                >
                  <span>🔌 MCP 连接</span>
                </button>
                <button
                  type="button"
                  className={`settings-nav-item ${settingsTab === "system" ? "active" : ""}`}
                  onClick={() => handleSwitchSettingsTab("system")}
                >
                  <span>🖥 系统与硬件</span>
                </button>
              </nav>

              <div className="settings-content">
                {settingsTab === "asr" && (
                  <div className="mcp-modal-body">
                    <div className="settings-section-head">
                      <strong>ASR 语音转写引擎</strong>
                      <span className="muted">素材转写与 AI 语义粗剪共用此配置</span>
                    </div>

                    <div className="asr-mode-tabs">
                      <button
                        type="button"
                        className={`asr-tab-btn ${asrDraft.provider === "local" ? "active" : ""}`}
                        onClick={() => setAsrDraft((p) => ({ ...p, provider: "local" }))}
                      >
                        <strong>
                          {asrStatus?.engine === "apple-speech" ? "Apple 原生离线语音" : "本地离线模型"}
                        </strong>
                        <span>
                          {asrStatus?.engine === "apple-speech"
                            ? "SpeechAnalyzer · 神经网络引擎 · 零下载零费用"
                            : "whisper.cpp · 本地加速 · 零费用"}
                        </span>
                      </button>
                      <button
                        type="button"
                        className={`asr-tab-btn ${asrDraft.provider === "cloud" ? "active" : ""}`}
                        onClick={() => setAsrDraft((p) => ({ ...p, provider: "cloud" }))}
                      >
                        <strong>云端 ASR 模型</strong>
                        <span>硅基流动 SenseVoice / Groq / OpenAI</span>
                      </button>
                    </div>

                    <div className="field-group">
                      <label>默认识别语言</label>
                      <select
                        className="project-select"
                        value={asrDraft.language}
                        onChange={(e) => setAsrDraft((p) => ({ ...p, language: e.target.value }))}
                      >
                        <option value="zh">中文（普通话 · 推荐口播）</option>
                        <option value="auto">
                          {asrStatus?.engine === "apple-speech"
                            ? "跟随 macOS 系统语言"
                            : "自动识别（多语种）"}
                        </option>
                        <option value="en">英文 (English)</option>
                        {asrStatus?.engine === "apple-speech" && (
                          <>
                            <option value="zh_TW">繁体中文（台湾）</option>
                            <option value="zh_HK">粤语 / 繁体中文（香港）</option>
                            <option value="ja_JP">日语 (日本語)</option>
                            <option value="ko_KR">韩语 (한국어)</option>
                          </>
                        )}
                      </select>
                    </div>

                    {asrDraft.provider === "local" ? (
                      asrStatus?.engine === "apple-speech" ? (
                        <div className="asr-section-box">
                          <dl className="diag-kv">
                            <dt>语音引擎</dt>
                            <dd className="mono">
                              Apple SpeechAnalyzer · {asrStatus.backendHint}
                            </dd>
                            <dt>离线模型</dt>
                            <dd>系统内置按语种自动管理（无需手动下载 GGML，零额外占用）</dd>
                            <dt>就绪状态</dt>
                            <dd>
                              {asrStatus.ready
                                ? `已就绪（系统支持 ${asrStatus.supportedLocales?.length ?? 0} 个语种，本机已预装 ${asrStatus.installedLocales?.length ?? 0} 个）`
                                : asrStatus.setupHint ??
                                  "Apple 原生离线语音识别需要 macOS 26+，可在上方切换云端 ASR"}
                            </dd>
                            <dt>格式兼容</dt>
                            <dd>支持 MP4 / MOV / MKV / WebM / MP3 / WAV（自动 FFmpeg 解码）</dd>
                          </dl>
                        </div>
                      ) : (
                        <div className="asr-section-box">
                          <dl className="diag-kv">
                            <dt>whisper-cli 状态</dt>
                            <dd className="mono">
                              {asrStatus?.whisperBin ??
                                "未安装（可运行 node scripts/sync-whisper-cli.mjs 构建）"}
                            </dd>
                            <dt>模型目录</dt>
                            <dd className="mono">{asrStatus?.modelsDir ?? "~/.opencut/models"}</dd>
                            <dt>就绪状态</dt>
                            <dd>
                              {asrStatus?.ready
                                ? `已就绪（${asrStatus.backendHint}，检测到 ${asrStatus.availableModels.length} 个模型）`
                                : asrStatus?.setupHint ?? "尚未检测到本地 GGML 模型"}
                            </dd>
                          </dl>
                          {asrStatus && asrStatus.availableModels.length > 0 && (
                            <div className="field-group">
                              <label>选择本地 GGML 模型</label>
                              <select
                                className="project-select"
                                value={asrDraft.localModelPath ?? asrStatus.availableModels[0] ?? ""}
                                onChange={(e) =>
                                  setAsrDraft((p) => ({
                                    ...p,
                                    localModelPath: e.target.value || null,
                                  }))
                                }
                              >
                                {asrStatus.availableModels.map((m) => (
                                  <option key={m} value={m}>
                                    {m.split("/").pop()}
                                  </option>
                                ))}
                              </select>
                            </div>
                          )}
                          <AsrModelDownloads
                            onDownloaded={async (m) => {
                              const status = await desktopBridge.getLocalAsrStatus();
                              setAsrStatus(status);
                              if (m.kind !== "asr") return;
                              // 新下载的识别模型直接切换到本地模式、选中并保存，马上可以转写
                              const nextSettings = {
                                ...asrSettings,
                                ...asrDraft,
                                provider: "local" as const,
                                localModelPath: m.path,
                              };
                              setAsrDraft(nextSettings);
                              try {
                                const saved = await desktopBridge.saveAsrSettings(nextSettings);
                                setAsrSettings(saved);
                                setAsrDraft(saved);
                                setStatusMessage(`已下载并启用本地语音模型 ${m.label}`);
                              } catch {
                                // 保存失败时用户仍可手动点保存
                              }
                            }}
                          />
                        </div>
                      )
                    ) : (
                      <div className="asr-section-box">
                        <div className="field-group">
                          <label>快捷服务商预设（OpenAI 兼容接口）</label>
                          <div className="asr-preset-row">
                            <button
                              type="button"
                              className={`btn-xs ${
                                asrDraft.cloudPreset === "siliconflow" ? "active" : ""
                              }`}
                              onClick={() => applyCloudAsrPreset("siliconflow")}
                            >
                              硅基流动 SenseVoice（国内直连·语音段对齐）
                            </button>
                            <button
                              type="button"
                              className={`btn-xs ${asrDraft.cloudPreset === "groq" ? "active" : ""}`}
                              onClick={() => applyCloudAsrPreset("groq")}
                            >
                              Groq Whisper Turbo（推荐·原生词级时间戳）
                            </button>
                            <button
                              type="button"
                              className={`btn-xs ${
                                asrDraft.cloudPreset === "openai" ? "active" : ""
                              }`}
                              onClick={() => applyCloudAsrPreset("openai")}
                            >
                              OpenAI Whisper
                            </button>
                            <button
                              type="button"
                              className={`btn-xs ${
                                asrDraft.cloudPreset === "custom" ? "active" : ""
                              }`}
                              onClick={() => applyCloudAsrPreset("custom")}
                            >
                              自定义
                            </button>
                          </div>
                        </div>
                        <div className="field-group">
                          <label>API Base URL</label>
                          <input
                            className="text-input mono"
                            value={asrDraft.cloudBaseUrl}
                            onChange={(e) =>
                              setAsrDraft((p) => ({ ...p, cloudBaseUrl: e.target.value }))
                            }
                            placeholder="https://api.groq.com/openai/v1"
                          />
                        </div>
                        <div className="field-group">
                          <label>ASR 模型名</label>
                          <input
                            className="text-input mono"
                            value={asrDraft.cloudModel}
                            onChange={(e) =>
                              setAsrDraft((p) => ({ ...p, cloudModel: e.target.value }))
                            }
                            placeholder="whisper-large-v3-turbo / FunAudioLLM/SenseVoiceSmall"
                          />
                        </div>
                        <div className="field-group">
                          <label>API Key（仅保存在本机 SQLite）</label>
                          <div className="asr-key-row">
                            <input
                              className="text-input mono"
                              type={showAsrApiKey ? "text" : "password"}
                              value={asrDraft.cloudApiKey}
                              onChange={(e) =>
                                setAsrDraft((p) => ({ ...p, cloudApiKey: e.target.value }))
                              }
                              placeholder="sk-..."
                            />
                            <button
                              type="button"
                              className="btn-xs"
                              onClick={() => setShowAsrApiKey((v) => !v)}
                            >
                              {showAsrApiKey ? "隐藏" : "显示"}
                            </button>
                          </div>
                        </div>
                      </div>
                    )}

                    <div className="asr-modal-actions">
                      <button
                        type="button"
                        className="btn-xs primary"
                        disabled={savingAsr}
                        onClick={handleSaveAsrSettings}
                      >
                        {savingAsr ? "保存中…" : "保存并立即生效"}
                      </button>
                    </div>
                  </div>
                )}

                {settingsTab === "mcp" && (
                  <div className="mcp-modal-body">
                    <div className="settings-section-head">
                      <strong>本地 MCP Server 连接信息</strong>
                      <span className="muted">支持 Codex / Antigravity 自动链接与外部客户端接入</span>
                    </div>
                    {mcpInfo ? (
                      <>
                        <dl className="diag-kv">
                          <dt>Streamable HTTP</dt>
                          <dd className="mono">{mcpInfo.endpoint}</dd>
                          <dt>Bearer Token</dt>
                          <dd className="mono">{mcpInfo.token}</dd>
                          <dt>Stdio 桥接</dt>
                          <dd className="mono">cargo run -p opencut-cli -- mcp</dd>
                        </dl>
                        <pre className="mcp-code mono">{mcpInfo.claudeCodeSnippet}</pre>
                        <div className="asr-modal-actions">
                          <button
                            className="btn-xs primary"
                            onClick={() => {
                              navigator.clipboard?.writeText(mcpInfo.claudeCodeSnippet);
                              setStatusMessage("已复制 MCP 配置 JSON");
                            }}
                          >
                            复制 MCP 配置 JSON
                          </button>
                        </div>
                      </>
                    ) : (
                      <p className="muted">
                        {isTauriRuntime()
                          ? "正在获取本地 MCP 服务信息…"
                          : "浏览器模式下未启动内嵌 MCP Server"}
                      </p>
                    )}
                  </div>
                )}

                {settingsTab === "system" && (
                  <div className="mcp-modal-body">
                    <div className="settings-section-head">
                      <strong>Rust / PAL / wgpu 硬件与运行环境诊断</strong>
                      <span className="muted">本地 GPU 合成、硬件编解码与数据目录状态</span>
                    </div>
                    {diag ? (
                      <dl className="diag-kv">
                        <dt>GPU 适配器</dt>
                        <dd>
                          {diag.gpu ? `${diag.gpu.name} (${diag.gpu.backend})` : diag.gpuError}
                        </dd>
                        <dt>最大 2D 纹理</dt>
                        <dd>{diag.gpu?.maxTextureDimension2d ?? "--"} px</dd>
                        <dt>平台与核心</dt>
                        <dd>
                          {diag.hardware.os}/{diag.hardware.arch} · {diag.hardware.cpuCores} 核
                        </dd>
                        <dt>硬件编解码</dt>
                        <dd>
                          {diag.preferredH264Encoder} / {diag.preferredHevcEncoder}
                        </dd>
                        <dt>FFmpeg</dt>
                        <dd>{diag.ffmpegVersion ?? "未检测"}</dd>
                        <dt>SQLite 数据目录</dt>
                        <dd className="mono">{diag.paths.dataDir}</dd>
                        <dt>本地 Whisper ASR</dt>
                        <dd>
                          {asrStatus
                            ? asrStatus.ready
                              ? `已就绪 (${asrStatus.backendHint}) · ${asrStatus.availableModels.length} 个模型`
                              : asrStatus.setupHint ?? "未配置"
                            : "检测中…"}
                        </dd>
                      </dl>
                    ) : (
                      <p className="muted">
                        {isTauriRuntime() ? "正在探测本机硬件…" : "浏览器预览模式无法探测原生硬件"}
                      </p>
                    )}
                  </div>
                )}
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
