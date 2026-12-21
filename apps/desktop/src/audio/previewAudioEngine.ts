import { desktopBridge } from "../bridge";
import { docContentChanged } from "../editor/docIdentity";
import type { ProjectDoc } from "../editor/types";
import { playbackDiag } from "../editor/playbackDiag";

const SAMPLE_RATE = 48_000;
/** 起播首块尽量短，缩短按下播放到出声的等待 */
const FIRST_CHUNK_SEC = 0.25;
const CHUNK_SEC = 1;
/** 始终保持至少这么多秒已排队，吸收 IPC / 混音抖动 */
const SCHEDULE_AHEAD_SEC = 1.5;
const START_LEAD_SEC = 0.03;
/** 起播前希望攒够的缓冲时长；最多为此多等 START_MAX_WAIT_MS（正常 Rust 几毫秒就返回，不增加可感知延迟） */
const START_BUFFER_SEC = 0.6;
const START_MAX_WAIT_MS = 120;
/** 同时在途的混音请求数：流水线化以吸收单次 IPC / 解码抖动 */
const MAX_IN_FLIGHT = 2;
/** AudioContext 迟迟无法进入 running（被自动播放策略拦截）时放弃音频主时钟，画面改走墙钟 */
const BLOCKED_AFTER_MS = 400;

export interface PreviewAudioSyncParams {
  isPlaying: boolean;
  playbackSpeed: number;
  /** 当前（起播）时间轴帧 */
  frame: number;
  fps: number;
  doc: ProjectDoc;
  volume: number;
  muted: boolean;
}

interface Session {
  id: number;
  startFrame: number;
  fps: number;
  speed: number;
  /** startFrame 被听到的 AudioContext 时间；首块到达前为 null */
  t0: number | null;
  /** 下一个要请求混音的帧 */
  requestFrame: number;
  /** 下一个要排队播放的帧（结果可能乱序到达，按帧顺序排队） */
  scheduleFrame: number;
  nextWhen: number;
  inFlight: number;
  ready: Map<number, { pcm: Float32Array; frameCount: number }>;
  firstArrivalMs: number | null;
  /** 上次返回的时钟值：欠载恢复后时钟只停不退 */
  lastClock: number;
  startedAtMs: number;
  sources: Set<AudioBufferSourceNode>;
}

/**
 * 时间轴预览音频引擎：Rust 按窗口混出与导出一致的 PCM，这里用 AudioBufferSourceNode 按采样精确首尾相接排队播放。
 *
 * - 跳剪点由 Rust 混音保证采样级连续（含去爆音），不依赖任何 <video>/<audio> seek；
 * - `clockFrame()` 作为预览主时钟：画面跟随声音，而不是声音追画面；
 * - 工程内容变化（编辑）时从当前位置重新混音；仅保存回写 revision 不会打断播放。
 */
export class PreviewAudioEngine {
  private ctx: AudioContext | null = null;
  private gain: GainNode | null = null;
  /** 混音总线（预览音量之前）：电平表在这里取样，测的是时间轴混音本身的电平 */
  private bus: GainNode | null = null;
  private analysers: [AnalyserNode, AnalyserNode] | null = null;
  private meterBuf: Float32Array<ArrayBuffer> | null = null;
  private session: Session | null = null;
  private sessionSeq = 0;
  private pumpTimer: number | null = null;
  private doc: ProjectDoc | null = null;
  private sentDoc: ProjectDoc | null = null;
  private blocked = false;
  private lastError: string | null = null;
  private onStateChange?: () => void;

  constructor(onStateChange?: () => void) {
    this.onStateChange = onStateChange;
  }

  public getStatus(): { blocked: boolean; lastError: string | null; playing: boolean } {
    return { blocked: this.blocked, lastError: this.lastError, playing: this.session !== null };
  }

  /** 用户手势中调用：恢复被自动播放策略挂起的 AudioContext */
  public unlock(): void {
    const ctx = this.ensureContext();
    void ctx.resume().then(() => {
      if (this.blocked) {
        this.blocked = false;
        this.onStateChange?.();
      }
    });
  }

  public sync(params: PreviewAudioSyncParams): void {
    const { isPlaying, playbackSpeed, frame, fps, doc, volume, muted } = params;
    this.applyVolume(muted ? 0 : volume);

    const contentChanged = this.doc !== null && docContentChanged(doc, this.doc);
    this.doc = doc;

    if (!isPlaying || playbackSpeed <= 0) {
      this.stop();
      return;
    }

    const s = this.session;
    if (!s) {
      this.start(frame, fps, playbackSpeed);
      return;
    }
    if (s.speed !== playbackSpeed || s.fps !== fps) {
      this.start(this.clockFrame() ?? frame, fps, playbackSpeed);
      return;
    }
    if (contentChanged) {
      // 编辑后按新工程从当前听到的位置重新混音
      this.start(this.clockFrame() ?? frame, fps, playbackSpeed);
    }
  }

