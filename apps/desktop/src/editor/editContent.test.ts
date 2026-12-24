/** 剪辑内容正确性（界面操作入口）：展开后逐个时间点核对「实际播放的是哪个素材的第几秒」 */
import assert from "node:assert/strict";
import test from "node:test";
import { buildClipFromAsset } from "./commands.ts";
import { flattenTimeline, frameInAncestor, frameInsideCompound } from "./compound.ts";
import { projectReduce, type AtomicAction } from "./reducer.ts";
import { srcOffset } from "./speedCurve.ts";
import { createLocalProjectDoc, getActiveTimeline, type ProjectDoc } from "./types.ts";

function packed(): ProjectDoc {
  const doc = createLocalProjectDoc("内容");
  const mk = (id: string, start: number, src: number) => ({
    ...buildClipFromAsset(doc, { id: `asset_${id}`, kind: "video" as const, name: id, src: `/${id}.mp4`, durationSec: 600 }, { trackId: "V1" }),
    id,
    startFrame: start,
    durationInFrames: 60,
    srcInFrame: src,
  });
  const tl = getActiveTimeline(doc);
  tl.fps = 30;
  tl.items = [mk("a", 0, 300), mk("b", 60, 3000)];
  return projectReduce(doc, { type: "item.packCompound", itemIds: ["a", "b"], compoundId: "C", subTimelineId: "sub" });
}

function playing(doc: ProjectDoc, sec: number): [string, number][] {
  const flat = flattenTimeline(doc, getActiveTimeline(doc));
  const f = sec * flat.fps;
  return flat.items
    .filter((i) => f >= i.startFrame && f < i.startFrame + i.durationInFrames)
    .map((i) => [i.sourceAssetId!, (i.srcInFrame + srcOffset(i, f - i.startFrame)) / flat.fps]);
}

function assertSame(before: ProjectDoc, after: ProjectDoc, shift: number, len: number, what: string) {
  for (let t = 0.05; t < len; t += 0.1) {
    const [a, b] = [playing(before, t + shift), playing(after, t)];
    assert.equal(b.length, 1, `${what}：${t.toFixed(2)}s 应有且只有一个画面`);
    assert.equal(b[0][0], a[0][0], `${what}：${t.toFixed(2)}s 素材不对`);
    assert.ok(Math.abs(b[0][1] - a[0][1]) < 1.5 / 24, `${what}：${t.toFixed(2)}s 源时间 ${b[0][1]} ≠ ${a[0][1]}`);
  }
}

test("splitting a compound with the razor or at the playhead keeps what plays", () => {
  const before = packed();
  const ops: AtomicAction[] = [
    { type: "item.split", itemId: "C", splitFrame: 60 },
    { type: "item.splitAtPlayhead", frame: 60 },
    { type: "item.splitAtPlayhead", frame: 37, allTracks: true },
  ];
  for (const op of ops) {
    const after = projectReduce(before, op);
    assert.equal(getActiveTimeline(after).items.length, 2);
    assertSame(before, after, 0, 4, JSON.stringify(op));
  }
  assertSame(before, projectReduce(before, { type: "item.trimToPlayheadLeft", frame: 60 }), 2, 2, "裁掉前两秒");
});

test("split at playhead splits linked audio, regroups and selects the right halves", () => {
  let doc = packed();
  doc = projectReduce(doc, { type: "item.unpackCompound", itemId: "C", idSuffix: "u" });
  doc = projectReduce(doc, { type: "item.detachAudio", itemIds: ["a_u"] });
  const old = new Set(getActiveTimeline(doc).items.map((i) => i.id));
  const tl = getActiveTimeline(projectReduce(doc, { type: "item.splitAtPlayhead", frame: 20, allTracks: true }));
  const rights = tl.items.filter((i) => !old.has(i.id));
  assert.equal(rights.length, 2, "画面与原声各切出一个右半段");
  assert.ok(rights.every((i) => i.startFrame === 20 && i.linkGroup === rights[0].linkGroup));
  assert.notEqual(rights[0].linkGroup, tl.items.find((i) => i.id === "a_u")!.linkGroup);
  assert.deepEqual([...tl.selectedIds].sort(), rights.map((i) => i.id).sort());
});

test("changing fps keeps physical time for clips, compounds, keyframes and markers", () => {
  const before = packed();
  const tl0 = getActiveTimeline(before);
  tl0.markers = [{ id: "m", fromFrame: 60, label: "m" } as (typeof tl0.markers)[number]];
  for (const fps of [60, 24]) {
    const after = projectReduce(before, { type: "tl.setFps", fps });
    assert.equal(getActiveTimeline(after).fps, fps);
    assertSame(before, after, 0, 4, `30 → ${fps}`);
    assert.equal(getActiveTimeline(after).markers[0].fromFrame, 2 * fps, "标记仍在第 2 秒");
    // 子时间轴保持自己的帧率：进出复合片段时播放头按时间对应
    const c = getActiveTimeline(after).items[0];
    const inner = frameInsideCompound(after, c, 3 * fps);
    assert.equal(inner, 90, "外层第 3 秒 = 子时间轴（30fps）第 90 帧");
    assert.equal(frameInAncestor(after, "sub", getActiveTimeline(after).id, inner), 3 * fps);
  }
});

test("unpacking a nested compound keeps the order and timing on a magnetic main track", () => {
  let doc = packed();
  const asset = { id: "asset_c", kind: "video" as const, name: "c", src: "/c.mp4", durationSec: 600 };
  const tail = { ...buildClipFromAsset(doc, asset, { trackId: "V1", startFrame: 120 }), id: "c", durationInFrames: 60 };
  doc = projectReduce(doc, { type: "item.add", item: tail });
  doc = projectReduce(doc, { type: "item.duplicate", itemId: "C", copyId: "C2" });
  const ids = getActiveTimeline(doc).items.map((i) => i.id);
  doc = projectReduce(doc, { type: "item.packCompound", itemIds: ids, compoundId: "O", subTimelineId: "sub2" });
  const len = getActiveTimeline(doc).items[0].durationInFrames / 30;
  const after = projectReduce(doc, { type: "item.unpackCompound", itemId: "O", idSuffix: "u" });
  const items = getActiveTimeline(after).items;
  assert.equal(new Set(items.map((i) => i.id)).size, 3);
  assert.deepEqual(new Set(items.map((i) => i.trackId)), new Set(["V1"]));
  assertSame(doc, after, 0, len, "解包外层");
  assert.equal(getActiveTimeline(projectReduce(after, { type: "item.remove", itemIds: [items[0].id] })).items.length, 2, "删一个只少一个");
  // 套到上限后不能再打包
  let deep = packed();
  for (let k = 2; k <= 4; k += 1) {
    deep = projectReduce(deep, { type: "item.packCompound", itemIds: [getActiveTimeline(deep).items[0].id], compoundId: `D${k}`, subTimelineId: `d${k}` });
  }
  assert.equal(playing(deep, 1).length, 1);
  assert.equal(projectReduce(deep, { type: "item.packCompound", itemIds: ["D4"], compoundId: "D5", subTimelineId: "d5" }), deep);
});
