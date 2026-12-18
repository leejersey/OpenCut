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