  /**
   * 当前听到的时间轴帧（已扣除输出延迟，与扬声器同步）。
   * 首块到达前返回起播帧（画面短暂停在起点等声音）；未在播放或音频被拦截时返回 null。
   */
  public clockFrame(): number | null {
    const s = this.session;
    const ctx = this.ctx;
    if (!s || !ctx || this.blocked) return null;
    if (s.t0 === null) {
      s.lastClock = s.startFrame;
      return s.startFrame;
    }
    const latency = ctx.outputLatency || ctx.baseLatency || 0;
    const heard = ctx.currentTime - latency - s.t0;
    const frame = s.startFrame + Math.max(0, heard) * s.fps * s.speed;
    // 不超过已排队音频的末尾（欠载时画面停在声音停下的位置），且单调不回退
    s.lastClock = Math.max(s.lastClock, Math.min(frame, s.scheduleFrame));
    return s.lastClock;
  }

  /** 左右声道当前的峰值与 RMS（线性幅度）；音频未初始化时返回 null */
  public levels(): { peak: [number, number]; rms: [number, number] } | null {
    if (!this.analysers || !this.meterBuf) return null;
    const out = this.analysers.map((a) => {
      a.getFloatTimeDomainData(this.meterBuf!);
      let peak = 0;
      let sum = 0;
      const buf = this.meterBuf!;
      for (let i = 0; i < buf.length; i += 1) {
        const v = Math.abs(buf[i]);
        if (v > peak) peak = v;
        sum += v * v;
      }
      return { peak, rms: Math.sqrt(sum / buf.length) };
    });
    return { peak: [out[0].peak, out[1].peak], rms: [out[0].rms, out[1].rms] };
  }

  public stop(): void {
    const s = this.session;
    if (!s) return;
    this.session = null;
    for (const src of s.sources) {
      try {
        src.stop();
      } catch {
        // 已结束
      }
      src.disconnect();
    }
    s.sources.clear();
    if (this.pumpTimer !== null) {
      window.clearInterval(this.pumpTimer);
      this.pumpTimer = null;
    }
  }

  public dispose(): void {
    this.stop();
    void this.ctx?.close();
    this.ctx = null;
    this.gain = null;
  }

  private ensureContext(): AudioContext {
    if (!this.ctx) {
      // 固定 48kHz 与 Rust 混音一致，避免浏览器侧重采样
      this.ctx = new AudioContext({ sampleRate: SAMPLE_RATE, latencyHint: "interactive" });
      this.gain = this.ctx.createGain();
      this.gain.connect(this.ctx.destination);
      this.bus = this.ctx.createGain();
      this.bus.connect(this.gain);
      const splitter = this.ctx.createChannelSplitter(2);
      this.bus.connect(splitter);
      const make = (ch: number) => {
        const a = this.ctx!.createAnalyser();
        a.fftSize = 2048;
        splitter.connect(a, ch);
        return a;
      };
      this.analysers = [make(0), make(1)];
      this.meterBuf = new Float32Array(2048);
    }
    return this.ctx;
  }

  private applyVolume(v: number): void {
    if (!this.gain || !this.ctx) return;
    const target = Math.max(0, Math.min(1, v));
    if (Math.abs(this.gain.gain.value - target) > 0.001) {
      this.gain.gain.setTargetAtTime(target, this.ctx.currentTime, 0.015);
    }
  }

  private start(frame: number, fps: number, speed: number): void {
    this.stop();
    const ctx = this.ensureContext();
    if (ctx.state !== "running") {
      void ctx.resume().catch(() => {});
    }
    this.sessionSeq += 1;
    this.session = {
      id: this.sessionSeq,
      startFrame: Math.max(0, Math.ceil(frame - 1e-6)),
      fps: Math.max(1, fps),
      speed,
      t0: null,
      requestFrame: Math.max(0, Math.ceil(frame - 1e-6)),
      scheduleFrame: Math.max(0, Math.ceil(frame - 1e-6)),
      nextWhen: 0,
      inFlight: 0,
      ready: new Map(),
      firstArrivalMs: null,
      lastClock: 0,
      startedAtMs: performance.now(),
      sources: new Set(),
    };
    this.pumpTimer = window.setInterval(() => this.pump(), 50);
    this.pump();
  }

