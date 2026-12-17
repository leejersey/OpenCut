import { desktopBridge, isTauriRuntime, resolvePlayableMediaUrl } from "../bridge";
import type { MediaAsset, Timeline, TimelineItem } from "../editor/types";

export interface AudioSyncParams {
  isPlaying: boolean;
  playbackSpeed: number;
  playheadFrame: number;
  timeline: Timeline;
  assetMap: Map<string, MediaAsset>;
  masterVolume: number;
  masterMuted: boolean;
  /** 硬件直出模式下，视频原声已由对应 <video> 原生流式输出，此处只接管独立音频轨；wgpu 精绘模式下接管全部音视频轨 */
  includeVideoClips: boolean;
}

export interface AudioEngineStatus {
  loadingCount: number;
  readyCount: number;
  autoplayBlocked: boolean;
  lastError: string | null;
}

interface StreamSlot {
  audio: HTMLAudioElement;
  url: string;
  lastSeekMs: number;
  lastClipId: string | null;
}

/**
 * 基于本地 HTTP 206 流式传输 + 原生 <audio> 复用池的多轨实时音频引擎
 *
 * 相比一次性全量解压整片音频到内存的 `decodeAudioData`：
 * - 零等待（0.05s 即播，支持数小时超长视频）
 * - 零内存膨胀（流式 256KB 分块读取）
 * - 按 `trackId::assetId` 持久化复用 `<audio>`，剪辑切分不重建节点、无缝衔接
 */
export class TimelineAudioEngine {
  private slots = new Map<string, StreamSlot>();
  private proxyPaths = new Map<string, string>();
  private pendingProxies = new Set<string>();
  private failedAssets = new Map<string, string>();
  private serverBase: { port: number; token: string } | null = null;
  private serverInfoPromise: Promise<{ port: number; token: string } | null> | null = null;
  private autoplayBlocked = false;
  private onStateChange?: () => void;

  constructor(onStateChange?: () => void) {
    this.onStateChange = onStateChange;
  }

  public unlock(): void {
    if (this.autoplayBlocked) {
      this.autoplayBlocked = false;
      this.onStateChange?.();
    }
  }

  private async ensureServerInfo(): Promise<{ port: number; token: string } | null> {
    if (this.serverBase) return this.serverBase;
    if (!isTauriRuntime()) return null;
    if (!this.serverInfoPromise) {
      this.serverInfoPromise = desktopBridge
        .getMcpConnectionInfo()
        .then((info) => {
          if (info && info.port > 0 && info.token) {
            this.serverBase = { port: info.port, token: info.token };
            this.onStateChange?.();
            return this.serverBase;
          }
          this.serverInfoPromise = null;
          return null;
        })
        .catch(() => {
          this.serverInfoPromise = null;
          return null;
        });
    }
    return this.serverInfoPromise;
  }

  private buildHttpStreamUrl(localPath: string): string | null {
    if (!this.serverBase) return null;
    return `http://127.0.0.1:${this.serverBase.port}/api/media/stream?path=${encodeURIComponent(
      localPath
    )}&token=${encodeURIComponent(this.serverBase.token)}`;
  }

