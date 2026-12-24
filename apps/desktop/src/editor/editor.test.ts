import assert from "node:assert/strict";
import test from "node:test";
import { copyItems } from "./clipboard.ts";
import { aspectOf, canvasSizeFor, portraitInLandscape } from "./canvas.ts";
import { makeDraft } from "./commands.ts";
import { createEditorHistory, historyReduce } from "./reducer.ts";
import { findAdjacentEditPoint } from "./shortcuts.ts";
import { collectTimelineSnapPoints, snapMoveRange } from "./snap.ts";
import {
  createLocalProjectDoc,
  formatTimecode,
  getActiveTimeline,
  type MediaAsset,
} from "./types.ts";

const sampleVideo: MediaAsset = {
  id: "asset_v1",
  kind: "video",
  name: "talking_head.mp4",
  src: "/tmp/talking_head.mp4",
  originalFilePath: "/tmp/talking_head.mp4",
  durationSec: 10,
  width: 1920,
  height: 1080,
  fps: 30,
};

test("split preserves srcInFrame and duration across playbackRate", () => {
  const base = createLocalProjectDoc("测试切分");
  const draft = makeDraft(base);
  const clip = draft.addAssetToTimeline(sampleVideo, { trackId: "V1", startFrame: 0 });
  draft.dispatch({ type: "item.update", itemId: clip.id, patch: { playbackRate: 2 } });
  draft.dispatch({
    type: "item.split",
    itemId: clip.id,
    splitFrame: 90,
    rightItemId: "clip_right",
  });

  const tl = getActiveTimeline(draft.doc);
  assert.equal(tl.items.length, 2);
  assert.equal(tl.items[0].durationInFrames, 90);
  assert.equal(tl.items[1].id, "clip_right");
  assert.equal(tl.items[1].startFrame, 90);
  assert.equal(tl.items[1].durationInFrames, 210);
  assert.equal(tl.items[1].srcInFrame, 180);
});

test("trimLeft updates srcInFrame and refuses negative source frame", () => {
  const base = createLocalProjectDoc("测试修剪");
  const draft = makeDraft(base);
  draft.dispatch({ type: "tl.setMagnetic", enabled: false }); // 测试自由摆放语义
  const clip = draft.addAssetToTimeline(sampleVideo, { trackId: "V1", startFrame: 30 });
  draft.dispatch({ type: "item.trimLeft", itemId: clip.id, newStartFrame: 60 });

  let tl = getActiveTimeline(draft.doc);
  assert.equal(tl.items[0].startFrame, 60);
  assert.equal(tl.items[0].srcInFrame, 30);
  assert.equal(tl.items[0].durationInFrames, 270);

  // 向左拖过初始入点 30 帧，应自动停在 30（srcInFrame = 0）
  draft.dispatch({ type: "item.trimLeft", itemId: clip.id, newStartFrame: 5 });
  tl = getActiveTimeline(draft.doc);
  assert.equal(tl.items[0].startFrame, 30);
  assert.equal(tl.items[0].srcInFrame, 0);
});

test("history gesture merges continuous drag into a single undo step", () => {
  const base = createLocalProjectDoc("测试手势历史");
  const draft = makeDraft(base);
  draft.dispatch({ type: "tl.setMagnetic", enabled: false }); // 测试自由摆放语义
  const clip = draft.addAssetToTimeline(sampleVideo, { trackId: "V1", startFrame: 0 });
  const initialDoc = draft.doc;

  let h = createEditorHistory(initialDoc);
  h = historyReduce(h, { type: "history.beginGesture" });
  h = historyReduce(h, { type: "item.move", itemId: clip.id, startFrame: 15 });
  h = historyReduce(h, { type: "item.move", itemId: clip.id, startFrame: 42 });
  h = historyReduce(h, { type: "item.move", itemId: clip.id, startFrame: 120 });
  h = historyReduce(h, { type: "history.endGesture" });

  assert.equal(h.past.length, 1);
  assert.equal(getActiveTimeline(h.present).items[0].startFrame, 120);

  h = historyReduce(h, { type: "undo" });
  assert.equal(getActiveTimeline(h.present).items[0].startFrame, 0);
  assert.equal(h.future.length, 1);

  h = historyReduce(h, { type: "redo" });
  assert.equal(getActiveTimeline(h.present).items[0].startFrame, 120);
});

