/** 复制 / 粘贴 / 快速副本：片段离不开的素材、子时间轴、转场一起走，锁定轨道不受影响 */
import assert from "node:assert/strict";
import test from "node:test";
import { copyItems } from "./clipboard.ts";
import { buildTextClip, makeDraft } from "./commands.ts";
import { flattenTimeline, packRefusal } from "./compound.ts";
import { createLocalProjectDoc, getActiveTimeline, usesCaptionStyle, type MediaAsset, type ProjectDoc } from "./types.ts";

const asset = (id: string, extra: Partial<MediaAsset> = {}): MediaAsset => ({
  id, kind: "video", name: id, src: `/m/${id}.mp4`, originalFilePath: `/m/${id}.mp4`, durationSec: 4, width: 1920, height: 1080, ...extra,
});
const tl = (doc: ProjectDoc) => getActiveTimeline(doc);
/** 每个时间点播放的素材文件与源秒 */
const playing = (doc: ProjectDoc, from = 0) =>
  flattenTimeline(doc, tl(doc)).items
    .filter((i) => i.kind !== "text" && i.startFrame >= from)
    .map((i) => {
      const fps = tl(doc).fps;
      const file = doc.assets.find((a) => a.id === i.sourceAssetId)?.src;
      return [file, (i.startFrame - from) / fps, i.durationInFrames / fps, i.srcInFrame / fps];
    })
    .sort();

/** A 工程：V1 上 a、b（之间有转场），V3 上叠加 c；a 已分离音频 */
function source() {
  const d = makeDraft(createLocalProjectDoc("A"));
  d.dispatch({ type: "tl.setFps", fps: 30 });
  const a = d.addAssetToTimeline(asset("a"), { trackId: "V1", startFrame: 0 });
  const b = d.addAssetToTimeline(asset("b"), { trackId: "V1", startFrame: 120 });
  d.dispatch({ type: "track.add", kind: "video" });
  const c = d.addAssetToTimeline(asset("c"), { trackId: "V3", startFrame: 30 });
  d.dispatch({ type: "item.detachAudio", itemIds: [a.id] });
  const doc = structuredClone(d.doc);
  tl(doc).transitions = [{ id: "t", type: "crossfade", durationInFrames: 10, outgoingItemId: a.id, incomingItemId: b.id, trackId: "V1", enabled: true }];
  return { doc, a: a.id, b: b.id, c: c.id };
}

test("pasting into another project brings media, tracks, links and transitions along", () => {
  const { doc: from } = source();
  const clip = copyItems(from, tl(from).items.map((i) => i.id));
  const to = makeDraft(createLocalProjectDoc("B"));
  to.dispatch({ type: "item.paste", clip, atFrame: 0 });
  assert.deepEqual(playing(to.doc), playing(from));
  assert.deepEqual(to.doc.assets.map((x) => x.id).sort(), ["a", "b", "c"]);
  const items = tl(to.doc).items;
  assert.ok(items.every((i) => tl(to.doc).tracks[i.trackId]), "片段都在存在的轨道上");
  assert.ok(items.every((i) => !tl(from).items.some((o) => o.id === i.id)), "编号都是新的");
  const [t] = tl(to.doc).transitions!;
  assert.deepEqual([t.outgoingItemId, t.incomingItemId].map((id) => items.find((i) => i.id === id)?.sourceAssetId), ["a", "b"]);
  const video = items.find((i) => i.sourceAssetId === "a" && i.kind === "video")!;
  assert.ok(video.audioDetached && items.some((i) => i.kind === "audio" && i.linkGroup === video.linkGroup), "分离的音频仍关联");
  // 再粘贴一次不重复添加素材
  to.dispatch({ type: "item.paste", clip, atFrame: 600 });
  assert.equal(to.doc.assets.length, 3);
});

test("pasting reuses media the target already imported and converts frame rates", () => {
  const { doc: from } = source();
  const to = makeDraft(createLocalProjectDoc("B"));
  to.dispatch({ type: "tl.setFps", fps: 60 });
  to.dispatch({ type: "asset.add", assets: [asset("own", { src: "/m/a.mp4", originalFilePath: "/m/a.mp4" })] });
  to.dispatch({ type: "item.paste", clip: copyItems(from, tl(from).items.map((i) => i.id)), atFrame: 0 });
  assert.deepEqual(to.doc.assets.map((x) => x.id).sort(), ["b", "c", "own"]);
  assert.equal(tl(to.doc).fps, 60);
  assert.deepEqual(playing(to.doc), playing(from), "30 → 60fps 后时间不变");
});

