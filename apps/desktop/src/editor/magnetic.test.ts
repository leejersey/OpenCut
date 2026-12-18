import assert from "node:assert/strict";
import test from "node:test";
import { buildTextClip, makeDraft } from "./commands.ts";
import { createEditorHistory, historyReduce } from "./reducer.ts";
import { createLocalProjectDoc, getActiveTimeline, type MediaAsset, type ProjectDoc } from "./types.ts";

const video = (id: string, durationSec = 10): MediaAsset => ({
  id,
  kind: "video",
  name: `${id}.mp4`,
  src: `/tmp/${id}.mp4`,
  originalFilePath: `/tmp/${id}.mp4`,
  durationSec,
  width: 1920,
  height: 1080,
  fps: 30,
});
const music: MediaAsset = { ...video("bgm", 60), kind: "audio", width: undefined, height: undefined };

/**
 * 主轨 V1：a [0,300) b [300,600) c [600,900)（同一素材的三段）
 * B-Roll（V2）在 b 内部 400 处；字幕（C1）在 c 内部 700 处；BGM（A1）铺满 [0,900)；标记在 650
 */
function setup() {
  const draft = makeDraft(createLocalProjectDoc("主轨磁吸"));
  draft.dispatch({ type: "tl.setMagnetic", enabled: false }); // 先自由摆好布局，再开启磁吸
  const src = video("talk", 30);
  const a = draft.addAssetToTimeline(src, { trackId: "V1", startFrame: 0 });
  const b = draft.addAssetToTimeline(src, { trackId: "V1", startFrame: 300 });
  const c = draft.addAssetToTimeline(src, { trackId: "V1", startFrame: 600 });
  draft.dispatch({ type: "item.update", itemId: a.id, patch: { durationInFrames: 300, srcInFrame: 0 } });
  draft.dispatch({ type: "item.update", itemId: b.id, patch: { durationInFrames: 300, srcInFrame: 300 } });
  draft.dispatch({ type: "item.update", itemId: c.id, patch: { durationInFrames: 300, srcInFrame: 600 } });
  const broll = draft.addAssetToTimeline(video("broll", 2), { trackId: "V2", startFrame: 400 });
  const caption = buildTextClip(draft.doc, "字幕", 700, 60);
  draft.dispatch({ type: "item.add", item: caption });
  const bgm = draft.addAssetToTimeline(music, { trackId: "A1", startFrame: 0 });
  draft.dispatch({ type: "item.update", itemId: bgm.id, patch: { durationInFrames: 900 } });
  draft.dispatch({ type: "marker.add", fromFrame: 650, label: "节点" });
  draft.dispatch({ type: "tl.setMagnetic", enabled: true });
  return { draft, a, b, c, broll, caption, bgm };
}

const at = (doc: ProjectDoc, id: string) => {
  const it = getActiveTimeline(doc).items.find((i) => i.id === id);
  assert.ok(it, `missing ${id}`);
  return [it.startFrame, it.startFrame + it.durationInFrames];
};
const marker = (doc: ProjectDoc) => getActiveTimeline(doc).markers[0].fromFrame;

test("setup lays out the main track contiguously", () => {
  const { draft, a, b, c, broll, caption, bgm } = setup();
  assert.deepEqual(at(draft.doc, a.id), [0, 300]);
  assert.deepEqual(at(draft.doc, b.id), [300, 600]);
  assert.deepEqual(at(draft.doc, c.id), [600, 900]);
  assert.deepEqual(at(draft.doc, broll.id), [400, 460]);
  assert.deepEqual(at(draft.doc, caption.id), [700, 760]);
  assert.deepEqual(at(draft.doc, bgm.id), [0, 900]);
  assert.equal(marker(draft.doc), 650);
});

test("deleting a main clip closes the gap and other tracks follow their content", () => {
  const { draft, a, b, c, broll, caption, bgm } = setup();
  draft.dispatch({ type: "item.remove", itemIds: [a.id] });
  assert.deepEqual(at(draft.doc, b.id), [0, 300]);
  assert.deepEqual(at(draft.doc, c.id), [300, 600]);
  assert.deepEqual(at(draft.doc, broll.id), [100, 160], "B-Roll 跟随 b 的内容");
  assert.deepEqual(at(draft.doc, caption.id), [400, 460], "字幕跟随 c 的内容");
  assert.deepEqual(at(draft.doc, bgm.id), [0, 600], "铺满全片的 BGM 跟随主轨结尾缩短");
  assert.equal(marker(draft.doc), 350);
});

test("trimming a main clip keeps overlays aligned to the same source moment", () => {
  const { draft, b, c, broll, caption, bgm } = setup();
  draft.dispatch({ type: "item.trimLeft", itemId: b.id, newStartFrame: 360 });
  assert.deepEqual(at(draft.doc, b.id), [300, 540]);
  assert.deepEqual(at(draft.doc, c.id), [540, 840]);
  assert.deepEqual(at(draft.doc, broll.id), [340, 400]);
  assert.deepEqual(at(draft.doc, caption.id), [640, 700]);
  assert.deepEqual(at(draft.doc, bgm.id), [0, 840]);
  assert.equal(marker(draft.doc), 590);
});

test("splitting moves nothing", () => {
  const { draft, b, broll, caption } = setup();
  const before = getActiveTimeline(draft.doc);
  draft.dispatch({ type: "item.split", itemId: b.id, splitFrame: 450, rightItemId: "b_right" });
  assert.deepEqual(at(draft.doc, b.id), [300, 450]);
  assert.deepEqual(at(draft.doc, "b_right"), [450, 600]);
  assert.deepEqual(at(draft.doc, broll.id), [400, 460]);
  assert.deepEqual(at(draft.doc, caption.id), [700, 760]);
  assert.equal(getActiveTimeline(draft.doc).markers, before.markers);
});