test("snap prefers playhead and snaps clip edges cleanly", () => {
  const base = createLocalProjectDoc("测试吸附");
  const draft = makeDraft(base);
  draft.addAssetToTimeline(sampleVideo, { trackId: "V1", startFrame: 0 });
  const tl = getActiveTimeline(draft.doc);

  const points = collectTimelineSnapPoints(tl, { playheadFrame: 150 });
  const hitPlayhead = snapMoveRange(points, 146, 60, 8);
  assert.equal(hitPlayhead.frame, 150);
  assert.equal(hitPlayhead.snappedTo?.type, "playhead");

  // 片段右边缘吸附到现有片段末端 300 帧
  const hitEnd = snapMoveRange(points, 243, 60, 8);
  assert.equal(hitEnd.frame, 240);
  assert.equal(hitEnd.guideFrame, 300);
});

test("draft commit replays atomically as single undoable batch", () => {
  const base = createLocalProjectDoc("测试 Draft 原子回放");
  const draft = makeDraft(base);
  const clip = draft.addAssetToTimeline(sampleVideo, { trackId: "V1", startFrame: 0 });
  draft.splitAt(clip.id, 120);
  const committed = draft.commit();

  let h = createEditorHistory(base);
  h = historyReduce(h, { type: "batch", actions: committed.actions });
  assert.equal(h.past.length, 1);
  assert.equal(getActiveTimeline(h.present).items.length, 2);

  h = historyReduce(h, { type: "undo" });
  assert.equal(getActiveTimeline(h.present).items.length, 0);
  assert.equal(formatTimecode(95, 30), "00:00:03:05");
});

test("cross-track move, moveBatch, rippleDelete and paste work like a pro NLE", () => {
  const base = createLocalProjectDoc("自由剪辑交互测试");
  const draft = makeDraft(base);
  draft.dispatch({ type: "tl.setMagnetic", enabled: false }); // 测试自由摆放语义
  const c1 = draft.addAssetToTimeline(sampleVideo, { trackId: "V1", startFrame: 0 });
  const c2 = draft.addAssetToTimeline(sampleVideo, { trackId: "V1", startFrame: 300 });

  let h = createEditorHistory(draft.doc);

  // 1. 跨轨拖动到 V2（合法）与拖到 A1（非法应自动拒绝）
  h = historyReduce(h, { type: "item.move", itemId: c1.id, startFrame: 30, trackId: "V2" });
  assert.equal(getActiveTimeline(h.present).items.find((i) => i.id === c1.id)?.trackId, "V2");
  h = historyReduce(h, { type: "item.move", itemId: c1.id, startFrame: 30, trackId: "A1" });
  assert.equal(getActiveTimeline(h.present).items.find((i) => i.id === c1.id)?.trackId, "V2");

  // 2. 批量移动 c1 + c2 保持相对偏移
  h = historyReduce(h, {
    type: "item.moveBatch",
    moves: [
      { itemId: c1.id, startFrame: 60, trackId: "V1" },
      { itemId: c2.id, startFrame: 360, trackId: "V1" },
    ],
  });
  let tl = getActiveTimeline(h.present);
  assert.equal(tl.items.find((i) => i.id === c1.id)?.startFrame, 60);
  assert.equal(tl.items.find((i) => i.id === c2.id)?.startFrame, 360);

  // 3. 波纹删除 c1 后，同轨右侧 c2 自动左移 300 帧填补空隙
  h = historyReduce(h, { type: "item.rippleDelete", itemIds: [c1.id] });
  tl = getActiveTimeline(h.present);
  assert.equal(tl.items.length, 1);
  assert.equal(tl.items[0].id, c2.id);
  assert.equal(tl.items[0].startFrame, 60);

  // 4. 复制并粘贴到第 500 帧
  h = historyReduce(h, { type: "item.paste", clip: copyItems(h.present, [tl.items[0].id]), atFrame: 500 });
  tl = getActiveTimeline(h.present);
  assert.equal(tl.items.length, 2);
  assert.equal(tl.items[1].startFrame, 500);

  // 5. 未选中片段时在播放头（550 帧）执行批量全轨切分（⇧⌘B）
  h = historyReduce(h, { type: "select", itemIds: [] });
  h = historyReduce(h, { type: "item.splitAtPlayhead", frame: 550, allTracks: true });
  tl = getActiveTimeline(h.present);
  assert.equal(tl.items.length, 3);
});

