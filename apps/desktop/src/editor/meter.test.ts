import assert from "node:assert/strict";
import test from "node:test";
import { initialPeakHold, isClipping, measure, meterFraction, toDb, updatePeakHold } from "./meter.ts";

test("dB conversion, meter fraction and measurement", () => {
  assert.equal(toDb(1), 0);
  assert.ok(Math.abs(toDb(0.5) + 6.0206) < 1e-3);
  assert.equal(toDb(0), -Infinity);
  assert.equal(meterFraction(0), 1);
  assert.equal(meterFraction(-30), 0.5);
  assert.equal(meterFraction(-80), 0);
  const m = measure(new Float32Array([0.5, -0.5, 0.5, -0.5]));
  assert.equal(m.peak, 0.5);
  assert.equal(m.rms, 0.5);
});

test("peak hold holds, then falls; clip light latches for 2s", () => {
  let s = initialPeakHold();
  s = updatePeakHold(s, -6, 0);
  s = updatePeakHold(s, -20, 500);
  assert.equal(s.db, -6, "保持期内不下落");
  s = updatePeakHold(s, -20, 1500);
  assert.ok(Math.abs(s.db - -16) < 1e-9, "保持 1 秒后按 20dB/s 下落");
  s = updatePeakHold(s, -40, 5000);
  assert.equal(s.db, -40, "不低于当前峰值");
  assert.ok(!isClipping(s, 5000));
  s = updatePeakHold(s, -0.1, 6000);
  assert.ok(isClipping(s, 7500));
  assert.ok(!isClipping(s, 8100));
});
