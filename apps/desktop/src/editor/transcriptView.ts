import type { Timeline, TimelineItem } from "./types.ts";

/** 与 Rust `script_editor::transcript_view` 输出对应 */
export interface TranscriptWordView {
  text: string;
  startFrame: number;
  endFrame: number;
}

/** 已被剪掉的原文（可恢复） */
export interface RemovedWordView {
  text: string;
  startMs: number;
  endMs: number;
  assetId: string;
}

export interface RemovedGapView {
  /** 插在本行第几个字之后（-1 = 行首） */
  afterIndex: number;
  words: RemovedWordView[];
}

export interface TranscriptRowView {
  sn: number;
  assetId: string;
  sourceName: string;
  pauseBeforeMs: number;
  speaker?: string | null;
  words: TranscriptWordView[];
  removed?: RemovedGapView[];
}

/** 被剪掉的字的选择键：`r|段号|插入位置|源开始ms|源结束ms` */
export const removedKey = (sn: number, after: number, w: RemovedWordView) => `r|${sn}|${after}|${w.startMs}|${w.endMs}`;

export interface TranscriptEditPayload {
  deletions: Array<{ sn: number; words: number[] }>;
  restores: Array<{ sn: number; afterIndex: number; startMs: number; endMs: number }>;
  order?: number[];
}

/** 选择 → 编辑参数：保留的字删除，被剪掉的字恢复 */
export function selectionToEdits(selection: Iterable<string>, order?: number[]): TranscriptEditPayload {
  const kept: string[] = [];
  const restores: TranscriptEditPayload["restores"] = [];
  for (const key of selection) {
    if (key.startsWith("r|")) {
      const [, sn, after, s, e] = key.split("|").map(Number);
      restores.push({ sn, afterIndex: after, startMs: s, endMs: e });
    } else {
      kept.push(key);
    }
  }
  return { deletions: selectionToDeletions(kept), restores, ...(order ? { order } : {}) };
}

/** 把 from 段移到 to 段之前（to = null 移到最后），返回新的段号顺序 */
export function moveRow(order: number[], from: number, to: number | null): number[] {
  const rest = order.filter((sn) => sn !== from);
  const at = to === null ? rest.length : rest.indexOf(to);
  if (at < 0) return order;
  rest.splice(at, 0, from);
  return rest;
}

/** 口播内容签名：只有这些变化时才需要重新读取逐字稿（避免每次编辑都落盘刷新） */
export function transcriptSignature(tl: Timeline, trackId: string | null): string {
  const parts: string[] = [];
  let captions = 0;
  for (const i of tl.items) {
    if (i.kind === "text") {
      captions += 1;
      continue;
    }
    if (!i.sourceAssetId || (i.kind !== "video" && i.kind !== "audio")) continue;
    if (trackId && i.trackId !== trackId) continue;
    parts.push(`${i.id}:${i.trackId}:${i.startFrame}:${i.durationInFrames}:${i.srcInFrame}:${i.playbackRate}:${i.disabled ? 1 : 0}`);
  }
  return `${tl.id}|${tl.fps}|${captions}|${parts.sort().join(",")}`;
}

export interface TranscriptView {
  trackId: string;
  stamp: string;
  totalDurationSec: number;
  rows: TranscriptRowView[];
}

/** 字的唯一键：`段号:字下标` */
export const wordKey = (sn: number, i: number) => `${sn}:${i}`;

/** 播放头所在的字（落在两个字之间的停顿里时返回 null） */
export function wordAtFrame(view: TranscriptView | null, frame: number): string | null {
  if (!view) return null;
  for (const row of view.rows) {
    for (let i = 0; i < row.words.length; i += 1) {
      const w = row.words[i];
      if (frame >= w.startFrame && frame < w.endFrame) return wordKey(row.sn, i);
    }
  }
  return null;
}

/** 按阅读顺序排列的全部字键 */
export function orderedWordKeys(view: TranscriptView): string[] {
  return view.rows.flatMap((r) => r.words.map((_, i) => wordKey(r.sn, i)));
}

/** 两个字之间（含两端）的所有字，用于 ⇧ 点击连选 */
export function wordRange(view: TranscriptView, a: string, b: string): string[] {
  const keys = orderedWordKeys(view);
  const ia = keys.indexOf(a);
  const ib = keys.indexOf(b);
  if (ia < 0 || ib < 0) return [b];
  return keys.slice(Math.min(ia, ib), Math.max(ia, ib) + 1);
}

const normalize = (s: string) => s.replace(/[\s\p{P}]/gu, "").toLowerCase();

/** 搜索：每处匹配覆盖的字键（可跨字匹配，忽略空格与标点） */
export function findWordMatches(view: TranscriptView | null, query: string): string[][] {
  const q = normalize(query);
  if (!view || !q) return [];
  const out: string[][] = [];
  for (const row of view.rows) {
    let text = "";
    const owner: number[] = []; // 每个字符属于第几个字
    row.words.forEach((w, i) => {
      for (const ch of normalize(w.text)) {
        text += ch;
        owner.push(i);
      }
    });
    let from = 0;
    while (from <= text.length - q.length) {
      const at = text.indexOf(q, from);
      if (at < 0) break;
      const first = owner[at];
      const last = owner[at + q.length - 1];
      const keys: string[] = [];
      for (let i = first; i <= last; i += 1) keys.push(wordKey(row.sn, i));
      out.push(keys);
      from = at + q.length;
    }
  }
  return out;
}

/** 选中的字 → `apply_transcript_deletions` 的参数 */
export function selectionToDeletions(selection: Iterable<string>): Array<{ sn: number; words: number[] }> {
  const bySn = new Map<number, number[]>();
  for (const key of selection) {
    const [sn, i] = key.split(":").map(Number);
    if (!Number.isFinite(sn) || !Number.isFinite(i)) continue;
    const list = bySn.get(sn) ?? [];
    list.push(i);
    bySn.set(sn, list);
  }
  return Array.from(bySn, ([sn, words]) => ({ sn, words: words.sort((a, b) => a - b) }));
}

/** 字幕轨（caption 类型轨道）上的文字片段，按时间排序 */
export function captionItems(tl: Timeline): TimelineItem[] {
  return tl.items
    .filter((i) => i.kind === "text" && tl.tracks[i.trackId]?.kind === "caption")
    .sort((a, b) => a.startFrame - b.startFrame);
}

/** 查找替换：返回需要修改的字幕（只含文字有变化的） */
export function replaceInCaptions(
  items: TimelineItem[],
  find: string,
  replace: string
): Array<{ itemId: string; text: string }> {
  if (!find) return [];
  const out: Array<{ itemId: string; text: string }> = [];
  for (const it of items) {
    const text = it.text ?? "";
    if (!text.includes(find)) continue;
    out.push({ itemId: it.id, text: text.split(find).join(replace) });
  }
  return out;
}

/** 当前播放到的字幕 */
export function captionAtFrame(items: TimelineItem[], frame: number): string | null {
  const hit = items.find((i) => frame >= i.startFrame && frame < i.startFrame + i.durationInFrames);
  return hit?.id ?? null;
}