test("Jianying shortcuts actions: Q/W ripple trim, V toggle disabled, M markers and edit point jump", () => {
  const base = createLocalProjectDoc("剪映功能测试");
  const draft = makeDraft(base);
  const c1 = draft.addAssetToTimeline(sampleVideo, { trackId: "V1", startFrame: 0 }); // 0..300
  const c2 = draft.addAssetToTimeline(sampleVideo, { trackId: "V1", startFrame: 300 }); // 300..600

  let h = createEditorHistory(draft.doc);

  // Q 向左快裁（在 90 帧裁掉左侧 0..90，并波纹贴齐 c1 回 0、c2 前移到 210）
  h = historyReduce(h, { type: "select", itemIds: [c1.id] });
  h = historyReduce(h, { type: "item.trimToPlayheadLeft", frame: 90, ripple: true });
  let tl = getActiveTimeline(h.present);
  assert.equal(tl.items[0].startFrame, 0);
  assert.equal(tl.items[0].durationInFrames, 210);
  assert.equal(tl.items[0].srcInFrame, 90);
  assert.equal(tl.items[1].startFrame, 210);

  // W 向右快裁（在 150 帧裁掉 c1 右侧 150..210，并波纹拉近 c2 至 150）
  h = historyReduce(h, { type: "item.trimToPlayheadRight", frame: 150, ripple: true });
  tl = getActiveTimeline(h.present);
  assert.equal(tl.items[0].durationInFrames, 150);
  assert.equal(tl.items[1].startFrame, 150);

  // V 启用/停用片段
  h = historyReduce(h, { type: "item.toggleDisabled", itemIds: [c1.id] });
  assert.equal(getActiveTimeline(h.present).items[0].disabled, true);
  h = historyReduce(h, { type: "item.toggleDisabled", itemIds: [c1.id] });
  assert.equal(getActiveTimeline(h.present).items[0].disabled, false);

  // M 添加标记 + ↑ / ↓ 剪辑点导航
  h = historyReduce(h, { type: "marker.add", fromFrame: 75, label: "卡点" });
  tl = getActiveTimeline(h.present);
  assert.equal(tl.markers.length, 1);
  assert.equal(findAdjacentEditPoint(tl, 0, "next"), 75);
  assert.equal(findAdjacentEditPoint(tl, 75, "next"), 150);
  assert.equal(findAdjacentEditPoint(tl, 150, "prev"), 75);

  // ⌘A 全选
  h = historyReduce(h, { type: "selectAll" });
  assert.equal(getActiveTimeline(h.present).selectedIds.length, 2);
});

test("external MCP edits push into undo history and revert cleanly with Cmd+Z", () => {
  const base = createLocalProjectDoc("外部 AI 撤销测试");
  const draft = makeDraft(base);
  const c1 = draft.addAssetToTimeline(sampleVideo, { trackId: "V1", startFrame: 0 });
  const beforeAi = draft.doc;

  const aiDraft = makeDraft(beforeAi);
  aiDraft.dispatch({ type: "item.split", itemId: c1.id, splitFrame: 120 });
  const afterAi = { ...aiDraft.doc, revision: beforeAi.revision + 1 };

  let h = createEditorHistory(beforeAi);
  h = historyReduce(h, { type: "doc.applyExternal", doc: afterAi });
  assert.equal(h.past.length, 1);
  assert.equal(getActiveTimeline(h.present).items.length, 2);

  h = historyReduce(h, { type: "undo" });
  assert.equal(getActiveTimeline(h.present).items.length, 1);
  assert.equal(h.future.length, 1);

  h = historyReduce(h, { type: "redo" });
  assert.equal(getActiveTimeline(h.present).items.length, 2);
});

