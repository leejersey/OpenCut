import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import type { ProxyStatus } from "../editor/proxies";
import type { RenderedText } from "../editor/textLayers";
import type { SnapshotInfo } from "../editor/versions";
import {
  type CaptionStyle,
  createLocalProjectDoc,
  type MediaAsset,
  type ProjectDoc,
  type ProjectSummary,
} from "../editor/types";

/** 停顿松紧偏好（与 Rust `pacing` 一致）：AI 剪辑与「收紧停顿」按钮都按它来 */
export type Pacing = "tight" | "standard" | "relaxed";
export const PACINGS: { value: Pacing; label: string; hint: string }[] = [
  { value: "tight", label: "紧凑", hint: "句间约 0.2 秒，适合短视频" },
  { value: "standard", label: "标准", hint: "句间约 0.3 秒" },
  { value: "relaxed", label: "舒缓", hint: "句间约 0.5 秒，适合课程、情绪表达" },
];

export interface CaptionCue {
  id: string;
  startMs: number;
  endMs: number;
  text: string;
}

export interface TrashedProject {
  id: string;
  name: string;
  updatedAt: string;
  deletedAt: string;
  assetCount: number;
  itemCount: number;
}

export interface AsrModelInfo {
  id: string;
  file: string;
  label: string;
  description: string;
  sizeMb: number;
  kind: "asr" | "vad";
  recommended: boolean;
  downloaded: boolean;
  path: string;
  /** 未下载完的断点续传字节数 */
  partialBytes: number;
}

export interface ModelDownloadProgress {
  id: string;
  phase: "probing" | "downloading" | "verifying" | "done" | "error" | "cancelled";
  received: number;
  total: number | null;
  message: string | null;
}

export interface LocalAsrStatus {
  engine?: "apple-speech" | "whisper";
  ready: boolean;
  whisperBin: string | null;
  modelPath: string | null;
  vadModelPath: string | null;
  modelsDir: string;
  availableModels: string[];
  supportedLocales?: string[];
  installedLocales?: string[];
  backendHint: string;
  setupHint: string | null;
}

export interface LocalTranscribeResponse {
  usedBackend: string;
  modelPath: string;
  cues: CaptionCue[];
}

export interface AsrSettings {
  provider: "local" | "cloud";
  language: string;
  localModelPath: string | null;
  cloudPreset: "groq" | "siliconflow" | "openai" | "custom";
  cloudBaseUrl: string;
  cloudApiKey: string;
  cloudModel: string;
}

export const DEFAULT_ASR_SETTINGS: AsrSettings = {
  provider: "local",
  language: "zh",
  localModelPath: null,
  cloudPreset: "groq",
  cloudBaseUrl: "https://api.groq.com/openai/v1",
  cloudApiKey: "",
  cloudModel: "whisper-large-v3-turbo",
};

export interface McpConnectionInfo {
  endpoint: string;
  port: number;
  token: string;
  claudeCodeSnippet: string;
}

export interface SkillSummary {
  slug: string;
  title: string;
  description: string;
  source: string;
}

export interface LoadedSkill {
  slug: string;
  title: string;
  source: string;
  content: string;
}

export interface AgentModelOption {
  id: string;
  label: string;
  isNew: boolean;
  defaultEffort?: string;
  efforts?: string[];
  effortSlugs?: Record<string, string>;
}

export interface AgentProviderInfo {
  id: string;
  name: string;
  detected: boolean;
  binaryPath: string | null;
  mcpConnected: boolean;
  defaultModel: string;
  defaultEffort: string;
  models: AgentModelOption[];
  efforts: string[];
}

export interface EditSessionView {
  projectId: string;
  mode: "manual" | "auto";
  baseRevision: number;
  /** 草稿内容的版本：每次修改都变，批准时带上看到的那一版 */
  draftRevision: number;
  toolCalls: string[];
  summary: { changed: boolean; steps: string[]; durationBeforeSec: number; durationAfterSec: number };
  doc: ProjectDoc;
}

export interface BuiltinAgentSettings {
  /** anthropic | openai */
  provider: string;
  model: string;
  /** OpenAI 兼容接口地址；Anthropic 留空使用官方地址 */
  baseUrl: string;
  effort: string;
  /** OpenAI 兼容模型是否支持看图 */
  vision: boolean;
  maxSteps: number;
  /** Anthropic 服务端拒答回退 */
  fallbacks: boolean;
}

