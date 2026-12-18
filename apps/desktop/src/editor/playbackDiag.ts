/**
 * 播放诊断：播放时逐秒统计可能造成卡顿的事件，用于定位根因（而不是猜）。
 *
 * - 视频跟随：播放中的 seek 次数、倍速调整次数、视频与声音时钟的偏差
 * - 解码 / 缓冲：<video> waiting / stalled 事件、丢帧（getVideoPlaybackQuality）
 * - 主线程：rAF 帧间隔 > 50ms 的次数与最大间隔、React 渲染耗时
 * - 声音：混音请求耗时、欠载（块到晚了）次数
 * - wgpu 叠加层：每帧渲染往返耗时
 */

export interface DiagSecond {
  /** 第几秒（自开始播放） */
  t: number;
  playheadFrame: number;
  seeks: number;
  rateChanges: number;
  /** 视频相对声音时钟的偏差（秒）：最大绝对值与平均值 */
  driftMax: number;
  driftAvg: number;
  /** 带符号的平均偏差：正数 = 视频落后于声音 */
  driftSigned: number;
  waiting: number;
  droppedFrames: number;
  decodedFrames: number;
  rafFrames: number;
  /** rAF 间隔超过 50ms 的次数 / 最大间隔 ms */
  longFrames: number;
  maxFrameGapMs: number;
  renders: number;
  renderMsMax: number;
  renderMsTotal: number;
  audioRequests: number;
  audioMsMax: number;
  audioUnderruns: number;
  gpuFrames: number;
  gpuMsMax: number;
  /** 各类重活的最大耗时（ms）：用于归因主线程卡顿 */
  heavy: Record<string, number>;
  notes: string[];
}

function emptySecond(t: number): DiagSecond {
  return {
    t,
    playheadFrame: 0,
    seeks: 0,
    rateChanges: 0,
    driftMax: 0,
    driftAvg: 0,
    driftSigned: 0,
    waiting: 0,
    droppedFrames: 0,
    decodedFrames: 0,
    rafFrames: 0,
    longFrames: 0,
    maxFrameGapMs: 0,
    renders: 0,
    renderMsMax: 0,
    renderMsTotal: 0,
    audioRequests: 0,
    audioMsMax: 0,
    audioUnderruns: 0,
    gpuFrames: 0,
    gpuMsMax: 0,
    heavy: {},
    notes: [],
  };
}

class PlaybackDiag {
  enabled = false;
  private seconds: DiagSecond[] = [];
  private cur: DiagSecond | null = null;
  private startMs = 0;
  private driftSum = 0;
  private driftSignedSum = 0;
  private driftN = 0;
  private lastRafMs = 0;
  private qualityBase = new Map<HTMLVideoElement, { dropped: number; total: number }>();

  /** 开始一段播放的统计 */
  begin(): void {
    if (!this.enabled) return;
    this.seconds = [];
    this.startMs = performance.now();
    this.cur = emptySecond(0);
    this.driftSum = 0;
    this.driftN = 0;
    this.lastRafMs = 0;
    this.qualityBase.clear();
    this.cutDrifts = [];
  }

  private bucket(): DiagSecond | null {
    if (!this.enabled || !this.cur) return null;
    const t = Math.floor((performance.now() - this.startMs) / 1000);
    if (t !== this.cur.t) {
      this.cur.driftAvg = this.driftN ? this.driftSum / this.driftN : 0;
      this.cur.driftSigned = this.driftN ? this.driftSignedSum / this.driftN : 0;
      this.seconds.push(this.cur);
      this.cur = emptySecond(t);
      this.driftSum = 0;
      this.driftSignedSum = 0;
      this.driftN = 0;
    }
    return this.cur;
  }

  seek(note?: string): void {
    const b = this.bucket();
    if (!b) return;
    b.seeks += 1;
    if (note && b.notes.length < 6) b.notes.push(note);
  }

  rateChange(): void {
    const b = this.bucket();
    if (b) b.rateChanges += 1;
  }

  drift(sec: number): void {
    const b = this.bucket();
    if (!b) return;
    b.driftMax = Math.max(b.driftMax, Math.abs(sec));
    this.driftSum += Math.abs(sec);
    this.driftSignedSum += sec;
    this.driftN += 1;
  }

  waiting(): void {
    const b = this.bucket();
    if (b) b.waiting += 1;
  }

  /** 播放循环每个 rAF 调用 */
  raf(now: number, playheadFrame: number): void {
    const b = this.bucket();
    if (!b) return;
    b.rafFrames += 1;
    b.playheadFrame = playheadFrame;
    if (this.lastRafMs > 0) {
      const gap = now - this.lastRafMs;
      b.maxFrameGapMs = Math.max(b.maxFrameGapMs, gap);
      if (gap > 50) b.longFrames += 1;
    }
    this.lastRafMs = now;
  }