  private pump(): void {
    const s = this.session;
    const ctx = this.ctx;
    const doc = this.doc;
    if (!s || !ctx || !doc) return;

    if (ctx.state !== "running") {
      if (!this.blocked && performance.now() - s.startedAtMs > BLOCKED_AFTER_MS) {
        this.blocked = true;
        this.onStateChange?.();
      }
      return;
    }
    if (this.blocked) {
      this.blocked = false;
      this.onStateChange?.();
    }

    while (s.inFlight < MAX_IN_FLIGHT) {
      // 已排队 + 在途的音频总时长足够时不再请求
      const queuedSec =
        s.t0 === null ? 0 : s.nextWhen - ctx.currentTime;
      const pendingSec = (s.requestFrame - s.scheduleFrame) / s.fps / s.speed;
      if (s.t0 !== null && queuedSec + pendingSec > SCHEDULE_AHEAD_SEC) return;
      // 首块要短（尽快出声）；首块未到时只发首块与紧随其后的一块
      const isFirst = s.requestFrame === s.startFrame;
      const chunkSec = isFirst ? FIRST_CHUNK_SEC : CHUNK_SEC;
      this.request(s, doc, Math.max(1, Math.round(chunkSec * s.fps)));
    }
  }

  private request(s: Session, doc: ProjectDoc, frameCount: number): void {
    const startFrame = s.requestFrame;
    s.requestFrame += frameCount;
    s.inFlight += 1;
    // 首个请求携带完整工程；并发的第二个请求可能先于首个落地，因此首块到达前也携带
    const docToSend = this.sentDoc === doc ? null : doc;
    const reqStart = performance.now();
    desktopBridge
      .mixPreviewAudio(docToSend, startFrame, frameCount)
      .then((pcm) => {
        playbackDiag.audioRequest(performance.now() - reqStart);
        if (this.session !== s || !pcm) return;
        this.sentDoc = doc;
        this.lastError = null;
        s.ready.set(startFrame, { pcm, frameCount });
        this.flushReady(s);
      })
      .catch((err) => {
        this.sentDoc = null;
        this.lastError = String(err);
        if (this.session === s) {
          // 该块失败：回退请求游标重试，避免队列永久断档
          s.requestFrame = Math.min(s.requestFrame, startFrame);
          for (const key of [...s.ready.keys()]) if (key > startFrame) s.ready.delete(key);
        }
        this.onStateChange?.();
      })
      .finally(() => {
        s.inFlight -= 1;
        if (this.session === s) this.pump();
      });
  }

  /** 按帧顺序把已到达的块排进播放队列 */
  private flushReady(s: Session): void {
    if (s.t0 === null) {
      // 起播：攒够 START_BUFFER_SEC 或等满 START_MAX_WAIT_MS 再开始，避免首块播完次块未到造成断音
      const now = performance.now();
      if (s.firstArrivalMs === null) s.firstArrivalMs = now;
      let buffered = 0;
      for (let f = s.scheduleFrame, c = s.ready.get(f); c; f += c.frameCount, c = s.ready.get(f)) {
        buffered += c.frameCount / s.fps / s.speed;
      }
      const waited = now - s.firstArrivalMs;
      if (buffered < START_BUFFER_SEC && waited < START_MAX_WAIT_MS) {
        window.setTimeout(() => {
          if (this.session === s && s.t0 === null) this.flushReady(s);
        }, START_MAX_WAIT_MS - waited + 1);
        return;
      }
    }
    for (;;) {
      const next = s.ready.get(s.scheduleFrame);
      if (!next) return;
      s.ready.delete(s.scheduleFrame);
      this.schedule(s, next.pcm);
      s.scheduleFrame += next.frameCount;
    }
  }

  private schedule(s: Session, pcm: Float32Array): void {
    const t0 = performance.now();
    try {
      this.scheduleInner(s, pcm);
    } finally {
      playbackDiag.measure("音频排队", performance.now() - t0);
    }
  }

  private scheduleInner(s: Session, pcm: Float32Array): void {
    const ctx = this.ctx;
    const gain = this.bus ?? this.gain;
    if (!ctx || !gain) return;
    const frames = Math.floor(pcm.length / 2);
    if (frames === 0) return;

    const buffer = ctx.createBuffer(2, frames, SAMPLE_RATE);
    const left = buffer.getChannelData(0);
    const right = buffer.getChannelData(1);
    for (let i = 0; i < frames; i += 1) {
      left[i] = pcm[i * 2];
      right[i] = pcm[i * 2 + 1];
    }

    const now = ctx.currentTime;
    if (s.t0 === null) {
      s.t0 = now + START_LEAD_SEC;
      s.nextWhen = s.t0;
    } else if (s.nextWhen < now + 0.005) {
      // 欠载：块到得太晚，整体后移排队起点，并同步平移时钟锚点，保证画面与实际听到的声音一致
      const shift = now + 0.02 - s.nextWhen;
      playbackDiag.audioUnderrun();
      s.t0 += shift;
      s.nextWhen += shift;
    }

    const src = ctx.createBufferSource();
    src.buffer = buffer;
    src.playbackRate.value = s.speed;
    src.connect(gain);
    src.start(s.nextWhen);
    s.sources.add(src);
    src.onended = () => {
      s.sources.delete(src);
      src.disconnect();
    };
    s.nextWhen += frames / SAMPLE_RATE / s.speed;
  }
}