test("tl.setFps rescales clip frames and markers proportionally from 30fps to 60fps", () => {
  const base = createLocalProjectDoc("帧率切换测试");
  const draft = makeDraft(base);
  draft.dispatch({ type: "tl.setMagnetic", enabled: false }); // 测试自由摆放语义
  const clip = draft.addAssetToTimeline(sampleVideo, { trackId: "V1", startFrame: 30 });
  draft.dispatch({ type: "marker.add", fromFrame: 90, label: "节点" });

  let h = createEditorHistory(draft.doc);
  h = historyReduce(h, { type: "tl.setFps", fps: 60 });
  const tl = getActiveTimeline(h.present);
  assert.equal(tl.fps, 60);
  const moved = tl.items.find((i) => i.id === clip.id);
  assert.equal(moved?.startFrame, 60);
  assert.equal(moved?.durationInFrames, 600);
  assert.equal(tl.markers[0].fromFrame, 180);
});

test("transition.set adds a centered transition between adjacent clips and is pruned on delete", async () => {
  const { resolveTransitions } = await import("./transitions.ts");
  const base = createLocalProjectDoc("测试转场");
  const draft = makeDraft(base);
  const a = draft.addAssetToTimeline(sampleVideo, { trackId: "V1", startFrame: 0 });
  draft.dispatch({ type: "item.update", itemId: a.id, patch: { durationInFrames: 60 } });
  const b = draft.addAssetToTimeline(sampleVideo, { trackId: "V1", startFrame: 60 });
  draft.dispatch({ type: "transition.set", outgoingItemId: a.id, kind: "crossfade", durationInFrames: 20 });

  let tl = getActiveTimeline(draft.doc);
  assert.equal(tl.transitions.length, 1);
  const [r] = resolveTransitions(tl);
  assert.equal(r.incoming.id, b.id);
  assert.deepEqual([r.startFrame, r.cutFrame, r.endFrame], [50, 60, 70]);

  // 再次设置只更新类型 / 时长，不重复添加
  draft.dispatch({ type: "transition.set", outgoingItemId: a.id, kind: "wipe-left", durationInFrames: 10 });
  tl = getActiveTimeline(draft.doc);
  assert.equal(tl.transitions.length, 1);
  assert.equal(tl.transitions[0].type, "wipe-left");

  // 删除后一片段：转场随之清理
  draft.dispatch({ type: "item.remove", itemIds: [b.id] });
  assert.equal(getActiveTimeline(draft.doc).transitions.length, 0);
});

test("zoom presets keep the anchor fixed and keyframes survive split", async () => {
  const { applyZoomPreset, evalTransform } = await import("./keyframes.ts");
  const base = { x: 0, y: 0, scaleX: 1, scaleY: 1, rotation: 0, opacity: 1 };
  const punched = applyZoomPreset(base, "punch-in", 60, 0.15, [0.5, 0.4]);
  // 画面坐标 uv = (p - 0.5)·s + 0.5 + t，锚点 0.4 放大后仍在 0.4（与 Rust 测试一致）
  const uv = (0.4 - 0.5) * punched.scaleY + 0.5 + punched.y / 100;
  assert.ok(Math.abs(uv - 0.4) < 1e-6);

  const draft = makeDraft(createLocalProjectDoc("测试缩放"));
  const clip = draft.addAssetToTimeline(sampleVideo, { trackId: "V1", startFrame: 0 });
  draft.dispatch({ type: "item.update", itemId: clip.id, patch: { durationInFrames: 101 } });
  draft.dispatch({ type: "zoom.apply", itemIds: [clip.id], preset: "slow-zoom-in", amount: 0.1 });
  const zoomed = getActiveTimeline(draft.doc).items[0];
  const at40 = evalTransform(zoomed.transform, 40).scaleX;
  assert.ok(at40 > 1 && at40 < 1.1);

  draft.dispatch({ type: "item.split", itemId: clip.id, splitFrame: 40 });
  const [left, right] = getActiveTimeline(draft.doc).items;
  assert.ok(Math.abs(evalTransform(left.transform, 40).scaleX - at40) < 1e-6);
  assert.ok(Math.abs(evalTransform(right.transform, 0).scaleX - at40) < 1e-6);
  assert.ok(Math.abs(evalTransform(right.transform, 60).scaleX - 1.1) < 1e-6);
});