  render(ms: number): void {
    const b = this.bucket();
    if (!b) return;
    b.renders += 1;
    b.renderMsMax = Math.max(b.renderMsMax, ms);
    b.renderMsTotal += ms;
  }

  audioRequest(ms: number): void {
    const b = this.bucket();
    if (!b) return;
    b.audioRequests += 1;
    b.audioMsMax = Math.max(b.audioMsMax, ms);
  }

  audioUnderrun(): void {
    const b = this.bucket();
    if (b) b.audioUnderruns += 1;
  }

  gpuFrame(ms: number): void {
    const b = this.bucket();
    if (!b) return;
    b.gpuFrames += 1;
    b.gpuMsMax = Math.max(b.gpuMsMax, ms);
  }

  /** 采样视频丢帧（每秒调用） */
  sampleVideo(els: HTMLVideoElement[]): void {
    const b = this.bucket();
    if (!b) return;
    for (const el of els) {
      const q = typeof el.getVideoPlaybackQuality === "function" ? el.getVideoPlaybackQuality() : null;
      if (!q) continue;
      // 槽位切换后从暂停中恢复的元素也计入（每个元素各自累计差值）
      const base = this.qualityBase.get(el);
      if (base) {
        b.droppedFrames += Math.max(0, q.droppedVideoFrames - base.dropped);
        b.decodedFrames += Math.max(0, q.totalVideoFrames - base.total);
      }
      this.qualityBase.set(el, { dropped: q.droppedVideoFrames, total: q.totalVideoFrames });
    }
  }

  /** 记录一次可能阻塞主线程的操作耗时（只保留每秒最大值） */
  measure(label: string, ms: number): void {
    const b = this.bucket();
    if (!b) return;
    b.heavy[label] = Math.max(b.heavy[label] ?? 0, Math.round(ms * 10) / 10);
  }

  note(text: string): void {
    const b = this.bucket();
    if (b && b.notes.length < 6) b.notes.push(text);
  }

  /** 切点激活时新片段视频相对声音的偏差（正数 = 视频落后） */
  private cutDrifts: Array<{ drift: number; prerolled: boolean }> = [];

  cutDrift(sec: number, prerolled: boolean): void {
    if (!this.enabled || !this.cur) return;
    this.cutDrifts.push({ drift: Math.round(sec * 1000) / 1000, prerolled });
  }

  /** 结束并返回报告 */
  end(): { seconds: DiagSecond[]; summary: Record<string, number>; cutDrifts?: Array<{ drift: number; prerolled: boolean }> } | null {
    if (!this.enabled || !this.cur) return null;
    this.cur.driftAvg = this.driftN ? this.driftSum / this.driftN : 0;
    this.seconds.push(this.cur);
    this.cur = null;
    const sum = (k: keyof DiagSecond) => this.seconds.reduce((a, s) => a + (s[k] as number), 0);
    const max = (k: keyof DiagSecond) => this.seconds.reduce((a, s) => Math.max(a, s[k] as number), 0);
    return {
      seconds: this.seconds,
      summary: {
        durationSec: this.seconds.length,
        seeks: sum("seeks"),
        rateChanges: sum("rateChanges"),
        driftMax: max("driftMax"),
        waiting: sum("waiting"),
        droppedFrames: sum("droppedFrames"),
        decodedFrames: sum("decodedFrames"),
        longFrames: sum("longFrames"),
        maxFrameGapMs: max("maxFrameGapMs"),
        renders: sum("renders"),
        renderMsMax: max("renderMsMax"),
        renderMsAvg: sum("renders") ? sum("renderMsTotal") / sum("renders") : 0,
        audioUnderruns: sum("audioUnderruns"),
        audioMsMax: max("audioMsMax"),
        gpuFrames: sum("gpuFrames"),
        gpuMsMax: max("gpuMsMax"),
        cuts: this.cutDrifts.length,
        cutsPrerolled: this.cutDrifts.filter((c) => c.prerolled).length,
        cutDriftAvg: this.cutDrifts.length
          ? this.cutDrifts.reduce((a, c) => a + Math.abs(c.drift), 0) / this.cutDrifts.length
          : 0,
        cutDriftMax: this.cutDrifts.reduce((a, c) => Math.max(a, Math.abs(c.drift)), 0),
      },
      cutDrifts: this.cutDrifts,
    } as { seconds: DiagSecond[]; summary: Record<string, number>; cutDrifts?: Array<{ drift: number; prerolled: boolean }> };
  }
}

export const playbackDiag = new PlaybackDiag();
