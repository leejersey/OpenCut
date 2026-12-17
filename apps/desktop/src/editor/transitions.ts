import type { Timeline, TimelineItem, TransitionItem } from "./types.ts";

/** 支持的转场类型（与 Rust `TRANSITION_TYPES` 一致） */
export const TRANSITION_OPTIONS: { value: string; label: string }[] = [
  { value: "crossfade", label: "叠化" },
  { value: "dip-black", label: "闪黑" },
  { value: "wipe-left", label: "左擦除" },
  { value: "slide-left", label: "左滑动" },
  { value: "zoom-in", label: "推近" },
];

export function transitionLabel(type: string): string {
  return TRANSITION_OPTIONS.find((o) => o.value === type)?.label ?? type;
}

export interface ResolvedTransition {
  transition: TransitionItem;
  outgoing: TimelineItem;
  incoming: TimelineItem;
  cutFrame: number;
  /** 以切点为中心的时间窗 [startFrame, endFrame) */
  startFrame: number;
  endFrame: number;
}

/**
 * 解析可渲染的转场（与 Rust `Timeline::resolved_transitions` 规则一致）：
 * 两段同轨、首尾相接、均启用；时长限制在两侧片段可承受范围内，窗以切点为中心。
 */
export function resolveTransitions(tl: Timeline): ResolvedTransition[] {
  const byId = new Map(tl.items.map((i) => [i.id, i]));
  const out: ResolvedTransition[] = [];
  for (const t of tl.transitions ?? []) {
    if (!t.enabled || t.durationInFrames <= 0) continue;
    const outgoing = byId.get(t.outgoingItemId);
    const incoming = byId.get(t.incomingItemId);
    if (!outgoing || !incoming || outgoing.disabled || incoming.disabled) continue;
    const cut = outgoing.startFrame + outgoing.durationInFrames;
    if (outgoing.trackId !== incoming.trackId || incoming.startFrame !== cut) continue;
    const maxLen = 2 * Math.min(outgoing.durationInFrames, incoming.durationInFrames);
    const len = Math.max(1, Math.min(t.durationInFrames, maxLen));
    const half = Math.floor(len / 2);
    out.push({ transition: t, outgoing, incoming, cutFrame: cut, startFrame: cut - half, endFrame: cut + (len - half) });
  }
  return out;
}

/** 与 `item` 在同轨首尾相接的下一个片段（可在两者之间加转场） */
export function findNextAdjacent(tl: Timeline, item: TimelineItem): TimelineItem | null {
  const end = item.startFrame + item.durationInFrames;
  return (
    tl.items.find(
      (i) => i.id !== item.id && i.trackId === item.trackId && !i.disabled && i.startFrame === end
    ) ?? null
  );
}

/** 去掉引用了已不存在片段的转场 */
export function pruneTransitions(tl: Timeline): Timeline {
  const transitions = tl.transitions ?? [];
  if (transitions.length === 0) return tl;
  const ids = new Set(tl.items.map((i) => i.id));
  const kept = transitions.filter((t) => ids.has(t.outgoingItemId) && ids.has(t.incomingItemId));
  return kept.length === transitions.length ? tl : { ...tl, transitions: kept };
}
