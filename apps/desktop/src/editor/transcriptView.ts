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

export interface ReplaceOptions {
  /** 区分大小写（默认不区分） */
  caseSensitive?: boolean;
  /** 按正则表达式查找（替换文本可用 $1 引用分组） */
  regex?: boolean;
}

/** 构造查找用的正则；正则写错时返回错误信息 */
export function buildFindPattern(find: string, opts: ReplaceOptions = {}): RegExp | string {
  if (!find) return "请输入查找内容";
  const source = opts.regex ? find : find.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  try {
    return new RegExp(source, opts.caseSensitive ? "g" : "gi");
  } catch (e) {
    return `正则表达式有误：${(e as Error).message}`;
  }
}

/** 字幕是否命中查找 */
export function captionMatches(text: string, pattern: RegExp): boolean {
  pattern.lastIndex = 0;
  return pattern.test(text);
}

/** 查找替换：返回需要修改的字幕（只含文字有变化的） */
export function replaceInCaptions(
  items: TimelineItem[],
  find: string,
  replace: string,
  opts: ReplaceOptions = { caseSensitive: true }
): Array<{ itemId: string; text: string }> {
  const pattern = buildFindPattern(find, opts);
  if (typeof pattern === "string") return [];
  const out: Array<{ itemId: string; text: string }> = [];
  for (const it of items) {
    const text = it.text ?? "";
    pattern.lastIndex = 0;
    const next = opts.regex ? text.replace(pattern, replace) : text.replace(pattern, () => replace);
    if (next !== text) out.push({ itemId: it.id, text: next });
  }
  return out;
}

/** 解析时间输入：秒（12.4）、分:秒（1:02.5）或时间码（00:01:02:15）→ 帧；无法解析返回 null */
export function parseTimeInput(input: string, fps: number): number | null {
  const s = input.trim();
  if (!s) return null;
  const f = Math.max(1, Math.round(fps));
  const parts = s.split(":");
  if (parts.some((p) => p === "" || Number.isNaN(Number(p)))) return null;
  const n = parts.map(Number);
  if (n.length === 4) return Math.round(((n[0] * 60 + n[1]) * 60 + n[2]) * f + n[3]);
  if (n.length === 3) return Math.round((n[0] * 3600 + n[1] * 60 + n[2]) * f);
  if (n.length === 2) return Math.round((n[0] * 60 + n[1]) * f);
  return Math.round(n[0] * f);
}

/** 修改字幕起止：不能早于上一条结尾、不能晚于下一条开头，至少 1 帧 */
export function clampCaptionTiming(
  items: TimelineItem[],
  itemId: string,
  start: number,
  end: number
): { startFrame: number; durationInFrames: number } | null {
  const idx = items.findIndex((i) => i.id === itemId);
  if (idx < 0) return null;
  const prevEnd = idx > 0 ? items[idx - 1].startFrame + items[idx - 1].durationInFrames : 0;
  const nextStart = idx + 1 < items.length ? items[idx + 1].startFrame : Infinity;
  const s = Math.max(prevEnd, Math.round(start));
  const e = Math.min(nextStart, Math.round(end));
  if (e - s < 1) return null;
  return { startFrame: s, durationInFrames: e - s };
}

/** 拆分字幕文字：按时间比例找切分位置，优先落在附近的标点 / 空格上 */
export function splitCaptionText(text: string, ratio: number): [string, string] {
  const chars = Array.from(text);
  if (chars.length < 2) return [text, ""];
  let at = Math.max(1, Math.min(chars.length - 1, Math.round(chars.length * ratio)));
  const isBreak = (c: string) => /[\s，。！？、,.!?;；:：]/.test(c);
  for (let d = 0; d <= 3; d += 1) {
    if (at - d >= 1 && isBreak(chars[at - d - 1])) {
      at -= d;
      break;
    }
    if (at + d <= chars.length - 1 && isBreak(chars[at + d - 1])) {
      at += d;
      break;
    }
  }
  return [chars.slice(0, at).join("").trim(), chars.slice(at).join("").trim()];
}

/** 合并相邻字幕的文字（中英文之间按需加空格） */
export function joinCaptionText(a: string, b: string): string {
  const left = a.trimEnd();
  const right = b.trimStart();
  if (!left) return right;
  if (!right) return left;
  const needsSpace = /[A-Za-z0-9]$/.test(left) && /^[A-Za-z0-9]/.test(right);
  return needsSpace ? `${left} ${right}` : `${left}${right}`;
}

/** 当前播放到的字幕 */
export function captionAtFrame(items: TimelineItem[], frame: number): string | null {
  const hit = items.find((i) => frame >= i.startFrame && frame < i.startFrame + i.durationInFrames);
  return hit?.id ?? null;
}