  private ensureAssetStreamUrl(asset: MediaAsset): string | null {
    const rawPath = asset.originalFilePath || asset.src;
    if (!rawPath) return null;
    if (rawPath.startsWith("http://") || rawPath.startsWith("https://") || rawPath.startsWith("blob:")) {
      return rawPath;
    }
    if (!isTauriRuntime()) {
      return resolvePlayableMediaUrl(asset);
    }
    if (!this.serverBase) {
      void this.ensureServerInfo();
      return null;
    }

    const lower = rawPath.toLowerCase();
    const isNativeAudio =
      asset.kind === "audio" &&
      (lower.endsWith(".mp3") ||
        lower.endsWith(".wav") ||
        lower.endsWith(".m4a") ||
        lower.endsWith(".aac"));
    if (isNativeAudio) {
      return this.buildHttpStreamUrl(rawPath);
    }

    const cached = this.proxyPaths.get(asset.id);
    if (cached) {
      return this.buildHttpStreamUrl(cached);
    }

    if (!this.pendingProxies.has(asset.id) && !this.failedAssets.has(asset.id)) {
      this.pendingProxies.add(asset.id);
      this.onStateChange?.();
      desktopBridge
        .getAssetPlayableAudio(rawPath)
        .then((outPath) => {
          if (outPath) {
            this.proxyPaths.set(asset.id, outPath);
          }
        })
        .catch((err) => {
          const msg = String(err);
          if (msg.includes("matches no streams") || msg.includes("Output file does not contain")) {
            this.failedAssets.set(asset.id, "无音轨");
          } else {
            this.failedAssets.set(asset.id, msg);
          }
        })
        .finally(() => {
          this.pendingProxies.delete(asset.id);
          this.onStateChange?.();
        });
    }

    // 在 AAC 代理尚未提取完成前，若本身是 mp4/mov 可先尝试直连原文件流
    if (lower.endsWith(".mp4") || lower.endsWith(".mov") || lower.endsWith(".m4a")) {
      return this.buildHttpStreamUrl(rawPath);
    }
    return null;
  }

  private getOrCreateSlot(slotKey: string, url: string): StreamSlot {
    const existing = this.slots.get(slotKey);
    if (existing && existing.url === url) {
      return existing;
    }
    if (existing) {
      existing.audio.pause();
      existing.audio.src = url;
      existing.url = url;
      existing.lastSeekMs = 0;
      existing.lastClipId = null;
      existing.audio.load();
      return existing;
    }
    const audio = new Audio();
    audio.preload = "auto";
    audio.crossOrigin = "anonymous";
    audio.src = url;
    const created: StreamSlot = { audio, url, lastSeekMs: 0, lastClipId: null };
    this.slots.set(slotKey, created);
    return created;
  }

  public getStatus(): AudioEngineStatus {
    let lastError: string | null = null;
    for (const msg of this.failedAssets.values()) {
      if (msg !== "无音轨") lastError = msg;
    }
    return {
      loadingCount: this.pendingProxies.size,
      readyCount: this.slots.size,
      autoplayBlocked: this.autoplayBlocked,
      lastError,
    };
  }

  public stopAll(): void {
    for (const slot of this.slots.values()) {
      if (!slot.audio.paused) {
        slot.audio.pause();
      }
    }
  }

