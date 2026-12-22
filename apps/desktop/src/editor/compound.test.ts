import assert from "node:assert/strict";
import test from "node:test";
import { buildClipFromAsset } from "./commands.ts";
import { flattenTimeline, flattenTimelineFull } from "./compound.ts";
import { createLocalProjectDoc, defaultClipTransform, getActiveTimeline, type ProjectDoc, type Timeline, type TimelineItem } from "./types.ts";

const asset = { id: "talk", kind: "video" as const, name: "t.mp4", src: "/t.mp4", durationSec: 60 };

function clip(doc: ProjectDoc, id: string, track: string, start: number, dur: number, src = 0): TimelineItem {
  return { ...buildClipFromAsset(doc, asset, { trackId: track }), id, startFrame: start, durationInFrames: dur, srcInFrame: src };
}

/** 主时间轴：V1 上 a [0,90)、复合片段 C [90,210)（从子时间轴第 30 帧开始）；子时间轴：V1 x [0,100) 源 500、V2 y [50,150) */
function setup() {
  const doc = createLocalProjectDoc("复合片段");
  const main = getActiveTimeline(doc);
  const sub: Timeline = { ...main, id: "sub1", name: "复合片段 1", isCompound: true, items: [] };
  sub.items = [clip(doc, "x", "V1", 0, 100, 500), clip(doc, "y", "V2", 50, 100, 0)];
  const c: TimelineItem = { ...clip(doc, "C", "V1", 90, 120, 30), kind: "sequence", sourceAssetId: "sub1", label: "复合片段" };
  const tl: Timeline = { ...main, items: [clip(doc, "a", "V1", 0, 90), c] };
  const full: ProjectDoc = { ...doc, timelines: [tl, sub] };
  return { doc: full, tl };
}

test("flatten places inner clips at the compound position, trimmed to its range", () => {
  const { doc, tl } = setup();
  const flat = flattenTimeline(doc, tl);
  const get = (id: string) => flat.items.find((i) => i.id === id)!;
  assert.ok(!flat.items.some((i) => i.kind === "sequence"), "复合片段本身被展开");
  assert.deepEqual([get("a").startFrame, get("a").durationInFrames], [0, 90]);
  // x 子时间轴 [0,100) ∩ [30,150) = [30,100) → 主时间轴 [90, 160)，源入点 500 + 30
  const x = get("C::x");
  assert.deepEqual([x.startFrame, x.durationInFrames, x.srcInFrame], [90, 70, 530]);
  // y [50,150) 完全在范围内 → [110, 210)
  const y = get("C::y");
  assert.deepEqual([y.startFrame, y.durationInFrames], [110, 100]);
  // 内层轨道插在复合片段所在轨道之上，保持内部层级（V2 在 V1 上面）
  const ix = flat.trackOrder.indexOf(x.trackId);
  const iy = flat.trackOrder.indexOf(y.trackId);
  assert.ok(iy < ix && ix < flat.trackOrder.indexOf("V1"));
  assert.ok(flat.tracks[x.trackId].locked, "虚拟轨道只读");
  assert.equal(flattenTimeline(doc, doc.timelines[1]), doc.timelines[1], "没有复合片段时原样返回");
});

test("outer transform, opacity, volume and nesting compose", () => {
  const { doc, tl } = setup();
  const c = tl.items.find((i) => i.id === "C")!;
  c.transform = { ...defaultClipTransform(), x: 10, scaleX: 0.5, scaleY: 0.5, opacity: 0.5 };
  c.volume = 0.5;
  const sub = doc.timelines[1];
  sub.items[0].transform = { ...defaultClipTransform(), x: 20, opacity: 0.8 };
  // 二层嵌套：子时间轴里再放一个复合片段指向 sub2
  const sub2: Timeline = { ...sub, id: "sub2", items: [clip(doc, "z", "V1", 0, 40, 900)] };
  sub.items.push({ ...clip(doc, "C2", "V1", 100, 40, 0), kind: "sequence", sourceAssetId: "sub2" });
  doc.timelines.push(sub2);
  const flat = flattenTimeline(doc, tl);
  const x = flat.items.find((i) => i.id === "C::x")!;
  assert.ok(Math.abs(x.transform.x - (10 + 20 * 0.5)) < 1e-9, "内层位移被外层缩放后再平移");
  assert.equal(x.transform.scaleX, 0.5);
  assert.equal(x.transform.opacity, 0.4);
  assert.equal(x.volume, 0.5);
  const z = flat.items.find((i) => i.id === "C::C2::z")!;
  assert.deepEqual([z.startFrame, z.durationInFrames, z.srcInFrame], [160, 40, 900], "二层嵌套展开到正确位置");
});