test("reordering a main clip inserts it and carries its overlays along", () => {
  const { draft, a, b, c, broll, caption, bgm } = setup();
  draft.dispatch({ type: "item.move", itemId: c.id, startFrame: 0 });
  assert.deepEqual(at(draft.doc, c.id), [0, 300], "拖到 a 的位置插入到 a 前面");
  assert.deepEqual(at(draft.doc, a.id), [300, 600]);
  assert.deepEqual(at(draft.doc, b.id), [600, 900]);
  assert.deepEqual(at(draft.doc, broll.id), [700, 760]);
  assert.deepEqual(at(draft.doc, caption.id), [100, 160]);
  assert.deepEqual(at(draft.doc, bgm.id), [0, 900], "BGM 不跟随某一段内容");
  assert.equal(marker(draft.doc), 50);
});

test("duplicating inserts right after the original without stealing its overlays", () => {
  const { draft, a, b, c, broll, caption, bgm } = setup();
  draft.dispatch({ type: "item.duplicate", itemId: a.id, copyId: "a_copy" });
  assert.deepEqual(at(draft.doc, a.id), [0, 300]);
  assert.deepEqual(at(draft.doc, "a_copy"), [300, 600]);
  assert.deepEqual(at(draft.doc, b.id), [600, 900]);
  assert.deepEqual(at(draft.doc, c.id), [900, 1200]);
  assert.deepEqual(at(draft.doc, broll.id), [700, 760]);
  assert.deepEqual(at(draft.doc, caption.id), [1000, 1060]);
  assert.deepEqual(at(draft.doc, bgm.id), [0, 900], "音频不会被拉长到超出原长度");
});

test("locked tracks stay put and magnetism can be turned off", () => {
  const { draft, a, b, broll, caption } = setup();
  draft.dispatch({ type: "track.toggleFlag", trackId: "V2", flag: "locked" });
  draft.dispatch({ type: "item.remove", itemIds: [a.id] });
  assert.deepEqual(at(draft.doc, broll.id), [400, 460], "锁定轨道不跟随");
  assert.deepEqual(at(draft.doc, caption.id), [400, 460]);

  const off = setup();
  off.draft.dispatch({ type: "tl.setMagnetic", enabled: false });
  off.draft.dispatch({ type: "item.remove", itemIds: [off.a.id] });
  assert.deepEqual(at(off.draft.doc, off.b.id), [300, 600], "关闭磁吸后保留空隙");
  assert.deepEqual(at(off.draft.doc, off.broll.id), [400, 460]);
  assert.ok(b);
});

test("a magnetic edit is a single undo step", () => {
  const { draft, a, b, broll } = setup();
  let h = createEditorHistory(draft.doc);
  h = historyReduce(h, { type: "item.remove", itemIds: [a.id] });
  assert.deepEqual(at(h.present, broll.id), [100, 160]);
  h = historyReduce(h, { type: "undo" });
  assert.deepEqual(at(h.present, b.id), [300, 600]);
  assert.deepEqual(at(h.present, broll.id), [400, 460]);
});

test("turning magnetism back on closes existing gaps with overlays following", () => {
  const { draft, a, b, c, broll, caption } = setup();
  draft.dispatch({ type: "tl.setMagnetic", enabled: false });
  draft.dispatch({ type: "item.remove", itemIds: [a.id] });
  assert.deepEqual(at(draft.doc, b.id), [300, 600]);
  draft.dispatch({ type: "tl.setMagnetic", enabled: true });
  assert.deepEqual(at(draft.doc, b.id), [0, 300]);
  assert.deepEqual(at(draft.doc, c.id), [300, 600]);
  assert.deepEqual(at(draft.doc, broll.id), [100, 160]);
  assert.deepEqual(at(draft.doc, caption.id), [400, 460]);
});

test("dropping onto the second half of a clip inserts after it", () => {
  const { draft, a, b, c } = setup();
  // c 拖到 a 的后半部分（200 > a 的中点 150）：插到 a 后面
  draft.dispatch({ type: "item.move", itemId: c.id, startFrame: 200 });
  assert.deepEqual(at(draft.doc, a.id), [0, 300]);
  assert.deepEqual(at(draft.doc, c.id), [300, 600]);
  assert.deepEqual(at(draft.doc, b.id), [600, 900]);
  // 再拖到 a 的前半部分（100 < 150）：插到 a 前面
  draft.dispatch({ type: "item.move", itemId: c.id, startFrame: 100 });
  assert.deepEqual(at(draft.doc, c.id), [0, 300]);
  assert.deepEqual(at(draft.doc, a.id), [300, 600]);
});

test("roll edit moves a cut point between two main clips without moving others", () => {
  const { draft, a, b, c, caption } = setup();
  draft.dispatch({ type: "item.roll", leftItemId: a.id, rightItemId: b.id, deltaFrames: 30 });
  assert.deepEqual(at(draft.doc, a.id), [0, 330]);
  assert.deepEqual(at(draft.doc, b.id), [330, 600]);
  assert.equal(getActiveTimeline(draft.doc).items.find((i) => i.id === b.id)?.srcInFrame, 330);
  assert.deepEqual(at(draft.doc, c.id), [600, 900], "总时长不变，后面的片段不动");
  assert.deepEqual(at(draft.doc, caption.id), [700, 760]);
});
