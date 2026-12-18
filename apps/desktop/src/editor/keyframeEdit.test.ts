import assert from "node:assert/strict";
import test from "node:test";
import { buildClipFromAsset } from "./commands.ts";
import {
  adjacentKeyframe,
  clearPropAnimation,
  cubicBezierEase,
  evalFilters,
  evalTransform,
  isAnimated,
  keyframeAt,
  keyframeFrames,
  moveKeyframeFrames,
  moveKeyframesAt,
  parseCubicBezier,
  setKeyframeEasing,
  setPropValue,
  toggleKeyframe,
  valueAt,
} from "./keyframes.ts";
import { createLocalProjectDoc, type TimelineItem } from "./types.ts";

function clip(): TimelineItem {
  return buildClipFromAsset(
    createLocalProjectDoc("关键帧"),
    { id: "v", kind: "video", name: "v.mp4", src: "/v.mp4", durationSec: 3 },
    { trackId: "V1", startFrame: 0 }
  );
}

test("static edits stay static until the first keyframe", () => {
  let it = clip();
  it = setPropValue(it, "x", 20, 10);
  assert.equal(it.transform.x, 20);
  assert.ok(!isAnimated(it, "x"));
  it = setPropValue(it, "scale", 1.5, 10);
  assert.equal(it.transform.scaleX, 1.5);
  assert.equal(it.transform.scaleY, 1.5);
  it = setPropValue(it, "volume", 0.3, 10);
  assert.equal(it.volume, 0.3);
  it = setPropValue(it, "brightness", 1.4, 10);
  assert.equal(it.filters.brightness, 1.4);
});

test("toggle keyframe, auto-key edits and interpolation", () => {
  let it = clip();
  it = toggleKeyframe(it, "x", 0);
  assert.ok(isAnimated(it, "x"));
  it = setPropValue(it, "x", 40, 30);
  assert.equal(keyframeAt(it, "x", 30)?.value, 40);
  assert.equal(valueAt(it, "x", 15), 20, "缓入缓出在中点为一半");
  it = setPropValue(it, "x", 50, 30);
  assert.equal((it.transform.keyframes ?? []).filter((k) => k.prop === "x").length, 2);
  assert.equal(evalTransform(it.transform, 30).x, 50);

  it = setKeyframeEasing(it, "x", 0, "hold");
  assert.equal(valueAt(it, "x", 29), 0, "定格：到下一个关键帧前保持不变");

  it = toggleKeyframe(it, "x", 30);
  it = toggleKeyframe(it, "x", 0);
  assert.ok(!isAnimated(it, "x"));
  assert.equal(it.transform.x, 0);
});

test("color and volume keyframes", () => {
  let it = clip();
  it = toggleKeyframe(it, "brightness", 0); // 1.0
  it = setPropValue(it, "brightness", 2, 20);
  assert.equal(evalFilters(it, 10).brightness, 1.5);
  assert.equal(evalFilters(it, 10).contrast, it.filters.contrast, "没有关键帧的调色属性不变");
  it = toggleKeyframe(it, "volume", 0);
  it = setPropValue(it, "volume", 0, 30);
  assert.ok(valueAt(it, "volume", 15) > 0.4 && valueAt(it, "volume", 15) < 0.6);
  // 清除音量动画：保留当前值作为静态音量
  it = clearPropAnimation(it, "volume", 30);
  assert.equal(it.volume, 0);
  assert.ok(isAnimated(it, "brightness"));
});

test("custom cubic-bezier easing", () => {
  assert.deepEqual(parseCubicBezier("cubic-bezier(0.42, 0, 0.58, 1)"), [0.42, 0, 0.58, 1]);
  assert.equal(parseCubicBezier("cubic-bezier(1,2)"), null);
  assert.ok(Math.abs(cubicBezierEase([0, 0, 1, 1], 0.3) - 0.3) < 1e-3);
  let it = clip();
  it = toggleKeyframe(it, "opacity", 0);
  it = setPropValue(it, "opacity", 0, 30);
  it = setKeyframeEasing(it, "opacity", 0, "cubic-bezier(0.42,0,1,1)");
  assert.ok(valueAt(it, "opacity", 7) > 0.9, "缓入：开头变化慢");
});

test("navigation, clearing and moving keyframes on the timeline", () => {
  let it = clip();
  it = toggleKeyframe(it, "x", 0);
  it = setPropValue(it, "x", 30, 60);
  it = toggleKeyframe(it, "opacity", 30);
  assert.deepEqual(keyframeFrames(it.transform), [0, 30, 60]);
  assert.equal(adjacentKeyframe(it, 10, 1), 30);
  assert.equal(adjacentKeyframe(it, 10, 1, "x"), 60);
  assert.equal(adjacentKeyframe(it, 0, -1), null);

  let t = moveKeyframesAt(it.transform, 60, 45, 90);
  assert.equal(t.keyframes?.find((k) => k.prop === "x" && k.frame === 45)?.value, 30);
  // 多选批量移动：保持间隔，整体受片段范围约束
  const moved = moveKeyframeFrames(t, [30, 45], 100, 90);
  assert.equal(moved.delta, 44, "最右边的关键帧最多到第 89 帧");
  assert.deepEqual(keyframeFrames(moved.transform), [0, 74, 89]);
  t = moveKeyframeFrames(moved.transform, [74, 89], -200, 90).transform;
  assert.deepEqual(keyframeFrames(t), [0, 15], "整体左移到头：第 74 帧那组盖住第 0 帧的同属性关键帧");

  it = clearPropAnimation(it, "x", 0);
  assert.ok(!isAnimated(it, "x") && isAnimated(it, "opacity"));
});
