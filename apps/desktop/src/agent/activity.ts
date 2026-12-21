/**
 * Agent 执行过程：把后端 `agent-activity` 事件（工具开始 / 结束、阶段说明、思考摘要）归并成步骤列表，
 * 供 AI 面板实时显示「正在做什么」与已完成步骤。
 */

export type ActivityEvent =
  | { kind: "tool"; phase: "start"; callId: number; tool: string; label: string; detail?: string | null }
  | { kind: "tool"; phase: "end"; callId: number; tool: string; ok: boolean; ms: number; summary?: string | null }
  | { kind: "message"; text: string }
  | { kind: "thinking"; text: string };

export interface ActivityStep {
  id: string;
  kind: "tool" | "message" | "thinking";
  label: string;
  detail?: string;
  summary?: string;
  status: "running" | "ok" | "error" | "info";
  startedAt: number;
  ms?: number;
}

/** 列表最多保留的步骤数（超长任务只保留最近的） */
export const MAX_STEPS = 200;

export function applyActivityEvent(steps: ActivityStep[], ev: ActivityEvent, now: number): ActivityStep[] {
  if (ev.kind === "tool" && ev.phase === "start") {
    const next: ActivityStep = {
      id: `t${ev.callId}`,
      kind: "tool",
      label: ev.label || ev.tool,
      detail: ev.detail ?? undefined,
      status: "running",
      startedAt: now,
    };
    return [...steps, next].slice(-MAX_STEPS);
  }
  if (ev.kind === "tool" && ev.phase === "end") {
    const id = `t${ev.callId}`;
    if (!steps.some((s) => s.id === id)) return steps;
    return steps.map((s) =>
      s.id === id ? { ...s, status: ev.ok ? "ok" : "error", ms: ev.ms, summary: ev.summary ?? undefined } : s
    );
  }
  if (ev.kind === "message" || ev.kind === "thinking") {
    const text = ev.text.trim();
    if (!text) return steps;
    const last = steps[steps.length - 1];
    if (last && last.kind === ev.kind && last.label === text) return steps;
    return [...steps, { id: `m${now}_${steps.length}`, kind: ev.kind, label: text, status: "info", startedAt: now } satisfies ActivityStep].slice(-MAX_STEPS);
  }
  return steps;
}

/** 状态栏文字：正在执行的工具 > 最近的阶段说明；idleSec = 距最后一个事件的秒数（模型思考时长） */
export function currentActivity(steps: ActivityStep[], now: number): { text: string | null; idleSec: number; toolCount: number } {
  const toolCount = steps.filter((s) => s.kind === "tool").length;
  const running = [...steps].reverse().find((s) => s.kind === "tool" && s.status === "running");
  if (running) {
    return {
      text: `正在${running.label}${running.detail ? `（${running.detail}）` : ""}…`,
      idleSec: Math.floor((now - running.startedAt) / 1000),
      toolCount,
    };
  }
  const last = steps[steps.length - 1];
  if (!last) return { text: null, idleSec: 0, toolCount };
  const lastAt = last.startedAt + (last.ms ?? 0);
  const idleSec = Math.max(0, Math.floor((now - lastAt) / 1000));
  if (last.kind === "message") {
    const t = last.label.length > 40 ? `${last.label.slice(0, 40)}…` : last.label;
    return { text: t, idleSec, toolCount };
  }
  return { text: last.kind === "tool" ? `${last.label}完成，思考下一步…` : "思考中…", idleSec, toolCount };
}

export function formatMs(ms: number): string {
  if (ms < 1000) return `${Math.max(0, Math.round(ms))}ms`;
  const s = ms / 1000;
  return s < 60 ? `${s.toFixed(1)}s` : `${Math.floor(s / 60)}m${Math.round(s % 60)}s`;
}
