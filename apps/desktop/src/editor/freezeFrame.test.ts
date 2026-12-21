import assert from "node:assert/strict";
import test from "node:test";
import { makeDraft } from "./commands.ts";
import { createLocalProjectDoc, getActiveTimeline, type MediaAsset, type ProjectDoc } from "./types.ts";

const talk: MediaAsset = { id: "talk", kind: "video", name: "talk.mp4", src: "/t.mp4", durationSec: 30, width: 1920, height: 1080 };
const still: MediaAsset = { id: "still1", kind: "image", name: "定格.png", src: "/s.png", width: 1920, height: 1080 };

function setup(magnetic: boolean) {
  const draft = makeDraft(createLocalProjectDoc("定格"));
  draft.dispatch({ type: "tl.setMagnetic", enabled: false });
  const a = draft.addAssetToTimeline(talk, { trackId: "V1", startFrame: 0 });
  draft.dispatch({ type: "item.update", itemId: a.id, patch: { durationInFrames: 300, transform: { ...a.transform, x: 10, cropLeft: 0.1 } } });
  const b = draft.addAssetToTimeline(talk, { trackId: "V1", startFrame: 300 });
  draft.dispatch({ type: "item.update", itemId: b.id, patch: { durationInFrames: 300, srcInFrame: 400 } });
  draft.dispatch({ type: "tl.setMagnetic", enabled: magnetic });
  return { draft, a: a.id, b: b.id };
}
const span = (doc: ProjectDoc, id: string) => {
  const it = getActiveTimeline(doc).items.find((i) => i.id === id)!;
  return [it.startFrame, it.startFrame + it.durationInFrames, it.srcInFrame];
};

for (const magnetic of [true, false]) {
  test(`freeze frame splits, inserts a 3s still and pushes the rest (magnetic=${magnetic})`, () => {
    const { draft, a, b } = setup(magnetic);
    draft.dispatch({ type: "item.freezeFrame", itemId: a, frame: 120, stillAsset: still, durationFrames: 90, stillItemId: "fz" });
    const tl = getActiveTimeline(draft.doc);
    assert.deepEqual(span(draft.doc, a), [0, 120, 0]);
    assert.deepEqual(span(draft.doc, "fz"), [120, 210, 0]);
    assert.deepEqual(span(draft.doc, `${a}_fr120`), [210, 390, 120], "后半段接在静帧之后，源位置不变");
    assert.deepEqual(span(draft.doc, b), [390, 690, 400], "后面的片段顺延 3 秒");
    const fz = tl.items.find((i) => i.id === "fz")!;
    assert.equal(fz.kind, "image");
    assert.equal(fz.sourceAssetId, "still1");
    assert.equal(fz.transform.x, 10, "继承画面位置");
    assert.equal(fz.transform.cropLeft, 0.1, "继承裁剪");
    assert.ok(draft.doc.assets.some((x) => x.id === "still1"));
  });
}

test("freeze outside the clip does nothing and the whole edit is one undo step", async () => {
  const { createEditorHistory, historyReduce } = await import("./reducer.ts");
  const { draft, a } = setup(true);
  let h = createEditorHistory(draft.doc);
  h = historyReduce(h, { type: "item.freezeFrame", itemId: a, frame: 500, stillAsset: still, durationFrames: 90 });
  assert.equal(h.past.length, 0);
  h = historyReduce(h, { type: "item.freezeFrame", itemId: a, frame: 120, stillAsset: still, durationFrames: 90 });
  assert.equal(h.past.length, 1);
  h = historyReduce(h, { type: "undo" });
  assert.equal(getActiveTimeline(h.present).items.length, 2);
});
