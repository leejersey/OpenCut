import { useEffect, type MutableRefObject } from "react";
import { playbackDiag } from "./playbackDiag";
import { getTimelineEndFrame, type Timeline } from "./types";

export interface PlaybackClockOptions {
  isPlaying: boolean;
  playbackSpeed: number;
  timeline: Timeline;
  /** 声音主时钟（PreviewStage 提供）：返回当前听到的时间轴帧 */
  masterClockRef: MutableRefObject<(() => number | null) | null>;
  playheadFrameRef: MutableRefObject<number>;
  setPlayheadFrame: (frame: number) => void;
  setIsPlaying: (playing: boolean) => void;
  setPlaybackSpeed: (speed: number) => void;
}

/** 播放时推进播放头（App 与预览画面回归测试共用） */
export function usePlaybackClock({
  isPlaying,
  playbackSpeed,
  timeline,
  masterClockRef,
  playheadFrameRef,
  setPlayheadFrame,
  setIsPlaying,
  setPlaybackSpeed,
}: PlaybackClockOptions): void {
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
}
