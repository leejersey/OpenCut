import assert from "node:assert/strict";
import test from "node:test";
import { buildTextClip, makeDraft } from "./commands.ts";
import {
  captionAtFrame,
  captionItems,
  findWordMatches,
  replaceInCaptions,
  selectionToDeletions,
  wordAtFrame,
  wordRange,
  type TranscriptView,
} from "./transcriptView.ts";
import { createLocalProjectDoc, getActiveTimeline } from "./types.ts";

const view: TranscriptView = {
  trackId: "V1",
  stamp: "x",
  totalDurationSec: 10,
  rows: [
    {
      sn: 1,
      assetId: "a",
      sourceName: "a.mp4",
      pauseBeforeMs: 0,
      words: [
        { text: "大家", startFrame: 0, endFrame: 15 },
        { text: "好", startFrame: 15, endFrame: 24 },
        { text: "欢迎", startFrame: 24, endFrame: 40 },
      ],
    },
    {
      sn: 2,
      assetId: "a",
      sourceName: "a.mp4",
      pauseBeforeMs: 900,
      words: [
        { text: "嗯", startFrame: 60, endFrame: 70 },
        { text: "大家", startFrame: 70, endFrame: 85 },
        { text: "好。", startFrame: 85, endFrame: 95 },
      ],
    },
  ],
};

test("word lookup, range selection and deletion payload", () => {
  assert.equal(wordAtFrame(view, 20), "1:1");
  assert.equal(wordAtFrame(view, 50), null, "停顿里没有字");
  assert.deepEqual(wordRange(view, "1:2", "2:1"), ["1:2", "2:0", "2:1"]);
  assert.deepEqual(selectionToDeletions(["2:1", "1:2", "2:0"]), [
    { sn: 2, words: [0, 1] },
    { sn: 1, words: [2] },
  ]);
});

test("search matches across words and ignores punctuation", () => {
  assert.deepEqual(findWordMatches(view, "大家好"), [
    ["1:0", "1:1"],
    ["2:1", "2:2"],
  ]);
  assert.deepEqual(findWordMatches(view, "嗯"), [["2:0"]]);
  assert.deepEqual(findWordMatches(view, "家好欢"), [["1:0", "1:1", "1:2"]], "部分覆盖的字整个算进去");
  assert.deepEqual(findWordMatches(view, "  "), []);
});

test("caption list helpers", () => {
  const draft = makeDraft(createLocalProjectDoc("字幕"));
  draft.dispatch({ type: "item.add", item: { ...buildTextClip(draft.doc, "第二句 OpenCut", 90, 60), id: "c2" } });
  draft.dispatch({ type: "item.add", item: { ...buildTextClip(draft.doc, "第一句 opencut", 0, 60), id: "c1" } });
  const tl = getActiveTimeline(draft.doc);
  const caps = captionItems(tl);
  assert.deepEqual(caps.map((c) => c.id), ["c1", "c2"], "按时间排序");
  assert.equal(captionAtFrame(caps, 100), "c2");
  assert.equal(captionAtFrame(caps, 70), null);
  assert.deepEqual(replaceInCaptions(caps, "OpenCut", "开剪"), [{ itemId: "c2", text: "第二句 开剪" }], "区分大小写");
  assert.deepEqual(replaceInCaptions(caps, "", "x"), []);
});

test("edit payload, row moves and content signature", async () => {
  const { selectionToEdits, moveRow, transcriptSignature } = await import("./transcriptView.ts");
  assert.deepEqual(selectionToEdits(["1:2", "r|2|-1|4800|5200"], [2, 1]), {
    deletions: [{ sn: 1, words: [2] }],
    restores: [{ sn: 2, afterIndex: -1, startMs: 4800, endMs: 5200 }],
    order: [2, 1],
  });
  assert.deepEqual(moveRow([1, 2, 3], 3, 1), [3, 1, 2]);
  assert.deepEqual(moveRow([1, 2, 3], 1, null), [2, 3, 1]);

  const draft = makeDraft(createLocalProjectDoc("签名"));
  const clip = draft.addAssetToTimeline(
    { id: "v", kind: "video", name: "v.mp4", src: "/v.mp4", durationSec: 10 },
    { trackId: "V1", startFrame: 0 }
  );
  const sig = transcriptSignature(getActiveTimeline(draft.doc), "V1");
  draft.dispatch({ type: "item.update", itemId: clip.id, patch: { transform: { ...clip.transform, x: 30 } } });
  assert.equal(transcriptSignature(getActiveTimeline(draft.doc), "V1"), sig, "只改画面变换不需要刷新逐字稿");
  draft.dispatch({ type: "item.trimRight", itemId: clip.id, newEndFrame: 200 });
  assert.notEqual(transcriptSignature(getActiveTimeline(draft.doc), "V1"), sig);
});

test("caption replace options, timing, split and merge", async () => {
  const m = await import("./transcriptView.ts");
  const draft = makeDraft(createLocalProjectDoc("字幕2"));
  draft.dispatch({ type: "item.add", item: { ...buildTextClip(draft.doc, "Hello OpenCut，你好", 0, 60), id: "c1" } });
  draft.dispatch({ type: "item.add", item: { ...buildTextClip(draft.doc, "第 2 句 opencut", 90, 60), id: "c2" } });
  const caps = m.captionItems(getActiveTimeline(draft.doc));

  assert.deepEqual(
    m.replaceInCaptions(caps, "opencut", "开剪", {}).map((p) => p.text),
    ["Hello 开剪，你好", "第 2 句 开剪"],
    "默认不区分大小写"
  );
  assert.deepEqual(
    m.replaceInCaptions(caps, "第 (\\d) 句", "第$1段", { regex: true }).map((p) => p.text),
    ["第2段 opencut"]
  );
  assert.equal(typeof m.buildFindPattern("(", { regex: true }), "string", "坏正则返回错误信息");
  assert.equal(m.replaceInCaptions(caps, "(", "x", { regex: false }).length, 0, "非正则模式下括号按字面匹配");

  assert.equal(m.parseTimeInput("12.5", 30), 375);
  assert.equal(m.parseTimeInput("1:02", 30), 1860);
  assert.equal(m.parseTimeInput("00:00:02:15", 30), 75);
  assert.equal(m.parseTimeInput("abc", 30), null);

  assert.deepEqual(m.clampCaptionTiming(caps, "c1", 10, 120), { startFrame: 10, durationInFrames: 80 }, "不能盖住下一条");
  assert.deepEqual(m.clampCaptionTiming(caps, "c2", 30, 100), { startFrame: 60, durationInFrames: 40 }, "不能早于上一条结尾");
  assert.equal(m.clampCaptionTiming(caps, "c2", 100, 100), null);

  assert.deepEqual(m.splitCaptionText("Hello OpenCut，你好", 0.5), ["Hello", "OpenCut，你好"], "落在最近的空格上");
  assert.deepEqual(m.splitCaptionText("大家好，欢迎来到这里", 0.5), ["大家好，", "欢迎来到这里"], "落在附近的逗号上");
  assert.deepEqual(m.splitCaptionText("一二三四", 0.5), ["一二", "三四"]);
  assert.equal(m.joinCaptionText("Hello", "world"), "Hello world");
  assert.equal(m.joinCaptionText("你好，", "世界"), "你好，世界");
});