export interface BuiltinAgentSettingsView extends BuiltinAgentSettings {
  hasApiKey: boolean;
}

export interface AutoConnectResult {
  agentId: string;
  connected: boolean;
  configPath: string | null;
  message: string;
}

export interface ExternalAgentTurnRequest {
  agentId: string;
  model: string;
  effort: string;
  prompt: string;
  projectId: string;
  playheadFrame: number;
  skillContent?: string | null;
}

export interface ExternalAgentTurnResponse {
  agentId: string;
  model: string;
  reply: string;
  autoConnected: boolean;
}

export interface ExportProgress {
  currentFrame: number;
  totalFrames: number;
  percent: number;
  encoder: string;
  elapsedMs: number;
}

export interface ExportSummary {
  outputPath: string;
  width: number;
  height: number;
  fps: number;
  totalFrames: number;
  usedEncoder: string;
  elapsedMs: number;
  fileSizeBytes: number;
}

export interface HardwareProfile {
  os: string;
  arch: string;
  cpuCores: number;
  totalMemoryBytes: number;
  preferredGpuBackend: string;
  preferredInferenceBackend: string;
}

export interface AppPaths {
  dataDir: string;
  projectsDir: string;
  cacheDir: string;
  modelsDir: string;
  skillsDir: string;
  mcpTokenFile: string;
  mcpPortFile: string;
}

export interface GpuAdapterSummary {
  name: string;
  backend: string;
  deviceType: string;
  vendorId: number;
  maxTextureDimension2d: number;
}

export interface RenderedPreviewResponse {
  /** 原始 RGBA 像素，直接 putImageData 到 canvas（不经 PNG / base64） */
  pixels: ImageData;
  width: number;
  height: number;
  activeLayers: number;
  renderMs: number;
  backend: string;
}

/** 解析 render_preview_frame 的二进制布局：u32 w | u32 h | u32 layers | f32 ms | u32 backendLen | backend | RGBA */
export function decodePreviewFrame(raw: ArrayBuffer): RenderedPreviewResponse {
  const view = new DataView(raw);
  const width = view.getUint32(0, true);
  const height = view.getUint32(4, true);
  const activeLayers = view.getUint32(8, true);
  const renderMs = view.getFloat32(12, true);
  const backendLen = view.getUint32(16, true);
  const backend = new TextDecoder().decode(new Uint8Array(raw, 20, backendLen));
  const pixelOffset = 20 + backendLen;
  const pixels = new ImageData(
    new Uint8ClampedArray(raw, pixelOffset, width * height * 4),
    width,
    height
  );
  return { pixels, width, height, activeLayers, renderMs, backend };
}

export interface SystemDiagnostics {
  appVersion: string;
  hardware: HardwareProfile;
  paths: AppPaths;
  preferredH264Encoder: string;
  preferredHevcEncoder: string;
  preferredHwaccelDecoder: string;
  ffmpegVersion: string | null;
  gpu: GpuAdapterSummary | null;
  gpuError: string | null;
}

const LOCAL_STORAGE_KEY = "opencut:fallback-projects:v1";

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export function resolveLocalFileUrl(raw: string): string {
  if (!raw) return "";
  if (raw.startsWith("http://") || raw.startsWith("https://") || raw.startsWith("blob:")) {
    return raw;
  }
  return isTauriRuntime() ? convertFileSrc(raw) : raw;
}

export function resolvePlayableMediaUrl(asset: MediaAsset): string {
  const raw = asset.originalFilePath || asset.src;
  return resolveLocalFileUrl(raw);
}

function readBrowserStore(): Record<string, ProjectDoc> {
  try {
    const raw = localStorage.getItem(LOCAL_STORAGE_KEY);
    return raw ? (JSON.parse(raw) as Record<string, ProjectDoc>) : {};
  } catch {
    return {};
  }
}

function writeBrowserStore(map: Record<string, ProjectDoc>): void {
  localStorage.setItem(LOCAL_STORAGE_KEY, JSON.stringify(map));
}

