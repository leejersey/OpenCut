import assert from "node:assert/strict";
import test from "node:test";
import {
  rangeIntersects,
  rulerStepSec,
  visibleFrameRange,
  waveformBars,
  waveformBucketsFor,
} from "./timelineView.ts";

test("visible range covers the viewport plus overscan on both sides", () => {
  // 每帧 2px，滚动到 2000px，视口 1000px → 可见 1000..1500 帧，左右各多一屏 500 帧
  const r = visibleFrameRange(2000, 1000, 2);
  assert.deepEqual(r, { from: 500, to: 2000 });
  assert.deepEqual(visibleFrameRange(0, 1000, 2), { from: 0, to: 1000 });
  assert.ok(rangeIntersects(400, 600, r));
  assert.ok(!rangeIntersects(0, 500, r), "结尾恰好在可见起点：不可见");
  assert.ok(!rangeIntersects(2000, 2100, r));
});

test("waveform bars are sliced to the clip's source range", () => {
  // 10 秒素材，每秒 1 个峰值：第 i 秒的峰值为 i/10
  const data = { peaks: Array.from({ length: 10 }, (_, i) => i / 10), durationSec: 10 };
  assert.deepEqual(waveformBars(data, 3, 6, 100), [0.3, 0.4, 0.5], "只取 3..6 秒，不会把整段素材压进片段");
  // 柱数受限时按最大值合并
  assert.deepEqual(waveformBars(data, 0, 10, 5), [0.1, 0.3, 0.5, 0.7, 0.9]);
  assert.deepEqual(waveformBars(data, 6, 6, 10), []);
  assert.deepEqual(waveformBars({ peaks: [], durationSec: 10 }, 0, 1, 10), []);
});

test("waveform density and ruler steps scale sensibly", () => {
  assert.equal(waveformBucketsFor(60), 1500);
  assert.equal(waveformBucketsFor(1), 64);
  assert.equal(waveformBucketsFor(4 * 3600), 120_000);
  assert.equal(rulerStepSec(240), 1);
  assert.equal(rulerStepSec(18), 5);
  assert.equal(rulerStepSec(1), 60);
});