test("compound clips keep playing after being pasted into another project", () => {
  const { doc, a, b } = source();
  const d = makeDraft(doc);
  d.dispatch({ type: "item.packCompound", itemIds: [a, b], compoundId: "C", subTimelineId: "sub" });
  d.dispatch({ type: "item.packCompound", itemIds: ["C"], compoundId: "D", subTimelineId: "sub2" });
  const clip = copyItems(d.doc, ["D"]);
  const to = makeDraft(createLocalProjectDoc("B"));
  // 目标工程恰好有同编号、内容不同的子时间轴（工程副本改过之后）
  to.doc.timelines.push({ ...structuredClone(d.doc.timelines.find((t) => t.id === "sub")!), items: [] });
  to.dispatch({ type: "item.paste", clip, atFrame: 0 });
  const want = playing(from(d.doc));
  assert.ok(want.length >= 3);
  assert.deepEqual(playing(to.doc), want);
  assert.equal(to.doc.timelines.find((t) => t.id === "sub")!.items.length, 0, "目标工程原有内容不动");
  // 源工程之后怎么改都不影响
  assert.ok(to.doc.timelines.filter((t) => t.isCompound).every((t) => t.id === "sub" || !d.doc.timelines.some((x) => x.id === t.id)));

  function from(p: ProjectDoc): ProjectDoc {
    return { ...p, timelines: p.timelines.map((t) => (t.id === p.activeTimelineId ? { ...t, items: t.items.filter((i) => i.id === "D") } : t)) };
  }
});

test("in the same project pasted compounds share content, and removed content is restored", () => {
  const { doc, a, b } = source();
  const d = makeDraft(doc);
  d.dispatch({ type: "item.packCompound", itemIds: [a, b], compoundId: "C", subTimelineId: "sub" });
  const clip = copyItems(d.doc, ["C"]);
  const n = d.doc.timelines.length;
  d.dispatch({ type: "item.paste", clip, atFrame: 900 });
  assert.equal(d.doc.timelines.length, n);
  // 两个都解包后子时间轴已删除：剪贴板里的仍能粘贴
  for (const c of tl(d.doc).items.filter((i) => i.kind === "sequence")) d.dispatch({ type: "item.unpackCompound", itemId: c.id });
  assert.ok(!d.doc.timelines.some((t) => t.id === "sub"));
  d.dispatch({ type: "item.paste", clip, atFrame: 2000 });
  assert.ok(d.doc.timelines.some((t) => t.id === "sub"));
});

test("a compound cannot be pasted into itself", () => {
  const { doc, a, b } = source();
  const d = makeDraft(doc);
  d.dispatch({ type: "item.packCompound", itemIds: [a, b], compoundId: "C", subTimelineId: "sub" });
  const clip = copyItems(d.doc, ["C"]);
  d.dispatch({ type: "tl.switch", timelineId: "sub" });
  const before = d.doc;
  d.dispatch({ type: "item.paste", clip, atFrame: 0 });
  assert.equal(d.doc, before);
});

test("duplicating and pasting never touch locked tracks and keep the sound", () => {
  const { doc, a } = source();
  const d = makeDraft(doc);
  const audio = tl(d.doc).items.find((i) => i.kind === "audio")!;
  // A2 在副本要占的时间段已有内容
  d.addAssetToTimeline(asset("m", { kind: "audio", durationSec: 20 }), { trackId: "A2", startFrame: 0 });
  d.dispatch({ type: "track.toggleFlag", trackId: audio.trackId, flag: "locked" });
  const locked = () => tl(d.doc).items.filter((i) => i.trackId === audio.trackId);
  const before = locked();
  d.dispatch({ type: "item.duplicate", itemId: a, copyId: "copy" });
  assert.deepEqual(locked(), before);
  const copies = tl(d.doc).items.filter((i) => i.id.startsWith("copy"));
  assert.equal(copies.length, 2);
  assert.equal(copies[0].linkGroup, copies[1].linkGroup);
  const track = copies.find((i) => i.kind === "audio")!.trackId;
  assert.ok(track !== audio.trackId && track !== "A2" && tl(d.doc).tracks[track].kind === "audio", "声音放到新的音频轨");

  d.dispatch({ type: "item.paste", clip: copyItems(d.doc, [a, audio.id]), atFrame: 3000 });
  assert.deepEqual(locked(), before);
});

test("the first pasted picture sets the canvas of an empty project", () => {
  const d = makeDraft(createLocalProjectDoc("竖"));
  const v = d.addAssetToTimeline(asset("p", { width: 1080, height: 1920 }), { trackId: "V1", startFrame: 0 });
  const to = makeDraft(createLocalProjectDoc("B"));
  to.dispatch({ type: "item.paste", clip: copyItems(d.doc, [v.id]), atFrame: 0 });
  assert.ok(tl(to.doc).height > tl(to.doc).width);
});

