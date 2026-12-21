/** 电平表：dBFS 换算、显示比例与峰值保持（纯函数，便于测试） */

export const METER_FLOOR_DB = -60;
/** 峰值达到这个电平视为削波（导出可能爆音） */
export const CLIP_DB = -0.3;
/** 峰值保持时长与之后的下落速度 */
export const PEAK_HOLD_MS = 1000;
export const PEAK_FALL_DB_PER_SEC = 20;
/** 削波灯保持时长 */
export const CLIP_HOLD_MS = 2000;

export function toDb(amplitude: number): number {
  return amplitude > 1e-6 ? 20 * Math.log10(amplitude) : -Infinity;
}

/** dB → 电平条长度（0~1），低于下限为 0 */
export function meterFraction(db: number, floor = METER_FLOOR_DB): number {
  if (!Number.isFinite(db) || db <= floor) return 0;
  return Math.min(1, (db - floor) / -floor);
}

export interface PeakHoldState {
  db: number;
  heldAt: number;
  clipAt: number;
}

export const initialPeakHold = (): PeakHoldState => ({ db: -Infinity, heldAt: 0, clipAt: -Infinity });

/** 更新峰值保持：新峰值更高则刷新；保持期过后按固定速度下落；超过削波线点亮削波灯 */
export function updatePeakHold(state: PeakHoldState, peakDb: number, now: number): PeakHoldState {
  let { db, heldAt, clipAt } = state;
  if (peakDb >= db) {
    db = peakDb;
    heldAt = now;
  } else if (now - heldAt > PEAK_HOLD_MS) {
    db = Math.max(peakDb, db - (PEAK_FALL_DB_PER_SEC * (now - heldAt - PEAK_HOLD_MS)) / 1000);
  }
  if (peakDb >= CLIP_DB) clipAt = now;
  return { db, heldAt, clipAt };
}

export const isClipping = (state: PeakHoldState, now: number) => now - state.clipAt < CLIP_HOLD_MS;

/** 一段采样的峰值与 RMS */
export function measure(samples: Float32Array): { peak: number; rms: number } {
  let peak = 0;
  let sum = 0;
  for (let i = 0; i < samples.length; i += 1) {
    const v = Math.abs(samples[i]);
    if (v > peak) peak = v;
    sum += v * v;
  }
  return { peak, rms: samples.length ? Math.sqrt(sum / samples.length) : 0 };
}
