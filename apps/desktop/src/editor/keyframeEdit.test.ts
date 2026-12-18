import assert from "node:assert/strict";
import test from "node:test";
import {
  adjacentKeyframe,
  clearPropAnimation,
  evalTransform,
  isAnimated,
  keyframeAt,
  keyframeFrames,
  moveKeyframesAt,
  setKeyframeEasing,
  setPropValue,
  toggleKeyframe,
  valueAt,
} from "./keyframes.ts";
import { defaultClipTransform } from "./types.ts";

test("static edits stay static until the first keyframe", () => {
  let t = defaultClipTransform();
  t = setPropValue(t, "x", 20, 10);
  assert.equal(t.x, 20);
  assert.ok(!isAnimated(t, "x"));
  t = setPropValue(t, "scale", 1.5, 10);
  assert.equal(t.scaleX, 1.5);
  assert.equal(t.scaleY, 1.5);
});

test("toggle keyframe, auto-key edits and interpolation", () => {
  let t = defaultClipTransform();
  t = toggleKeyframe(t, "x", 0); // 第 0 帧以当前值 0 打点
  assert.ok(isAnimated(t, "x"));
  t = setPropValue(t, "x", 40, 30); // 已有动画：第 30 帧自动打点
  assert.equal(keyframeAt(t, "x", 30)?.value, 40);
  assert.equal(valueAt(t, "x", 15), 20, "缓入缓出在中点为一半");
  t = setPropValue(t, "x", 50, 30); // 同一帧再改：更新而不是新增
  assert.equal((t.keyframes ?? []).filter((k) => k.prop === "x").length, 2);
  assert.equal(evalTransform(t, 30).x, 50);

  t = setKeyframeEasing(t, "x", 0, "hold");
  assert.equal(valueAt(t, "x", 29), 0, "定格：到下一个关键帧前保持不变");

  // 删掉最后一个关键帧时保留当前值，画面不跳
  t = toggleKeyframe(t, "x", 30);
  t = toggleKeyframe(t, "x", 0);
  assert.ok(!isAnimated(t, "x"));
  assert.equal(t.x, 0);
});

test("navigation, clearing and moving keyframes on the timeline", () => {
  let t = defaultClipTransform();
  t = toggleKeyframe(t, "x", 0);
  t = setPropValue(t, "x", 30, 60);
  t = toggleKeyframe(t, "opacity", 30);
  assert.deepEqual(keyframeFrames(t), [0, 30, 60]);
  assert.equal(adjacentKeyframe(t, 10, 1), 30);
  assert.equal(adjacentKeyframe(t, 10, 1, "x"), 60);
  assert.equal(adjacentKeyframe(t, 0, -1), null);

  t = moveKeyframesAt(t, 60, 45, 90);
  assert.equal(keyframeAt(t, "x", 45)?.value, 30);
  assert.equal(keyframeAt(t, "x", 60), undefined);
  t = moveKeyframesAt(t, 45, 500, 90);
  assert.equal(keyframeAt(t, "x", 89)?.value, 30, "不能拖出片段");
  // 移到已有同属性关键帧的位置时覆盖它
  t = moveKeyframesAt(t, 89, 0, 90);
  assert.equal((t.keyframes ?? []).filter((k) => k.prop === "x").length, 1);

  t = clearPropAnimation(t, "x", 0);
  assert.ok(!isAnimated(t, "x") && isAnimated(t, "opacity"));
  assert.equal(t.x, 30, "清除动画时保留当前值");
});
