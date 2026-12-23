import assert from "node:assert/strict";
import test from "node:test";
import { assetUsage, removeAssetWarning } from "./assetUsage.ts";
import { makeDraft } from "./commands.ts";
import { createEditorHistory, historyReduce } from "./reducer.ts";
import { createLocalProjectDoc, getActiveTimeline, type MediaAsset } from "./types.ts";

const asset = (id: string): MediaAsset => ({
  id,
  kind: "video",
  name: `${id}.mp4`,
  src: `/m/${id}.mp4`,
  originalFilePath: `/m/${id}.mp4`,
  durationSec: 10,
  width: 640,
  height: 360,
});

function setup() {
  const draft = makeDraft(createLocalProjectDoc("素材"));
  draft.addAssetToTimeline(asset("a"), { trackId: "V1", startFrame: 0 });
  draft.addAssetToTimeline(asset("b"), { trackId: "V2", startFrame: 0 });
  draft.dispatch({ type: "asset.add", assets: [asset("c")] });
  return draft.doc;
}

test("removing an asset in use removes its clips in one undoable step", () => {
  const doc = setup();
  assert.deepEqual(assetUsage(doc, "a"), { clips: 1, locked: 0, reversed: 0 });
  assert.match(removeAssetWarning("a.mp4", assetUsage(doc, "a"))!, /1 个片段/);
  assert.equal(removeAssetWarning("c.mp4", assetUsage(doc, "c")), null, "没用到的素材不需要确认");

  let h = createEditorHistory(doc);
  h = historyReduce(h, { type: "asset.remove", assetId: "a", withClips: true });
  assert.deepEqual(h.present.assets.map((x) => x.id).sort(), ["b", "c"]);
  assert.deepEqual(getActiveTimeline(h.present).items.map((i) => i.sourceAssetId), ["b"]);
  h = historyReduce(h, { type: "undo" });
  assert.equal(h.present.assets.length, 3);
  assert.equal(getActiveTimeline(h.present).items.length, 2);
});

test("an asset used on a locked track is not removed", () => {
  const h0 = createEditorHistory(setup());
  const h1 = historyReduce(h0, { type: "track.toggleFlag", trackId: "V1", flag: "locked" });
  assert.equal(assetUsage(h1.present, "a").locked, 1);
  const h2 = historyReduce(h1, { type: "asset.remove", assetId: "a", withClips: true });
  assert.equal(h2.present, h1.present);
});

test("size correction fixes swapped dimensions without an undo step", () => {
  const h0 = createEditorHistory(setup());
  const h1 = historyReduce(h0, { type: "asset.setSizes", sizes: { a: [360, 640], b: [640, 360] } });
  const a = h1.present.assets.find((x) => x.id === "a")!;
  assert.deepEqual([a.width, a.height], [360, 640]);
  assert.equal(h1.past.length, 0);
  assert.equal(historyReduce(h1, { type: "asset.setSizes", sizes: { a: [360, 640] } }), h1, "尺寸已正确时不产生变化");
});
