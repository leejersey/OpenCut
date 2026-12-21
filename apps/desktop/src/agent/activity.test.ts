import assert from "node:assert/strict";
import test from "node:test";
import { applyActivityEvent, currentActivity, formatMs, type ActivityStep } from "./activity.ts";

test("tool start/end and messages fold into steps; status bar follows the latest activity", () => {
  let s: ActivityStep[] = [];
  s = applyActivityEvent(s, { kind: "message", text: "我先读取逐字稿" }, 1000);
  s = applyActivityEvent(s, { kind: "tool", phase: "start", callId: 1, tool: "read_script", label: "读取剪辑脚本" }, 2000);
  assert.equal(currentActivity(s, 5000).text, "正在读取剪辑脚本…");
  assert.equal(currentActivity(s, 5000).idleSec, 3);
  s = applyActivityEvent(s, { kind: "tool", phase: "end", callId: 1, tool: "read_script", ok: true, ms: 800 }, 2800);
  assert.equal(s[1].status, "ok");
  assert.equal(currentActivity(s, 12_800).text, "读取剪辑脚本完成，思考下一步…");
  assert.equal(currentActivity(s, 12_800).idleSec, 10);
  s = applyActivityEvent(s, { kind: "tool", phase: "start", callId: 2, tool: "validate_timeline", label: "自查时间轴" }, 13_000);
  s = applyActivityEvent(s, { kind: "tool", phase: "end", callId: 2, tool: "validate_timeline", ok: false, ms: 50, summary: "未找到活跃时间轴" }, 13_050);
  assert.equal(s[2].status, "error");
  assert.equal(s[2].summary, "未找到活跃时间轴");
  assert.equal(currentActivity(s, 14_000).toolCount, 2);
  // 重复的阶段说明不重复显示；未知结束事件忽略
  assert.equal(applyActivityEvent(s, { kind: "tool", phase: "end", callId: 99, tool: "x", ok: true, ms: 1 }, 0), s);
  const m = applyActivityEvent(s, { kind: "message", text: "好" }, 1);
  assert.equal(applyActivityEvent(m, { kind: "message", text: "好" }, 2), m);
  assert.equal(formatMs(450), "450ms");
  assert.equal(formatMs(12_340), "12.3s");
  assert.equal(formatMs(125_000), "2m5s");
});