test("zoom.jumpCuts alternates punch-in only across real jump cuts", () => {
  const draft = makeDraft(createLocalProjectDoc("测试跳剪推近"));
  const ids: string[] = [];
  // c1→c2 源连续；c2→c3、c3→c4 为跳剪
  for (const [start, src] of [[0, 0], [30, 30], [60, 120], [90, 200]] as const) {
    const c = draft.addAssetToTimeline(sampleVideo, { trackId: "V1", startFrame: start });
    draft.dispatch({ type: "item.update", itemId: c.id, patch: { durationInFrames: 30, srcInFrame: src } });
    ids.push(c.id);
  }
  draft.dispatch({ type: "zoom.jumpCuts", trackId: "V1", preset: "punch-in" });
  const scale = (id: string) => getActiveTimeline(draft.doc).items.find((i) => i.id === id)!.transform.scaleX;
  assert.deepEqual(ids.map((id) => Number(scale(id).toFixed(2))), [1, 1, 1.12, 1]);
});

test("captionStyle.set applies presets and patches, defaulting to boxed", async () => {
  const { captionStyleOf } = await import("./captions.ts");
  const draft = makeDraft(createLocalProjectDoc("测试字幕样式"));
  assert.equal(captionStyleOf(getActiveTimeline(draft.doc)).preset, "boxed");
  draft.dispatch({ type: "captionStyle.set", preset: "bold-yellow" });
  draft.dispatch({ type: "captionStyle.set", patch: { positionY: 0.7 } });
  const style = captionStyleOf(getActiveTimeline(draft.doc));
  assert.equal(style.color, "#FFD400");
  assert.equal(style.positionY, 0.7);
  assert.equal(style.strokeWidth, 0.14);
});

test("第一个画面决定画布横竖，之后加入的不再改变", () => {
  const base = createLocalProjectDoc("画布");
  const portrait = { ...sampleVideo, id: "asset_portrait", width: 1080, height: 1920 };
  const size = (doc: typeof base) => {
    const tl = getActiveTimeline(doc);
    return [tl.width, tl.height];
  };
  const draft = makeDraft(base);
  draft.addAssetToTimeline(portrait, { trackId: "V1", startFrame: 0 });
  assert.deepEqual(size(draft.doc), [1080, 1920]);
  assert.ok(getActiveTimeline(draft.doc).captionStyle!.fontScale < 0.05, "竖屏默认字号收小，一句话不折成三行");
  draft.addAssetToTimeline(sampleVideo, { trackId: "V1", startFrame: 900 });
  assert.deepEqual(size(draft.doc), [1080, 1920]);
});

test("切换画幅：短边不变、默认字幕跟着换、可撤回；竖拍素材在横屏画布里会提示", () => {
  const base = createLocalProjectDoc("画幅");
  const portrait = { ...sampleVideo, id: "asset_portrait", width: 1080, height: 1920 };
  const draft = makeDraft(base);
  draft.addAssetToTimeline(portrait, { trackId: "V1", startFrame: 0 });
  let h = createEditorHistory(draft.doc);
  const tl = () => getActiveTimeline(h.present);
  assert.equal(portraitInLandscape(tl(), h.present.assets), false);
  assert.equal(tl().captionStyle!.positionY, 0.74, "竖屏字幕避开平台底部的账号与文案");
  h = historyReduce(h, { type: "tl.setCanvas", ...canvasSizeFor("16:9", tl().width, tl().height)! });
  assert.deepEqual([tl().width, tl().height], [1920, 1080]);
  assert.equal(tl().captionStyle!.positionY, 0.86);
  assert.equal(portraitInLandscape(tl(), h.present.assets), true, "竖拍素材 + 横屏画布要提示");
  h = historyReduce(h, { type: "undo" });
  assert.deepEqual([tl().width, tl().height], [1080, 1920]);
  assert.deepEqual(canvasSizeFor("3:4", 1920, 1080), { width: 1080, height: 1440 });
  assert.deepEqual(canvasSizeFor("9:16", 3840, 2160), { width: 2160, height: 3840 });
  assert.equal(aspectOf(1080, 1350), "4:5");
  assert.equal(aspectOf(1000, 333), null);
});