  public sync(params: AudioSyncParams): void {
    const {
      isPlaying,
      playbackSpeed,
      playheadFrame,
      timeline,
      assetMap,
      masterVolume,
      masterMuted,
      includeVideoClips,
    } = params;

    const fps = Math.max(1, timeline.fps);
    const activeSlots = new Set<string>();

    const eligible = (item: TimelineItem) => {
      if (!item.sourceAssetId) return false;
      if (item.kind === "audio") return true;
      return includeVideoClips && item.kind === "video";
    };

    for (const item of timeline.items) {
      if (!eligible(item)) continue;
      const asset = assetMap.get(item.sourceAssetId!);
      if (!asset) continue;

      const url = this.ensureAssetStreamUrl(asset);
      if (!url) continue;

      const inRange =
        playheadFrame >= item.startFrame && playheadFrame < item.startFrame + item.durationInFrames;
      if (!inRange) continue;

      const track = timeline.tracks[item.trackId];
      const slotKey = `${item.trackId}::${asset.id}`;
      const slot = this.getOrCreateSlot(slotKey, url);
      activeSlots.add(slotKey);

      const localFrames = playheadFrame - item.startFrame;
      const targetSec = Math.max(0, (item.srcInFrame + localFrames * item.playbackRate) / fps);
      const audio = slot.audio;
      const maxT =
        Number.isFinite(audio.duration) && audio.duration > 0
          ? Math.max(0, audio.duration - 0.04)
          : targetSec;
      const clampedTarget = Math.min(targetSec, maxT);

      const shouldPlay =
        isPlaying &&
        playbackSpeed > 0 &&
        !masterMuted &&
        masterVolume > 0 &&
        !item.disabled &&
        !track?.muted &&
        item.volume > 0;

      if (!shouldPlay) {
        if (!audio.paused) audio.pause();
        if (!isPlaying && audio.readyState >= 1 && Math.abs(audio.currentTime - clampedTarget) > 0.12) {
          try {
            audio.currentTime = clampedTarget;
          } catch {
            // ignore
          }
        }
        continue;
      }

      let fadeEnv = 1;
      if (item.fadeInFrames > 0 && localFrames < item.fadeInFrames) {
        fadeEnv *= Math.max(0, Math.min(1, localFrames / item.fadeInFrames));
      }
      const remFrames = item.durationInFrames - localFrames;
      if (item.fadeOutFrames > 0 && remFrames < item.fadeOutFrames) {
        fadeEnv *= Math.max(0, Math.min(1, remFrames / item.fadeOutFrames));
      }

      const targetVol = Math.max(0, Math.min(1, item.volume * fadeEnv * masterVolume));
      const baseRate = Math.max(0.25, Math.min(4, item.playbackRate * playbackSpeed));
      const drift = clampedTarget - audio.currentTime;
      const nowMs = performance.now();

      const clipSwitched = slot.lastClipId !== item.id;
      slot.lastClipId = item.id;

      audio.muted = false;
      if (Math.abs(audio.volume - targetVol) > 0.01) {
        audio.volume = targetVol;
      }

      if (clipSwitched && audio.readyState >= 1 && Math.abs(drift) > 0.08) {
        try {
          audio.currentTime = clampedTarget;
          slot.lastSeekMs = nowMs;
        } catch {
          // ignore
        }
      }

      if (audio.paused) {
        if (!clipSwitched && audio.readyState >= 1 && Math.abs(drift) > 0.08) {
          try {
            audio.currentTime = clampedTarget;
            slot.lastSeekMs = nowMs;
          } catch {
            // ignore
          }
        }
        if (Math.abs(audio.playbackRate - baseRate) > 0.01) {
          try {
            audio.playbackRate = baseRate;
          } catch {
            // ignore
          }
        }
        const p = audio.play();
        if (p) {
          p.then(() => {
            if (this.autoplayBlocked) {
              this.autoplayBlocked = false;
              this.onStateChange?.();
            }
          }).catch(() => {
            if (!this.autoplayBlocked) {
              this.autoplayBlocked = true;
              this.onStateChange?.();
            }
          });
        }
      } else if (audio.readyState >= 1 && !clipSwitched && !audio.seeking) {
        // 锁死原倍速避免 CoreAudio 反复切换时间伸缩重采样引起卡音；仅漂移超过 1.2s 时兜底校准
        if (Math.abs(audio.playbackRate - baseRate) > 0.01) {
          try {
            audio.playbackRate = baseRate;
          } catch {
            // ignore
          }
        }
        if (Math.abs(drift) > 1.2 && nowMs - slot.lastSeekMs > 2500) {
          try {
            audio.currentTime = clampedTarget;
            slot.lastSeekMs = nowMs;
          } catch {
            // ignore
          }
        }
      }
    }

    // 暂停当前不在播放头下的所有音频槽位（不销毁 DOM 节点以便复播秒开）
    for (const [key, slot] of this.slots.entries()) {
      if (!activeSlots.has(key) && !slot.audio.paused) {
        slot.audio.pause();
      }
    }
  }

  public dispose(): void {
    for (const slot of this.slots.values()) {
      slot.audio.pause();
      slot.audio.src = "";
    }
    this.slots.clear();
  }
}