export const desktopBridge = {
  async getSystemDiagnostics(): Promise<SystemDiagnostics | null> {
    if (!isTauriRuntime()) return null;
    return invoke<SystemDiagnostics>("get_system_diagnostics");
  },

  async listProjects(): Promise<ProjectSummary[]> {
    if (isTauriRuntime()) {
      return invoke<ProjectSummary[]>("list_projects");
    }
    const map = readBrowserStore();
    return Object.values(map)
      .sort((a, b) => b.updatedAt.localeCompare(a.updatedAt))
      .map((doc) => ({
        id: doc.id,
        name: doc.name,
        revision: doc.revision,
        updatedAt: doc.updatedAt,
        timelineCount: doc.timelines.length,
        assetCount: doc.assets.length,
      }));
  },

  async getLastProjectId(): Promise<string | null> {
    if (isTauriRuntime()) {
      return invoke<string | null>("get_last_project_id");
    }
    return localStorage.getItem("opencut:lastProjectId");
  },

  async createProject(name: string): Promise<ProjectDoc> {
    if (isTauriRuntime()) {
      return invoke<ProjectDoc>("create_project", { name });
    }
    const doc = createLocalProjectDoc(name || "未命名工程");
    const map = readBrowserStore();
    map[doc.id] = doc;
    writeBrowserStore(map);
    localStorage.setItem("opencut:lastProjectId", doc.id);
    return doc;
  },

  async loadProject(id: string): Promise<ProjectDoc | null> {
    if (isTauriRuntime()) {
      return invoke<ProjectDoc | null>("load_project", { id });
    }
    const map = readBrowserStore();
    const doc = map[id] ?? null;
    if (doc) localStorage.setItem("opencut:lastProjectId", doc.id);
    return doc;
  },

  async saveProject(doc: ProjectDoc, expectedRevision?: number): Promise<ProjectDoc> {
    if (isTauriRuntime()) {
      return invoke<ProjectDoc>("save_project", {
        doc,
        expectedRevision: expectedRevision ?? null,
      });
    }
    const map = readBrowserStore();
    const next: ProjectDoc = {
      ...doc,
      revision: (map[doc.id]?.revision ?? doc.revision) + 1,
      updatedAt: new Date().toISOString(),
    };
    map[next.id] = next;
    writeBrowserStore(map);
    return next;
  },

  async renameProject(id: string, name: string): Promise<ProjectDoc> {
    if (isTauriRuntime()) {
      return invoke<ProjectDoc>("rename_project", { id, name });
    }
    const map = readBrowserStore();
    const doc = map[id];
    if (!doc) throw new Error("工程不存在");
    const next = { ...doc, name, revision: doc.revision + 1, updatedAt: new Date().toISOString() };
    map[id] = next;
    writeBrowserStore(map);
    return next;
  },

  async duplicateProject(id: string): Promise<ProjectDoc> {
    if (isTauriRuntime()) {
      return invoke<ProjectDoc>("duplicate_project", { id });
    }
    const map = readBrowserStore();
    const src = map[id];
    if (!src) throw new Error("工程不存在");
    const copy: ProjectDoc = {
      ...structuredClone(src),
      id: `proj_${crypto.randomUUID().replace(/-/g, "")}`,
      name: `${src.name} (副本)`,
      revision: 1,
      updatedAt: new Date().toISOString(),
    };
    map[copy.id] = copy;
    writeBrowserStore(map);
    return copy;
  },

  async listTrash(): Promise<TrashedProject[]> {
    if (!isTauriRuntime()) return [];
    return invoke<TrashedProject[]>("list_trash");
  },

  async restoreProject(id: string): Promise<boolean> {
    return invoke<boolean>("restore_project", { id });
  },

  async purgeProject(id: string): Promise<boolean> {
    return invoke<boolean>("purge_project", { id });
  },

  async deleteProject(id: string): Promise<boolean> {
    if (isTauriRuntime()) {
      return invoke<boolean>("delete_project", { id });
    }
    const map = readBrowserStore();
    const existed = Boolean(map[id]);
    delete map[id];
    writeBrowserStore(map);
    return existed;
  },

  async pickAndImportLocalMedia(): Promise<MediaAsset[]> {
    if (!isTauriRuntime()) {
      throw new Error("请在 Tauri 桌面应用中选择本地视频/音频文件");
    }
    const selected = await open({
      multiple: true,
      title: "选择要导入的本地媒体文件（零拷贝注册）",
      filters: [
        {
          name: "音视频与图片素材",
          extensions: ["mp4", "mov", "mkv", "webm", "mp3", "wav", "aac", "m4a", "png", "jpg", "jpeg", "webp", "heic", "heif"],
        },
      ],
    });
    if (!selected) return [];
    const paths = Array.isArray(selected) ? selected : [selected];
    return this.importLocalMediaPaths(paths);
  },

  async importLocalMediaPaths(paths: string[]): Promise<MediaAsset[]> {
    if (paths.length === 0) return [];
    if (!isTauriRuntime()) return [];
    return invoke<MediaAsset[]>("import_local_media", { paths });
  },

  async revealInFileManager(path: string): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>("reveal_in_file_manager", { path });
  },

  /** doc 传 null 时复用后端上次缓存的工程快照（工程未变时避免每帧序列化整份文档） */
  async renderPreviewFrame(
    doc: ProjectDoc | null,
    frame: number,
    width = 640,
    height = 360
  ): Promise<RenderedPreviewResponse | null> {
    if (!isTauriRuntime()) return null;
    const raw = await invoke<ArrayBuffer>("render_preview_frame", {
      doc,
      frame: Math.max(0, Math.round(frame)),
      width,
      height,
    });
    return decodePreviewFrame(raw);
  },

  /** 实时预览混音：返回时间轴 [startFrame, startFrame+frameCount) 的 48kHz 交错立体声 PCM；doc 为空时复用后端缓存快照 */
  async mixPreviewAudio(
    doc: ProjectDoc | null,
    startFrame: number,
    frameCount: number
  ): Promise<Float32Array | null> {
    if (!isTauriRuntime()) return null;
    const raw = await invoke<ArrayBuffer>("mix_preview_audio", {
      doc,
      startFrame: Math.max(0, Math.round(startFrame)),
      frameCount: Math.max(1, Math.round(frameCount)),
    });
    return new Float32Array(raw);
  },

  /** 调用工程级工具（响度标准化等），返回结果 JSON 文本；工程更新通过 project-updated 事件同步 */
  async runProjectTool(projectId: string, name: string, args: Record<string, unknown> = {}): Promise<string | null> {
    if (!isTauriRuntime()) return null;
    return invoke<string>("run_project_tool", { projectId, name, args });
  },

  /** 一键修复口播轨切点（吸附到真实静音），返回结果 JSON 文本；工程更新通过 project-updated 事件同步 */
  async refineTimelineCuts(projectId: string): Promise<string | null> {
    if (!isTauriRuntime()) return null;
    return invoke<string>("refine_timeline_cuts", { projectId });
  },

  async getAssetWaveform(path: string, buckets = 96): Promise<number[]> {
    if (!isTauriRuntime()) return [];
    return invoke<number[]>("get_asset_waveform", { path, buckets });
  },

  async getAssetThumbnail(path: string): Promise<string | null> {
    if (!isTauriRuntime()) return null;
    return invoke<string>("get_asset_thumbnail", { path });
  },

  /** 视频第一帧画面的时间（秒） */
  async getVideoFirstFrameSec(path: string): Promise<number> {
    if (!isTauriRuntime()) return 0;
    return invoke<number>("get_video_first_frame_sec", { path });
  },

  /** 用导出同一套光栅化画一条文字；style = null 时用普通文字层的默认样式 */
  async renderTextLayer(text: string, style: CaptionStyle | null, width: number, height: number): Promise<RenderedText | null> {
    return invoke<RenderedText | null>("render_text_layer", { text, style, width, height });
  },

  async getAssetPlayableAudio(path: string): Promise<string | null> {
    if (!isTauriRuntime()) return null;
    return invoke<string>("get_asset_playable_audio", { path });
  },

  /** 请求生成剪辑代理（force = false 时只为拖动不流畅的素材生成）；进度通过 proxy-status 事件推送 */
  async requestEditProxies(paths: string[], force = false): Promise<Record<string, ProxyStatus>> {
    if (!isTauriRuntime() || paths.length === 0) return {};
    return invoke<Record<string, ProxyStatus>>("request_edit_proxies", { paths, force });
  },

  async deleteEditProxy(path: string): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke("delete_edit_proxy", { path });
  },

  async cancelEditProxy(path: string): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke("cancel_edit_proxy", { path });
  },

  /** 预览（含 Rust wgpu 精绘）是否使用剪辑代理；导出始终用原片 */
  async setPreviewUseProxies(enabled: boolean): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke("set_preview_use_proxies", { enabled });
  },

  async getAssetPlayableVideo(path: string): Promise<string | null> {
    if (!isTauriRuntime()) return null;
    return invoke<string>("get_asset_playable_video", { path });
  },

  async listAsrModels(): Promise<AsrModelInfo[]> {
    if (!isTauriRuntime()) return [];
    return invoke<AsrModelInfo[]>("list_asr_models");
  },

  /** 一键下载语音模型（source: hf = Hugging Face，mirror = 国内镜像）；进度见 model-download-progress 事件 */
  async downloadAsrModel(id: string, source: "hf" | "mirror"): Promise<string> {
    return invoke<string>("download_asr_model", { id, source });
  },

  async cancelAsrModelDownload(id: string): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke("cancel_asr_model_download", { id });
  },

  async getLocalAsrStatus(): Promise<LocalAsrStatus | null> {
    if (!isTauriRuntime()) return null;
    return invoke<LocalAsrStatus>("get_local_asr_status");
  },

  async getPacing(): Promise<Pacing> {
    const saved = isTauriRuntime() ? await invoke<string>("get_pacing") : localStorage.getItem("opencut:pacing");
    return PACINGS.find((p) => p.value === saved)?.value ?? "standard";
  },

  async savePacing(pacing: Pacing): Promise<void> {
    if (isTauriRuntime()) await invoke("save_pacing", { pacing });
    else localStorage.setItem("opencut:pacing", pacing);
  },

  async getAsrSettings(): Promise<AsrSettings> {
    if (!isTauriRuntime()) {
      try {
        const raw = localStorage.getItem("opencut:asr-settings:v1");
        if (raw) return { ...DEFAULT_ASR_SETTINGS, ...(JSON.parse(raw) as Partial<AsrSettings>) };
      } catch {
        // ignore
      }
      return { ...DEFAULT_ASR_SETTINGS };
    }
    return invoke<AsrSettings>("get_asr_settings");
  },

  async saveAsrSettings(settings: AsrSettings): Promise<AsrSettings> {
    if (!isTauriRuntime()) {
      localStorage.setItem("opencut:asr-settings:v1", JSON.stringify(settings));
      return settings;
    }
    return invoke<AsrSettings>("save_asr_settings", { settings });
  },

  async transcribeMediaLocal(
    mediaPath: string,
    language = "auto",
    assetId?: string
  ): Promise<LocalTranscribeResponse> {
    if (!isTauriRuntime()) {
      throw new Error("请在 Tauri 桌面应用中执行 ASR 语音转写");
    }
    return invoke<LocalTranscribeResponse>("transcribe_media_local", {
      req: { mediaPath, language, maxCharsPerCue: 22 },
      assetId: assetId ?? null,
    });
  },

  /** 选择 3D LUT（.cube）文件，返回本地路径 */
  async playbackDiagConfig(): Promise<{ seconds: number; exitAfter: boolean; startFrame: number } | null> {
    if (!isTauriRuntime()) return null;
    return invoke("playback_diag_config");
  },

  async writePlaybackDiag(report: unknown): Promise<string | null> {
    if (!isTauriRuntime()) return null;
    return invoke<string>("write_playback_diag", { report });
  },

  /** 收到退出通知后立即确认（后端不再超时强制退出） */
  async ackExit(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke("ack_exit");
  },

  async cancelExit(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke("cancel_exit");
  },

  async exitApp(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke("exit_app");
  },

  /** 素材离线检测：每个路径的文件是否存在 */
  async checkMediaPaths(paths: string[]): Promise<boolean[]> {
    if (!isTauriRuntime() || paths.length === 0) return paths.map(() => true);
    return invoke<boolean[]>("check_media_paths", { paths });
  },

  async findRelinkCandidates(
    folder: string,
    targets: Array<{ assetId: string; name: string; kind: string; durationSec: number | null; fingerprint: string | null }>
  ): Promise<{ matches: Array<{ assetId: string; path: string; method: string }>; scannedFiles: number; truncated: boolean }> {
    return invoke("find_relink_candidates_in", { folder, targets });
  },

  async listSnapshots(projectId: string): Promise<SnapshotInfo[]> {
    if (!isTauriRuntime()) return [];
    return invoke<SnapshotInfo[]>("list_snapshots", { projectId });
  },

  async createSnapshot(projectId: string, label?: string): Promise<number | null> {
    if (!isTauriRuntime()) return null;
    return invoke<number | null>("create_snapshot", { projectId, label: label ?? null });
  },

  /** 保存冲突时把未保存的本地修改存成历史版本 */
  async keepLocalCopy(doc: ProjectDoc): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke("keep_local_copy", { doc });
  },

  async restoreSnapshot(snapshotId: number): Promise<ProjectDoc | null> {
    if (!isTauriRuntime()) return null;
    return invoke<ProjectDoc>("restore_snapshot", { snapshotId });
  },

  async renameSnapshot(snapshotId: number, label: string): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke("rename_snapshot", { snapshotId, label });
  },

  async deleteSnapshot(snapshotId: number): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke("delete_snapshot", { snapshotId });
  },

  /** 倒放：生成原素材某段的倒序文件，返回路径（进度通过 reverse-progress 事件推送） */
  async reverseClip(path: string, startSec: number, durationSec: number): Promise<string | null> {
    if (!isTauriRuntime()) return null;
    return invoke<string>("reverse_clip", { path, startSec, durationSec });
  },

  /** 定格帧：从原片截一帧 PNG，返回文件路径 */
  async extractStillFrame(path: string, timeSec: number, width: number, height: number): Promise<string | null> {
    if (!isTauriRuntime()) return null;
    return invoke<string>("extract_still_frame", { path, timeSec, width, height });
  },

  /** 为旧工程素材补算内容指纹 */
  async fingerprintFiles(paths: string[]): Promise<Array<string | null>> {
    if (!isTauriRuntime() || paths.length === 0) return [];
    return invoke<Array<string | null>>("fingerprint_files", { paths });
  },

  /** 画面实际显示的宽高（已计入旋转） */
  async probeMediaSizes(paths: string[]): Promise<Array<[number, number] | null>> {
    if (!isTauriRuntime() || paths.length === 0) return [];
    return invoke<Array<[number, number] | null>>("probe_media_sizes", { paths });
  },

  /** 探测新文件（时长 / 分辨率 / 指纹） */
  async probeRelinkFile(path: string): Promise<MediaAsset> {
    return invoke<MediaAsset>("probe_relink_file", { path });
  },

  async pickRelinkFile(name: string): Promise<string | null> {
    if (!isTauriRuntime()) return null;
    const selected = await open({ multiple: false, title: `重新链接「${name}」：选择移动 / 改名后的文件` });
    return !selected || Array.isArray(selected) ? null : selected;
  },

  async pickFolder(title: string): Promise<string | null> {
    if (!isTauriRuntime()) return null;
    const selected = await open({ directory: true, multiple: false, title });
    return !selected || Array.isArray(selected) ? null : selected;
  },

  async pickLutFile(): Promise<string | null> {
    if (!isTauriRuntime()) return null;
    const selected = await open({
      multiple: false,
      title: "选择 3D LUT 文件",
      filters: [{ name: "3D LUT", extensions: ["cube"] }],
    });
    return !selected || Array.isArray(selected) ? null : selected;
  },

  async pickAndImportSrt(): Promise<CaptionCue[]> {
    if (!isTauriRuntime()) {
      throw new Error("请在 Tauri 桌面应用中导入 SRT 字幕文件");
    }
    const selected = await open({
      multiple: false,
      title: "选择 SRT 字幕文件",
      filters: [{ name: "SRT 字幕", extensions: ["srt"] }],
    });
    if (!selected || Array.isArray(selected)) return [];
    return invoke<CaptionCue[]>("import_srt_from_path", { path: selected });
  },

  async saveAndExportSrt(cues: CaptionCue[], defaultName = "captions.srt"): Promise<string | null> {
    if (!isTauriRuntime()) {
      throw new Error("请在 Tauri 桌面应用中导出 SRT 字幕文件");
    }
    const dest = await save({
      title: "导出 SRT 字幕",
      defaultPath: defaultName,
      filters: [{ name: "SRT 字幕", extensions: ["srt"] }],
    });
    if (!dest) return null;
    await invoke<number>("export_srt_to_path", { path: dest, cues });
    return dest;
  },

  async getMcpConnectionInfo(): Promise<McpConnectionInfo | null> {
    if (!isTauriRuntime()) return null;
    return invoke<McpConnectionInfo>("get_mcp_connection_info");
  },

  async discoverAgents(forceRefresh = false): Promise<AgentProviderInfo[]> {
    if (!isTauriRuntime()) {
      return [
        {
          id: "codex",
          name: "Codex",
          detected: true,
          binaryPath: null,
          mcpConnected: false,
          defaultModel: "gpt-6.2-sol",
          defaultEffort: "Medium",
          models: [
            {
              id: "gpt-6.3-astra",
              label: "GPT-6.3-Astra",
              isNew: true,
              defaultEffort: "Low",
              efforts: ["Low", "Medium", "High", "XHigh", "Max"],
            },
            {
              id: "gpt-6.2-astra",
              label: "GPT-6.2-Astra",
              isNew: true,
              defaultEffort: "Low",
              efforts: ["Low", "Medium", "High", "XHigh", "Max"],
            },
            {
              id: "gpt-6.2-sol",
              label: "GPT-6.2-Sol",
              isNew: false,
              defaultEffort: "Medium",
              efforts: ["Low", "Medium", "High", "XHigh", "Max"],
            },
          ],
          efforts: ["Low", "Medium", "High", "XHigh", "Max"],
        },
        {
          id: "antigravity",
          name: "Antigravity",
          detected: true,
          binaryPath: null,
          mcpConnected: true,
          defaultModel: "Gemini 4 Neon",
          defaultEffort: "High",
          models: [
            {
              id: "Gemini 4 Neon",
              label: "Gemini 4 Neon",
              isNew: true,
              defaultEffort: "High",
              efforts: ["Low", "Medium", "High", "XHigh"],
            },
            {
              id: "Gemini 4 Carbon",
              label: "Gemini 4 Carbon",
              isNew: false,
              defaultEffort: "High",
              efforts: ["Low", "Medium", "High"],
            },
            {
              id: "Gemini 4 Hydrogen",
              label: "Gemini 4 Hydrogen",
              isNew: false,
              defaultEffort: "High",
              efforts: ["Low", "Medium", "High", "XHigh"],
            },
            {
              id: "Orchestrator",
              label: "Orchestrator",
              isNew: true,
              defaultEffort: "Neon",
              efforts: ["Neon", "Carbon", "Argon"],
            },
            {
              id: "Claude Opus 5.5",
              label: "Claude Opus 5.5",
              isNew: false,
              defaultEffort: "High",
              efforts: ["Low", "Medium", "High"],
            },
            {
              id: "Claude Sonnet 5.5",
              label: "Claude Sonnet 5.5",
              isNew: false,
              defaultEffort: "High",
              efforts: ["Low", "Medium", "High"],
            },
          ],
          efforts: ["Low", "Medium", "High", "XHigh"],
        },
      ];
    }
    return invoke<AgentProviderInfo[]>("discover_agents", { forceRefresh });
  },

  async autoConnectAgent(agentId: string): Promise<AutoConnectResult> {
    if (!isTauriRuntime()) {
      return {
        agentId,
        connected: true,
        configPath: null,
        message: "浏览器预览模式：已模拟自动链接",
      };
    }
    return invoke<AutoConnectResult>("auto_connect_agent", { agentId });
  },

  async runExternalAgentTurn(
    req: ExternalAgentTurnRequest
  ): Promise<ExternalAgentTurnResponse> {
    if (!isTauriRuntime()) {
      throw new Error("浏览器预览模式无法调用本机 CLI，请在 Tauri 桌面端中使用");
    }
    return invoke<ExternalAgentTurnResponse>("run_external_agent_turn", { req });
  },

  /** 当前工程的 AI 草稿会话（摘要 + 草稿文档） */
  async getEditSession(projectId: string): Promise<EditSessionView | null> {
    if (!isTauriRuntime()) return null;
    return invoke<EditSessionView | null>("get_edit_session", { projectId });
  },

  /** 应用草稿；`draftRevision` 不是最新一版时（看过之后又改了）会失败 */
  async commitEditSession(projectId: string, draftRevision: number): Promise<number> {
    return invoke<number>("commit_edit_session", { projectId, draftRevision });
  },

  async discardEditSession(projectId: string): Promise<boolean> {
    if (!isTauriRuntime()) return false;
    return invoke<boolean>("discard_edit_session", { projectId });
  },

  async getAgentApprovalMode(): Promise<"auto" | "manual"> {
    if (!isTauriRuntime()) return "auto";
    return invoke<"auto" | "manual">("get_agent_approval_mode");
  },

  async setAgentApprovalMode(mode: "auto" | "manual"): Promise<void> {
    if (!isTauriRuntime()) return;
    return invoke<void>("set_agent_approval_mode", { mode });
  },

  async getBuiltinAgentSettings(): Promise<BuiltinAgentSettingsView | null> {
    if (!isTauriRuntime()) return null;
    return invoke<BuiltinAgentSettingsView>("get_builtin_agent_settings");
  },

  /** apiKey 为 null 表示不修改已保存的 Key，空字符串表示删除（保存在 macOS 钥匙串） */
  async saveBuiltinAgentSettings(
    settings: BuiltinAgentSettings,
    apiKey: string | null
  ): Promise<BuiltinAgentSettingsView> {
    return invoke<BuiltinAgentSettingsView>("save_builtin_agent_settings", { settings, apiKey });
  },

  async cancelExternalAgentTurn(): Promise<boolean> {
    if (!isTauriRuntime()) return false;
    return invoke<boolean>("cancel_external_agent_turn");
  },

  async listSkills(): Promise<SkillSummary[]> {
    if (!isTauriRuntime()) {
      return [
        {
          slug: "talking-head-rough-cut",
          title: "口播精剪与节奏收紧",
          description: "去除气口并添加字幕与淡入淡出",
          source: "builtin",
        },
        {
          slug: "color-quick-grade",
          title: "快速通透调色",
          description: "基于 Rust wgpu 微调亮度、对比度与饱和度",
          source: "builtin",
        },
      ];
    }
    return invoke<SkillSummary[]>("list_skills");
  },

  async loadSkill(slug: string): Promise<LoadedSkill | null> {
    if (!isTauriRuntime()) return null;
    return invoke<LoadedSkill>("load_skill", { slug });
  },

  async pickExportMp4Path(defaultName = "export.mp4"): Promise<string | null> {
    return this.pickExportPath(defaultName, "mp4");
  },

  async pickExportPath(defaultName: string, ext: "mp4" | "m4a" | "wav"): Promise<string | null> {
    if (!isTauriRuntime()) {
      throw new Error("请在 Tauri 桌面应用中执行硬件编码导出");
    }
    const names = { mp4: "MP4 视频", m4a: "M4A 音频", wav: "WAV 音频" };
    const dest = await save({
      title: `选择导出 ${ext.toUpperCase()} 保存路径`,
      defaultPath: defaultName,
      filters: [{ name: names[ext], extensions: [ext] }],
    });
    return dest ?? null;
  },

  async exportProjectMp4(
    doc: ProjectDoc,
    outputPath: string,
    options: {
      width?: number;
      height?: number;
      useHardwareEncoder: boolean;
      fps?: number | null;
      videoBitrateKbps?: number | null;
      audioOnly?: boolean;
    }
  ): Promise<ExportSummary> {
    if (!isTauriRuntime()) {
      throw new Error("请在 Tauri 桌面应用中执行硬件编码导出");
    }
    return invoke<ExportSummary>("export_project_mp4", {
      doc,
      outputPath,
      width: options.width ?? null,
      height: options.height ?? null,
      fps: options.fps ?? null,
      videoBitrateKbps: options.videoBitrateKbps ?? null,
      audioOnly: options.audioOnly ?? false,
      useHardwareEncoder: options.useHardwareEncoder,
    });
  },

  async cancelExport(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>("cancel_export");
  },
};
