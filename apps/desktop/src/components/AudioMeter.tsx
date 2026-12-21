import { memo, useEffect, useRef } from "react";
import {
  initialPeakHold,
  isClipping,
  meterFraction,
  toDb,
  updatePeakHold,
  type PeakHoldState,
} from "../editor/meter";

interface AudioMeterProps {
  /** 读取左右声道当前峰值 / RMS（线性幅度） */
  getLevels: () => { peak: [number, number]; rms: [number, number] } | null;
  active: boolean;
}

/**
 * 预览电平表：左右声道 RMS 条 + 峰值保持线 + 削波灯（峰值 ≥ -0.3 dBFS 时亮 2 秒）。
 * 每帧直接改 DOM 样式，不触发 React 重渲染；不播放时停止刷新。
 */
export const AudioMeter = memo(function AudioMeter({ getLevels, active }: AudioMeterProps) {
  const barRefs = useRef<Array<HTMLDivElement | null>>([null, null]);
  const peakRefs = useRef<Array<HTMLDivElement | null>>([null, null]);
  const clipRef = useRef<HTMLSpanElement | null>(null);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const holds = useRef<PeakHoldState[]>([initialPeakHold(), initialPeakHold()]);

  useEffect(() => {
    const paint = (now: number, levels: ReturnType<typeof getLevels>) => {
      let clipping = false;
      let maxPeak = -Infinity;
      for (let ch = 0; ch < 2; ch += 1) {
        const rmsDb = levels ? toDb(levels.rms[ch]) : -Infinity;
        const peakDb = levels ? toDb(levels.peak[ch]) : -Infinity;
        holds.current[ch] = updatePeakHold(holds.current[ch], peakDb, now);
        maxPeak = Math.max(maxPeak, holds.current[ch].db);
        if (isClipping(holds.current[ch], now)) clipping = true;
        const bar = barRefs.current[ch];
        if (bar) bar.style.transform = `scaleX(${meterFraction(rmsDb)})`;
        const pk = peakRefs.current[ch];
        if (pk) pk.style.left = `${meterFraction(holds.current[ch].db) * 100}%`;
      }
      if (clipRef.current) clipRef.current.classList.toggle("on", clipping);
      if (rootRef.current) {
        rootRef.current.title = Number.isFinite(maxPeak)
          ? `峰值 ${maxPeak.toFixed(1)} dBFS（红灯 = 削波，导出可能爆音）`
          : "电平表（播放时显示时间轴混音电平）";
      }
    };
    if (!active) {
      holds.current = [initialPeakHold(), initialPeakHold()];
      paint(performance.now(), null);
      return;
    }
    let raf = 0;
    const loop = (now: number) => {
      paint(now, getLevels());
      raf = requestAnimationFrame(loop);
    };
    raf = requestAnimationFrame(loop);
    return () => cancelAnimationFrame(raf);
  }, [active, getLevels]);

  return (
    <div className="audio-meter" ref={rootRef}>
      {[0, 1].map((ch) => (
        <div key={ch} className="audio-meter-row">
          <div className="audio-meter-bar" ref={(el) => {
            barRefs.current[ch] = el;
          }} />
          <div className="audio-meter-peak" ref={(el) => {
            peakRefs.current[ch] = el;
          }} />
        </div>
      ))}
      <span className="audio-meter-clip" ref={clipRef} />
    </div>
  );
});