test("transform composition handles rotation in pixel space", () => {
  const { doc, tl } = setup();
  const c = tl.items.find((i) => i.id === "C")!;
  c.transform = { ...defaultClipTransform(), rotation: 90 };
  doc.timelines[1].items[0].transform = { ...defaultClipTransform(), x: 25 };
  const r = flattenTimeline(doc, tl).items.find((i) => i.id === "C::x")!.transform;
  // 右移 480px 旋转 90° → 下移 480px = 1080 的 44.44%（画布 1920x1080）
  assert.ok(Math.abs(r.x) < 1e-3, `${r.x}`);
  assert.ok(Math.abs(r.y - (480 / 1080) * 100) < 1e-3, `${r.y}`);
  assert.equal(r.rotation, 90);
});

test("pack then unpack round-trips; flattened preview equals the original layout", async () => {
  const { makeDraft } = await import("./commands.ts");
  const draft = makeDraft(createLocalProjectDoc("打包"));
  draft.dispatch({ type: "tl.setMagnetic", enabled: false });
  const a = draft.addAssetToTimeline(asset, { trackId: "V1", startFrame: 0 });
  draft.dispatch({ type: "item.update", itemId: a.id, patch: { durationInFrames: 90 } });
  const b = draft.addAssetToTimeline(asset, { trackId: "V1", startFrame: 90 });
  draft.dispatch({ type: "item.update", itemId: b.id, patch: { durationInFrames: 60, srcInFrame: 300 } });
  const over = draft.addAssetToTimeline(asset, { trackId: "V2", startFrame: 100 });
  draft.dispatch({ type: "item.update", itemId: over.id, patch: { durationInFrames: 30, transform: { ...defaultClipTransform(), x: 20 } } });
  draft.dispatch({ type: "tl.setMagnetic", enabled: true });
  const before = getActiveTimeline(draft.doc).items.map((i) => [i.startFrame, i.durationInFrames, i.srcInFrame]);

  draft.dispatch({ type: "item.packCompound", itemIds: [b.id, over.id], compoundId: "CMP", subTimelineId: "subX" });
  const tl = getActiveTimeline(draft.doc);
  const c = tl.items.find((i) => i.id === "CMP")!;
  assert.equal(c.kind, "sequence");
  assert.deepEqual([c.trackId, c.startFrame, c.durationInFrames], ["V1", 90, 60], "复合片段放在最下层视频轨，覆盖选中范围");
  assert.equal(tl.items.length, 2);
  assert.ok(draft.doc.timelines.find((t) => t.id === "subX")?.isCompound);
  // 展开后与打包前的片段布局一致（预览不变）
  const flat = flattenTimeline(draft.doc, tl);
  const layout = flat.items.map((i) => [i.startFrame, i.durationInFrames, i.srcInFrame]).sort();
  assert.deepEqual(layout, [...before].sort());

  draft.dispatch({ type: "item.unpackCompound", itemId: "CMP", idSuffix: "u" });
  const back = getActiveTimeline(draft.doc);
  assert.deepEqual(back.items.map((i) => [i.startFrame, i.durationInFrames, i.srcInFrame]).sort(), [...before].sort());
  assert.equal(back.items.find((i) => i.id === `${over.id}_u`)?.trackId, "V2", "放回原轨道");
  assert.equal(back.items.find((i) => i.id === `${over.id}_u`)?.transform.x, 20);
  assert.ok(!draft.doc.timelines.some((t) => t.id === "subX"), "没有引用的子时间轴被删除");
});

test("outer keyframes animate inner clips frame by frame (baked)", async () => {
  const { evalTransform } = await import("./keyframes.ts");
  const { doc, tl } = setup();
  const c = tl.items.find((i) => i.id === "C")!;
  // 外层透明度 0 → 1（复合片段内 0 → 120 帧线性），内层 x 自带位移动画
  c.transform = { ...defaultClipTransform(), keyframes: [
    { frame: 0, prop: "opacity", value: 0, easing: "linear" },
    { frame: 120, prop: "opacity", value: 1, easing: "linear" },
  ] };
  doc.timelines[1].items[1].transform = { ...defaultClipTransform(), keyframes: [
    { frame: 0, prop: "x", value: 0, easing: "linear" },
    { frame: 100, prop: "x", value: 50, easing: "linear" },
  ] };
  const flat = flattenTimeline(doc, tl);
  const y = flat.items.find((i) => i.id === "C::y")!; // 主时间轴 [110,210) → 复合片段内 20..120
  for (const f of [0, 10, 41, 99]) {
    const t = evalTransform(y.transform, f);
    assert.ok(Math.abs(t.opacity - (20 + f) / 120) < 0.01, `外层透明度按帧变化 @${f}`);
    assert.ok(Math.abs(t.x - f * 0.5) < 0.01, `内层动画保留 @${f}`);
  }
  // 只烘焙有动画的属性组（这里只有画面变换组，没有调色 / 音量关键帧）
  const x = flat.items.find((i) => i.id === "C::x")!;
  assert.ok((x.transform.keyframes ?? []).every((k) => ["x", "y", "scale", "rotation", "opacity"].includes(k.prop)));
});

