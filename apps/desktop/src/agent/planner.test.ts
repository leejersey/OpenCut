import assert from "node:assert/strict";
import test from "node:test";
import { runLocalIntentTurn } from "./planner.ts";
import { createEditorHistory, historyReduce } from "../editor/reducer.ts";
import { createLocalProjectDoc, getActiveTimeline } from "../editor/types.ts";

test("agent local intent produces reviewable draft proposal and applies atomically", () => {
  const base = createLocalProjectDoc("Agent 测试工程");
  const res = runLocalIntentTurn(base, "添加标题「AI 自动剪辑」", 30);

  assert.ok(res.proposal, "should produce a draft proposal");
  assert.equal(res.proposal.actions.length, 1);
  // 原始文档未被直接破坏
  assert.equal(getActiveTimeline(base).items.length, 0);
  // 草稿文档包含新标题
  assert.equal(getActiveTimeline(res.proposal.resultDoc).items.length, 1);
  assert.equal(getActiveTimeline(res.proposal.resultDoc).items[0].text, "AI 自动剪辑");

  // 批准后作为单步 Undo 应用
  let h = createEditorHistory(base);
  h = historyReduce(h, { type: "batch", actions: res.proposal.actions });
  assert.equal(h.past.length, 1);
  assert.equal(getActiveTimeline(h.present).items.length, 1);

  h = historyReduce(h, { type: "undo" });
  assert.equal(getActiveTimeline(h.present).items.length, 0);
});