/** 同一条轨道上重叠的片段对 */
const clashes = (doc: ProjectDoc) => {
  const items = tl(doc).items;
  return items.flatMap((a, n) =>
    items
      .slice(n + 1)
      .filter((b) => a.trackId === b.trackId && a.startFrame < b.startFrame + b.durationInFrames && b.startFrame < a.startFrame + a.durationInFrames)
      .map((b) => `${a.trackId}: ${a.id} / ${b.id}`)
  );
};

test("pasting, duplicating, adding and dragging never cover clips on the same track", () => {
  for (const magnetic of [true, false]) {
    const { doc, a, b, c } = source();
    const d = makeDraft(doc);
    d.dispatch({ type: "tl.setMagnetic", enabled: magnetic });
    d.dispatch({ type: "item.add", item: buildTextClip(d.doc, "字幕", 0, 60) });
    const cap = tl(d.doc).items.find((i) => i.kind === "text")!;
    assert.equal(cap.trackId, "C1");
    const all = [a, b, c, cap.id];
    const steps: Array<[string, () => void]> = [
      ["粘贴到已有内容上", () => d.dispatch({ type: "item.paste", clip: copyItems(d.doc, all), atFrame: 10 })],
      ["再粘贴一次", () => d.dispatch({ type: "item.paste", clip: copyItems(d.doc, all), atFrame: 20 })],
      ["副本：叠加", () => d.dispatch({ type: "item.duplicate", itemId: c })],
      ["副本：主轨", () => d.dispatch({ type: "item.duplicate", itemId: a })],
      ["副本：字幕", () => d.dispatch({ type: "item.duplicate", itemId: cap.id })],
      ["拖入素材", () => void d.addAssetToTimeline(asset("n"), { trackId: "V3", startFrame: 40 })],
      ["拖入主轨", () => void d.addAssetToTimeline(asset("n2"), { trackId: "V1", startFrame: 40 })],
      ["拖动", () => d.dispatch({ type: "item.move", itemId: c, startFrame: 45, trackId: "V1" })],
      ["批量拖动", () => d.dispatch({ type: "item.moveBatch", moves: all.map((itemId) => ({ itemId, startFrame: 15 })) })],
    ];
    for (const [what, run] of steps) {
      const before = d.doc;
      run();
      assert.notEqual(d.doc, before, what);
      if (what !== "批量拖动") assert.deepEqual(clashes(d.doc), [], `${what}（磁吸 ${magnetic}）`);
    }
    const captions = tl(d.doc).items.filter((i) => i.kind === "text");
    assert.ok(captions.length > 2 && captions.every((i) => usesCaptionStyle(tl(d.doc), i.trackId)), "字幕换轨道后仍是字幕样式");
  }
});

test("inserting linked picture and sound into the main track keeps them on their tracks", () => {
  const { doc, a } = source();
  const d = makeDraft(doc);
  const pair = tl(d.doc).items.filter((i) => i.id === a || i.kind === "audio").map((i) => i.id);
  const tracks = tl(d.doc).trackOrder.length;
  d.dispatch({ type: "item.paste", clip: copyItems(d.doc, pair), atFrame: 0 });
  assert.deepEqual(clashes(d.doc), []);
  assert.equal(tl(d.doc).trackOrder.length, tracks, "磁吸已让出位置，不需要新轨道");
});

test("packing next to a muted track that stays in use explains why it is refused", () => {
  const { doc, a, b, c } = source();
  const d = makeDraft(doc);
  assert.equal(packRefusal(d.doc, tl(d.doc), [a, c]), null);
  d.dispatch({ type: "track.toggleFlag", trackId: "V1", flag: "muted" });
  assert.match(packRefusal(d.doc, tl(d.doc), [a, c])!, /V1 轨道已静音/);
  assert.equal(packRefusal(d.doc, tl(d.doc), [a, b, c]), null, "整条轨道一起打包没有影响");
});

test("a title pasted from a missing track does not turn into a caption", () => {
  const d = makeDraft(createLocalProjectDoc("A"));
  d.dispatch({ type: "item.addToNewTrack", kind: "caption", item: buildTextClip(d.doc, "标题", 0) });
  const title = tl(d.doc).items[0];
  assert.ok(!usesCaptionStyle(tl(d.doc), title.trackId));
  const to = makeDraft(createLocalProjectDoc("B"));
  to.dispatch({ type: "item.paste", clip: copyItems(d.doc, [title.id]), atFrame: 0 });
  const pasted = tl(to.doc).items[0];
  assert.ok(tl(to.doc).tracks[pasted.trackId] && !usesCaptionStyle(tl(to.doc), pasted.trackId));
});
