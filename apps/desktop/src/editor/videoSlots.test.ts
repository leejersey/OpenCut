import assert from "node:assert/strict";
import test from "node:test";
import { buildClipFromAsset } from "./commands.ts";
import { clampToPicture, planTrackSlots, prerollTarget, SLOTS_PER_TRACK, PAUSED_SEEK_TOLERANCE_SEC, pausedSourceSec } from "./videoSlots.ts";
import { createLocalProjectDoc, type TimelineItem } from "./types.ts";

const doc = createLocalProjectDoc("槽位");
const clip = (id: string, start: number, dur: number, src: number): TimelineItem => ({
  ...buildClipFromAsset(doc, { id: "talk", kind: "video", name: "t.mp4", src: "/t.mp4", durationSec: 1800 }, { trackId: "V1" }),
  id,
  startFrame: start,
  durationInFrames: dur,
  srcInFrame: src,
});

// 跳剪口播：每段 1 秒（30 帧），源上每段之间删掉了 1 秒
const jumpCuts = Array.from({ length: 8 }, (_, i) => clip(`c${i}`, i * 30, 30, i * 60));

test("active plus the next two jump-cut clips each get a slot", () => {
  const slots = planTrackSlots(jumpCuts, 10, 30, [null, null, null]);
  assert.equal(slots.length, SLOTS_PER_TRACK);
  assert.deepEqual(slots.map((s) => s && `${s.clipId}:${s.mode}`), ["c0:active", "c1:preroll", "c2:preroll"]);
});

test("crossing a cut flips the preroll slot to active without moving clips", () => {
  const before = planTrackSlots(jumpCuts, 29, 30, [null, null, null]);
  const ids = before.map((s) => s?.clipId ?? null);
  const after = planTrackSlots(jumpCuts, 30, 30, ids);
  // c1 留在原槽直接转为当前（不换槽、不 seek）；c0 刚下场，它的槽先不动（立刻换素材会闪一帧黑）
  const show = (slots: typeof after) => slots.map((s) => s && `${s.clipId}:${s.mode}`);
  assert.deepEqual(show(after), ["c0:idle", "c1:active", "c2:preroll"]);
  const ids2 = after.map((s) => s?.clipId ?? null);
  assert.deepEqual(planTrackSlots(jumpCuts, 35, 30, ids2), after, "保留期内槽位稳定不变");
  // 0.2 秒后装下一个片段 c3，离它开始还有 1.8 秒，足够预跑
  assert.deepEqual(show(planTrackSlots(jumpCuts, 36, 30, ids2)), ["c3:preroll", "c1:active", "c2:preroll"]);
  // 跳到没有预备好的片段时，当前片段不等保留期
  assert.equal(planTrackSlots(jumpCuts, 151, 30, ["c4", "c2", "c3"]).filter((s) => s?.mode === "active")[0]?.clipId, "c5");
});

test("in-place continuous splits reuse the same slot and need no preroll", () => {
  // a | b 在源上连续（原地切分），c 是跳剪
  const a = clip("a", 0, 30, 0);
  const b = clip("b", 30, 30, 30);
  const c = clip("c", 60, 30, 200);
  const first = planTrackSlots([a, b, c], 10, 30, [null, null, null]);
  assert.deepEqual(first.map((s) => s && `${s.clipId}:${s.mode}`), ["a:active", "c:preroll", null], "b 不占槽");
  const second = planTrackSlots([a, b, c], 30, 30, first.map((s) => s?.clipId ?? null));
  assert.equal(second[0]?.clipId, "b", "b 沿用 a 的槽");
  assert.equal(second[0]?.mode, "active");
  assert.equal(second[1]?.clipId, "c");
});

test("preroll runs only within the lead window and lands on the in-point at the cut", () => {
  const c = clip("x", 300, 30, 900); // 10 秒处开始，源入点 30 秒
  const far = prerollTarget(c, 240, 30, 1);
  assert.equal(far.running, false);
  assert.ok(Math.abs(far.startSec - 29) < 1e-9, "起跑位置在入点前 1 秒");
  const near = prerollTarget(c, 285, 30, 1); // 切点前 0.5 秒
  assert.equal(near.running, true);
  assert.ok(Math.abs(near.sec - 29.5) < 1e-9);
  const atCut = prerollTarget(c, 300, 30, 1);
  assert.ok(Math.abs(atCut.sec - 30) < 1e-9, "切点时恰好在入点");
  // 入点前没有足够素材：等到虚拟位置 ≥ 0 才开始跑
  const early = prerollTarget(clip("y", 300, 30, 6), 285, 30, 1);
  assert.equal(early.running, false);
});

test("video never seeks to before its first picture", () => {
  assert.equal(clampToPicture(0, 0.066, 100), 0.067);
  assert.equal(clampToPicture(0, 0, 100), 0);
  assert.equal(clampToPicture(0.5, 0.066, 100), 0.5);
  assert.equal(clampToPicture(120, 0.066, 100), 100);
});

test("停住时定位到帧的中间：取到的帧与导出相同，相邻帧一定会重新定位", () => {
  const fps = 30;
  for (let n = 0; n < 2000; n += 1) {
    // 浏览器显示时间不晚于定位点的最后一帧
    assert.equal(Math.floor(pausedSourceSec(n, fps) * fps), n);
    // 倍速 / 曲线产生的小数位置按最近的帧取（与导出解码器一致）
    assert.equal(Math.floor(pausedSourceSec(n + 0.3, fps) * fps), n);
    assert.equal(Math.floor(pausedSourceSec(n + 0.6, fps) * fps), n + 1);
  }
  assert.ok(pausedSourceSec(11, 120) - pausedSourceSec(10, 120) > PAUSED_SEEK_TOLERANCE_SEC);
});
