import assert from "node:assert/strict";
import test from "node:test";
import { copyItems } from "./clipboard.ts";
import { makeDraft } from "./commands.ts";
import { createLocalProjectDoc, getActiveTimeline, type MediaAsset, type ProjectDoc } from "./types.ts";

const talk: MediaAsset = {
  id: "talk",
  kind: "video",
  name: "talk.mp4",
  src: "/tmp/talk.mp4",
  originalFilePath: "/tmp/talk.mp4",
  durationSec: 30,
  width: 1920,
  height: 1080,
  fps: 30,
};

/** 主轨 V1：a [0,300) 源 0-300，b [300,600) 源 300-600 */
function setup(detach = true) {
  const draft = makeDraft(createLocalProjectDoc("关联片段"));
  draft.dispatch({ type: "tl.setMagnetic", enabled: false });
  const a = draft.addAssetToTimeline(talk, { trackId: "V1", startFrame: 0 });
  // 先裁短再放下一段，不压住前一段
  draft.dispatch({ type: "item.update", itemId: a.id, patch: { durationInFrames: 300, srcInFrame: 0 } });
  const b = draft.addAssetToTimeline(talk, { trackId: "V1", startFrame: 300 });
  draft.dispatch({ type: "item.update", itemId: b.id, patch: { durationInFrames: 300, srcInFrame: 300 } });
  draft.dispatch({ type: "tl.setMagnetic", enabled: true });
  if (detach) draft.dispatch({ type: "item.detachAudio", itemIds: [a.id, b.id] });
  return { draft, a: a.id, b: b.id, aa: `${a.id}_a`, ba: `${b.id}_a` };
}

const get = (doc: ProjectDoc, id: string) => {
  const it = getActiveTimeline(doc).items.find((i) => i.id === id);
  assert.ok(it, `missing ${id}`);
  return it;
};
const span = (doc: ProjectDoc, id: string) => {
  const it = get(doc, id);
  return [it.startFrame, it.startFrame + it.durationInFrames, it.srcInFrame];
};
const has = (doc: ProjectDoc, id: string) => getActiveTimeline(doc).items.some((i) => i.id === id);

test("detaching audio creates aligned, linked audio and mutes the video", () => {
  const { draft, a, aa, ba } = setup();
  const v = get(draft.doc, a);
  const au = get(draft.doc, aa);
  assert.equal(v.audioDetached, true);
  assert.equal(au.kind, "audio");
  assert.equal(au.trackId, "A1");
  assert.equal(au.linkGroup, v.linkGroup);
  assert.deepEqual(span(draft.doc, aa), [0, 300, 0]);
  assert.deepEqual(span(draft.doc, ba), [300, 600, 300]);

  draft.dispatch({ type: "select", itemIds: [a] });
  assert.deepEqual(getActiveTimeline(draft.doc).selectedIds, [a, aa], "选中视频连带选中其音频");
  draft.dispatch({ type: "select", itemIds: [a], solo: true });
  assert.deepEqual(getActiveTimeline(draft.doc).selectedIds, [a], "⌥ 点击只选当前片段");
});

test("linked audio moves with its video, including magnetic reorder", () => {
  const { draft, a, b, aa, ba } = setup();
  draft.dispatch({ type: "item.move", itemId: a, startFrame: 600 });
  assert.deepEqual(span(draft.doc, b), [0, 300, 300]);
  assert.deepEqual(span(draft.doc, a), [300, 600, 0]);
  assert.deepEqual(span(draft.doc, ba), [0, 300, 300]);
  assert.deepEqual(span(draft.doc, aa), [300, 600, 0], "音频随视频一起换位");
});

test("splitting splits linked audio at the same frame into a new pair", () => {
  const { draft, a, aa } = setup();
  draft.dispatch({ type: "item.split", itemId: a, splitFrame: 150, rightItemId: "a_r" });
  const items = getActiveTimeline(draft.doc).items;
  const rightAudio = items.find((i) => i.kind === "audio" && i.startFrame === 150);
  assert.ok(rightAudio);
  assert.deepEqual(span(draft.doc, aa), [0, 150, 0]);
  assert.deepEqual([rightAudio.startFrame, rightAudio.durationInFrames, rightAudio.srcInFrame], [150, 150, 150]);
  assert.equal(rightAudio.linkGroup, get(draft.doc, "a_r").linkGroup);
  assert.notEqual(rightAudio.linkGroup, get(draft.doc, a).linkGroup, "左右两半各自成组");
});

