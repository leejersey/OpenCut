import assert from "node:assert/strict";
import test from "node:test";
import { formatDuration, relativeTime, snapshotTitle } from "./versions.ts";

test("snapshot titles and relative times", () => {
  assert.equal(snapshotTitle({ reason: "manual", label: "粗剪完成" }), "粗剪完成");
  assert.equal(snapshotTitle({ reason: "manual", label: null }), "手动保存的版本");
  assert.equal(snapshotTitle({ reason: "auto" }), "自动保存");
  assert.equal(snapshotTitle({ reason: "tool", label: "apply_script" }), "AI 按文字剪辑前");
  assert.equal(snapshotTitle({ reason: "tool", label: "批准 AI 草稿" }), "批准 AI 草稿前");
  assert.equal(snapshotTitle({ reason: "before-restore" }), "恢复旧版本前");
  const now = new Date(2026, 11, 21, 15, 0, 0);
  assert.equal(relativeTime(new Date(2026, 11, 21, 14, 59, 30).toISOString(), now), "刚刚");
  assert.equal(relativeTime(new Date(2026, 11, 21, 14, 45).toISOString(), now), "15 分钟前");
  assert.equal(relativeTime(new Date(2026, 11, 21, 12, 0).toISOString(), now), "3 小时前");
  assert.equal(relativeTime(new Date(2026, 11, 20, 9, 5).toISOString(), now), "昨天 09:05");
  assert.equal(relativeTime(new Date(2026, 10, 2, 18, 30).toISOString(), now), "11月2日 18:30");
  assert.equal(formatDuration(125.4), "2:05");
});
