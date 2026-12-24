import assert from "node:assert/strict";
import test from "node:test";
import { makeDraft } from "./commands.ts";
import { durationMismatchSec, localAssetPath, offlineAssetsInUse, relinkTargets } from "./relink.ts";
import { createLocalProjectDoc, getActiveTimeline, type MediaAsset } from "./types.ts";

const asset = (id: string, path: string, extra: Partial<MediaAsset> = {}): MediaAsset => ({
  id,
  kind: "video",
  name: path.split("/").pop()!,
  src: path,
  originalFilePath: path,
  durationSec: 10,
  ...extra,
});

test("relink keeps the asset id so timeline clips follow the new file", () => {
  const draft = makeDraft(createLocalProjectDoc("重新链接"));
  const a = asset("a", "/old/talk.mov", { sourceContentHash: "v1:1:ab" });
  const clip = draft.addAssetToTimeline(a, { trackId: "V1", startFrame: 0 });
  draft.addAssetToTimeline(asset("b", "https://x/y.mp4"), { trackId: "V2", startFrame: 0 });
  draft.dispatch({ type: "asset.add", assets: [asset("c", "/old/unused.mov")] });

  const offline = new Set(["a", "c"]);
  assert.deepEqual(offlineAssetsInUse(draft.doc, offline).map((x) => x.id), ["a"], "只拦截时间轴上用到的");
  assert.deepEqual(relinkTargets(draft.doc.assets, offline)[0], {
    assetId: "a",
    name: "talk.mov",
    kind: "video",
    durationSec: 10,
    fingerprint: "v1:1:ab",
  });
  assert.equal(localAssetPath(draft.doc.assets[1]), null, "网络素材不参与离线检测");

  draft.dispatch({
    type: "asset.relink",
    relinks: [{ assetId: "a", path: "/new/Talk Final.mov", probed: { durationSec: 10.02, width: 3840 } }],
  });
  const relinked = draft.doc.assets.find((x) => x.id === "a")!;
  assert.equal(relinked.originalFilePath, "/new/Talk Final.mov");
  assert.equal(relinked.name, "Talk Final.mov");
  assert.equal(relinked.width, 3840);
  assert.equal(getActiveTimeline(draft.doc).items.find((i) => i.id === clip.id)?.sourceAssetId, "a");
  assert.ok(durationMismatchSec(a, { durationSec: 12 }) > 1.9);
  assert.equal(durationMismatchSec(a, { durationSec: null }), 0);
});

test("fingerprint backfill is not an undo step", async () => {
  const { createEditorHistory, historyReduce } = await import("./reducer.ts");
  const draft = makeDraft(createLocalProjectDoc("指纹"));
  draft.dispatch({ type: "asset.add", assets: [asset("a", "/m/a.mov")] });
  let h = createEditorHistory(draft.doc);
  h = historyReduce(h, { type: "asset.setFingerprints", fingerprints: { a: "v1:10:ff" } });
  assert.equal(h.present.assets[0].sourceContentHash, "v1:10:ff");
  assert.equal(h.past.length, 0, "后台补算不进撤销栈");
});

test("a file with different content gets a new asset id, so old transcripts are not reused", async () => {
  const { createEditorHistory, historyReduce } = await import("./reducer.ts");
  const draft = makeDraft(createLocalProjectDoc("换素材"));
  const a = asset("a", "/m/talk.mov", { sourceContentHash: "v1:1:ab" });
  const clip = draft.addAssetToTimeline(a, { trackId: "V1", startFrame: 0 });
  draft.addAssetToTimeline(asset("b", "/m/b.mov"), { trackId: "V2", startFrame: 0 });
  const second = draft.addAssetToTimeline(a, { trackId: "V1", startFrame: 300 });
  const patch = { reversedFrom: { assetId: "a", srcInFrame: 0, srcLengthFrames: 30 }, captionSource: { assetId: "a", text: "x" } };
  draft.dispatch({ type: "item.update", itemId: second.id, patch });
  draft.dispatch({ type: "item.packCompound", itemIds: [clip.id], compoundId: "C", subTimelineId: "sub" });
  const link = (probed: Partial<MediaAsset>) => ({ type: "asset.relink" as const, relinks: [{ assetId: "a", path: "/m/new.mov", probed }] });
  let h = createEditorHistory(draft.doc);

  // 内容相同（只是挪了位置）：编号不变，逐字稿继续可用
  assert.ok(historyReduce(h, link({ sourceContentHash: "v1:1:ab" })).present.assets.some((x) => x.id === "a"));

  h = historyReduce(h, link({ sourceContentHash: "v1:2:cd", durationSec: 10 }));
  const id = h.present.assets.find((x) => x.originalFilePath === "/m/new.mov")!.id;
  assert.notEqual(id, "a");
  assert.ok(!JSON.stringify(h.present).includes('"a"'), "时间轴、复合片段内部、倒放与字幕来源都换成新编号");
  const items = h.present.timelines.flatMap((t) => t.items);
  assert.equal(items.filter((i) => i.sourceAssetId === id).length, 2);
  assert.equal(items.filter((i) => i.sourceAssetId === "b").length, 1);
  assert.equal(items.find((i) => i.reversedFrom)?.reversedFrom?.assetId, id);
  // 撤销：旧编号连同旧逐字稿一起回来
  assert.deepEqual(historyReduce(h, { type: "undo" }).present.assets.map((x) => x.id), ["a", "b"]);
});