test("outer filters multiply and constant speed compresses inner timing", () => {
  const { doc, tl } = setup();
  const c = tl.items.find((i) => i.id === "C")!;
  c.filters = { brightness: 1.2, contrast: 1, saturation: 0, blur: 0 };
  c.playbackRate = 2;
  c.durationInFrames = 60; // 2 倍速：60 帧覆盖子时间轴 [30,150)
  doc.timelines[1].items[0].filters = { brightness: 1.5, contrast: 1, saturation: 1, blur: 0 };
  const flat = flattenTimeline(doc, tl);
  const x = flat.items.find((i) => i.id === "C::x")!;
  const y = flat.items.find((i) => i.id === "C::y")!;
  assert.ok(Math.abs(x.filters.brightness - 1.8) < 1e-5, "单精度计算（与导出同一份代码）");
  assert.equal(x.filters.saturation, 0);
  // x 子时间轴 [30,100) → 复合片段内 [0,35)，y [50,150) → [10,60)
  assert.deepEqual([x.startFrame, x.durationInFrames, x.srcInFrame, x.playbackRate], [90, 35, 530, 2]);
  assert.deepEqual([y.startFrame, y.durationInFrames, y.playbackRate], [100, 50, 2]);
});

test("breadcrumb path and playhead mapping in and out of a compound", async () => {
  const { compoundPath, frameInsideCompound, frameInAncestor } = await import("./compound.ts");
  const { doc, tl } = setup();
  const c = tl.items.find((i) => i.id === "C")!;
  assert.deepEqual(compoundPath(doc, "sub1").map((p) => p.id), [tl.id, "sub1"]);
  assert.deepEqual(compoundPath(doc, tl.id).map((p) => p.id), [tl.id]);
  // 外层第 100 帧 = 复合片段内第 10 帧 = 子时间轴第 40 帧
  assert.equal(frameInsideCompound(doc, c, 100), 40);
  assert.equal(frameInsideCompound(doc, c, 0), 30, "播放头在片段前面时取入点");
  assert.equal(frameInAncestor(doc, "sub1", tl.id, 40), 100);
  assert.equal(frameInAncestor(doc, "sub1", tl.id, 5000), 209, "超出范围时停在片段末尾");
});

test("cached per-compound flatten matches the engine's full flatten", () => {
  const { doc, tl } = setup();
  const sub = doc.timelines[1];
  const sub2: Timeline = { ...sub, id: "sub2", items: [clip(doc, "z", "V1", 0, 40, 900)] };
  sub.items.push({ ...clip(doc, "C2", "V1", 100, 40, 0), kind: "sequence", sourceAssetId: "sub2" });
  doc.timelines.push(sub2);
  tl.items.find((i) => i.id === "C")!.transform = {
    ...defaultClipTransform(),
    keyframes: [
      { frame: 0, prop: "opacity", value: 0, easing: "linear" },
      { frame: 60, prop: "opacity", value: 1, easing: "linear" },
    ],
  };
  // 比较展开出的虚拟片段 / 虚拟轨道内容，以及全部片段与轨道的顺序（普通片段保留原对象，表示形式可以不同）
  const norm = (t: Timeline) =>
    JSON.parse(
      JSON.stringify({
        order: t.items.map((i) => i.id),
        virtual: t.items.filter((i) => i.id.includes("::")),
        trackOrder: t.trackOrder,
        virtualTracks: Object.fromEntries(Object.entries(t.tracks).filter(([id]) => id.includes("::"))),
        transitions: t.transitions,
      })
    );
  const cached = flattenTimeline(doc, tl);
  assert.deepEqual(norm(cached), norm(flattenTimelineFull(doc, tl)));
  // 只改普通片段：复合片段的展开结果直接复用（同一批对象）
  const tl2: Timeline = { ...tl, items: tl.items.map((i) => (i.id === "a" ? { ...i, volume: 0.5 } : i)) };
  const again = flattenTimeline({ ...doc, timelines: [tl2, ...doc.timelines.slice(1)] }, tl2);
  assert.equal(again.items.find((i) => i.id === "C::x"), cached.items.find((i) => i.id === "C::x"));
  // 改了子时间轴：重新展开
  const sub1b: Timeline = { ...sub, items: sub.items.map((i) => (i.id === "x" ? { ...i, srcInFrame: 510 } : i)) };
  const doc3 = { ...doc, timelines: [tl, sub1b, ...doc.timelines.slice(2)] };
  assert.deepEqual(norm(flattenTimeline(doc3, tl)), norm(flattenTimelineFull(doc3, tl)));
  assert.equal(flattenTimeline(doc3, tl).items.find((i) => i.id === "C::x")!.srcInFrame, 540);
});
