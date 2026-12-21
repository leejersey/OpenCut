import assert from "node:assert/strict";
import test from "node:test";
import { makeDraft } from "./commands.ts";
import { createLocalProjectDoc, getActiveTimeline, type MediaAsset } from "./types.ts";

const talk: MediaAsset = { id: "talk", kind: "video", name: "talk.mp4", src: "/t.mp4", durationSec: 60 };
const rev: MediaAsset = { id: "rev1", kind: "video", name: "倒放.mp4", src: "/r.mp4", durationSec: 10 };

test("reverse points the clip (and its aligned linked audio) at the reversed file; unreverse restores", () => {
  const draft = makeDraft(createLocalProjectDoc("倒放"));
  draft.dispatch({ type: "tl.setMagnetic", enabled: false });
  const v = draft.addAssetToTimeline(talk, { trackId: "V1", startFrame: 0 });
  draft.dispatch({ type: "item.update", itemId: v.id, patch: { durationInFrames: 300, srcInFrame: 600 } });
  draft.dispatch({ type: "item.detachAudio", itemIds: [v.id] });
  draft.dispatch({ type: "item.reverse", itemId: v.id, reversedAsset: rev });
  const items = () => getActiveTimeline(draft.doc).items;
  const video = items().find((i) => i.id === v.id)!;
  const audio = items().find((i) => i.id === `${v.id}_a`)!;
  assert.equal(video.sourceAssetId, "rev1");
  assert.equal(video.srcInFrame, 0);
  assert.deepEqual(video.reversedFrom, { assetId: "talk", srcInFrame: 600, srcLengthFrames: 300 });
  assert.equal(audio.sourceAssetId, "rev1", "对齐的关联音频一起倒放");

  // 倒放后修剪掉开头 60 帧（倒序文件的 0~60 = 原素材 840~900），取消倒放后换算回原区间 600~840
  draft.dispatch({ type: "item.trimLeft", itemId: v.id, newStartFrame: 60, solo: true });
  draft.dispatch({ type: "item.unreverse", itemId: v.id });
  const back = items().find((i) => i.id === v.id)!;
  assert.equal(back.sourceAssetId, "talk");
  assert.equal(back.srcInFrame, 600);
  assert.equal(back.durationInFrames, 240);
  assert.equal(back.reversedFrom, null);
});
