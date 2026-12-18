import type { Timeline, TimelineItem } from "./types.ts";

/** 与 Rust `script_editor::transcript_view` 输出对应 */
export interface TranscriptWordView {
  text: string;
  startFrame: number;
  endFrame: number;
}

export interface TranscriptRowView {
  sn: number;
  assetId: string;
  sourceName: string;
  pauseBeforeMs: number;
  speaker?: string | null;
  words: TranscriptWordView[];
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