test("trimming carries aligned linked edges unless solo", () => {
  const { draft, a, b, aa, ba } = setup();
  draft.dispatch({ type: "item.trimRight", itemId: a, newEndFrame: 240 });
  assert.deepEqual(span(draft.doc, aa), [0, 240, 0]);
  assert.deepEqual(span(draft.doc, b), [240, 540, 300], "主轨磁吸收拢");
  assert.deepEqual(span(draft.doc, ba), [240, 540, 300]);

  draft.dispatch({ type: "item.trimRight", itemId: aa, newEndFrame: 200, solo: true });
  assert.deepEqual(span(draft.doc, aa), [0, 200, 0]);
  assert.deepEqual(span(draft.doc, a), [0, 240, 0], "solo 修剪不带动视频");
});

test("deleting the video deletes its audio; deleting audio alone keeps the muted video", () => {
  const { draft, a, b, aa, ba } = setup();
  draft.dispatch({ type: "item.remove", itemIds: [a] });
  assert.ok(!has(draft.doc, aa));
  assert.deepEqual(span(draft.doc, b), [0, 300, 300]);
  assert.deepEqual(span(draft.doc, ba), [0, 300, 300]);
  draft.dispatch({ type: "item.remove", itemIds: [ba] });
  assert.ok(has(draft.doc, b));
  assert.equal(get(draft.doc, b).audioDetached, true);
});

test("J and L cuts roll only the video cut point", () => {
  const j = setup(false);
  j.draft.dispatch({ type: "item.jlCut", itemId: j.b, mode: "J", frames: 15 });
  assert.deepEqual(span(j.draft.doc, j.a), [0, 315, 0]);
  assert.deepEqual(span(j.draft.doc, j.b), [315, 600, 315]);
  assert.deepEqual(span(j.draft.doc, j.aa), [0, 300, 0], "音频切点不动：下一段声音先进");
  assert.deepEqual(span(j.draft.doc, j.ba), [300, 600, 300]);

  const l = setup(false);
  l.draft.dispatch({ type: "item.jlCut", itemId: l.b, mode: "L", frames: 15 });
  assert.deepEqual(span(l.draft.doc, l.a), [0, 285, 0]);
  assert.deepEqual(span(l.draft.doc, l.b), [285, 600, 285]);
  assert.deepEqual(span(l.draft.doc, l.aa), [0, 300, 0], "前一段声音延续到下一段画面");

  // J/L 错位在之后的磁吸重排中保持
  l.draft.dispatch({ type: "item.move", itemId: l.a, startFrame: 600 });
  const b = get(l.draft.doc, l.b);
  const ba = get(l.draft.doc, l.ba);
  assert.equal(b.startFrame, 0);
  assert.equal(ba.startFrame - b.startFrame, 15, "音频相对视频的错位保留");
});

test("reattach, duplicate, paste and unlink keep links consistent", () => {
  const { draft, a, b, aa, ba } = setup();
  draft.dispatch({ type: "item.reattachAudio", itemIds: [b] });
  assert.ok(!has(draft.doc, ba));
  assert.equal(get(draft.doc, b).audioDetached, false);
  assert.ok(!get(draft.doc, b).linkGroup);

  draft.dispatch({ type: "item.duplicate", itemId: a, copyId: "a_copy" });
  const copyAudio = getActiveTimeline(draft.doc).items.find((i) => i.id.startsWith("a_copy_a"));
  assert.ok(copyAudio);
  assert.equal(copyAudio.linkGroup, get(draft.doc, "a_copy").linkGroup);
  assert.deepEqual(span(draft.doc, "a_copy"), [300, 600, 0]);
  assert.equal(copyAudio.startFrame, 300, "副本音频跟随副本视频");
  assert.equal(get(draft.doc, b).startFrame, 600);

  const before = getActiveTimeline(draft.doc).items.length;
  draft.dispatch({ type: "item.paste", clip: copyItems(draft.doc, [a]), atFrame: 900 });
  const pasted = getActiveTimeline(draft.doc).items.slice(before);
  assert.equal(pasted.length, 1);
  assert.equal(pasted[0].audioDetached, false, "只复制了视频：粘贴后恢复原声");
  assert.ok(!pasted[0].linkGroup);

  draft.dispatch({ type: "item.unlink", itemIds: [a] });
  assert.ok(!get(draft.doc, a).linkGroup && !get(draft.doc, aa).linkGroup);
});
