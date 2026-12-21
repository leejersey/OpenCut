import assert from "node:assert/strict";
import test from "node:test";
import { makeDraft } from "./commands.ts";
import { rateAt, srcLength, srcOffset } from "./speedCurve.ts";
import { createLocalProjectDoc, getActiveTimeline, type MediaAsset } from "./types.ts";

const talk: MediaAsset = { id: "talk", kind: "video", name: "t.mp4", src: "/t.mp4", durationSec: 60 };

function setup() {
  const draft = makeDraft(createLocalProjectDoc("曲线变速"));
  draft.dispatch({ type: "tl.setMagnetic", enabled: false });
  const v = draft.addAssetToTimeline(talk, { trackId: "V1", startFrame: 0 });
  draft.dispatch({ type: "item.update", itemId: v.id, patch: { durationInFrames: 300, srcInFrame: 100 } });
  const b = draft.addAssetToTimeline(talk, { trackId: "V1", startFrame: 300 });
  draft.dispatch({ type: "item.update", itemId: b.id, patch: { durationInFrames: 60, srcInFrame: 900 } });
  draft.dispatch({ type: "tl.setMagnetic", enabled: true });
  const get = (id: string) => getActiveTimeline(draft.doc).items.find((i) => i.id === id)!;
  return { draft, v: v.id, b: b.id, get };
}

test("applying a curve keeps the source range and re-times the clip; magnetism follows", () => {
  const { draft, v, b, get } = setup();
  draft.dispatch({ type: "item.detachAudio", itemIds: [v] });
  draft.dispatch({ type: "item.setSpeedCurve", itemId: v, curve: "bullet" });
  const clip = get(v);
  assert.ok(Math.abs(srcLength(clip) - 300) < 2, `源内容不变：${srcLength(clip)}`);
  assert.ok(clip.durationInFrames > 300, "子弹时间整体变慢：片段变长");
  assert.ok(rateAt(clip, clip.durationInFrames / 2) < 0.3, "中段慢放");
  assert.ok(rateAt(clip, 0) > 1, "开头快");
  assert.equal(get(b).startFrame, clip.durationInFrames, "主轨磁吸顺延后面的片段");
  const audio = get(`${v}_a`);
  assert.equal(audio.durationInFrames, clip.durationInFrames, "关联音频一起套用");
  assert.ok((audio.transform.keyframes ?? []).some((k) => k.prop === "speed"));

  draft.dispatch({ type: "item.setSpeedCurve", itemId: v, curve: null });
  assert.ok(Math.abs(get(v).durationInFrames - 300) <= 1, "清除曲线恢复匀速与原时长（取整误差 ±1 帧）");
  assert.ok(!(get(v).transform.keyframes ?? []).some((k) => k.prop === "speed"));
});

test("splitting a curved clip continues the source and the speed seamlessly", () => {
  const { draft, v, get } = setup();
  draft.dispatch({ type: "item.setSpeedCurve", itemId: v, curve: "ease-in" });
  const before = get(v);
  const cut = Math.round(before.durationInFrames / 3);
  const expectedSrc = before.srcInFrame + srcOffset(before, cut);
  const rateAtCut = rateAt(before, cut);
  draft.dispatch({ type: "item.split", itemId: v, splitFrame: cut, rightItemId: "r" });
  const right = get("r");
  assert.ok(Math.abs(right.srcInFrame - expectedSrc) <= 1, "右半段入点按曲线积分");
  assert.ok(Math.abs(rateAt(right, 0) - rateAtCut) < 0.05, "切点两侧速度连续");
  assert.ok(Math.abs(srcLength(get(v)) + srcLength(right) - srcLength(before)) < 2, "两段合起来源内容不变");
});
