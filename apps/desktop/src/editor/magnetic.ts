import type { MarkerItem, Timeline, TimelineItem } from "./types.ts";

/**
 * 主轨磁吸（对齐剪映「主轨磁吸」）：
 * - 主轨 = 最底层的视频轨；主轨上任何编辑之后，主轨片段从 0 开始首尾相接重排；
 * - 其他轨道（B-Roll / 字幕 / 音乐 / 音效）与标记跟随主轨「内容」移动：
 *   比较编辑前后主轨每段源内容所在的位置，得到旧帧 → 新帧映射（与 Rust `ripple.rs` 规则一致）；
 * - 本次编辑直接改动过的片段（用户拖动 / 修剪的那个）不再被联动改位置；锁定轨道不动。
 */

/** 主轨：轨道顺序中最底层的视频轨 */
export function mainTrackId(tl: Timeline): string | null {
  for (let i = tl.trackOrder.length - 1; i >= 0; i -= 1) {
    const id = tl.trackOrder[i];
    if (tl.tracks[id]?.kind === "video") return id;
  }
  return null;
}

interface Seg {
  oldStart: number;
  oldEnd: number;
  newStart: number;
}

class RippleMap {
  private segs: Seg[];
  private spanStart: number;
  private spanEnd: number;
  private newSpanEnd: number;
  constructor(segs: Seg[], spanStart: number, spanEnd: number, newSpanEnd: number) {
    this.segs = segs.filter((s) => s.oldEnd > s.oldStart).sort((a, b) => a.oldStart - b.oldStart);
    this.spanStart = spanStart;
    this.spanEnd = spanEnd;
    this.newSpanEnd = newSpanEnd;
  }

  get tailDelta(): number {
    return this.newSpanEnd - this.spanEnd;
  }

  get oldSpanStart(): number {
    return this.spanStart;
  }

  get oldSpanEnd(): number {
    return this.spanEnd;
  }

  get newEnd(): number {
    return this.newSpanEnd;
  }

  mapFrame(f: number): number {
    if (f < this.spanStart) return f;
    if (f >= this.spanEnd) return f + this.tailDelta;
    const hit = this.segs.find((s) => f >= s.oldStart && f < s.oldEnd);
    if (hit) return hit.newStart + (f - hit.oldStart);
    // 落在被删除的内容里：吸附到其后第一段内容的新起点，否则吸附到前一段内容的新结尾
    const next = this.segs.find((s) => s.oldStart > f);
    if (next) return next.newStart;
    const prev = [...this.segs].reverse().find((s) => s.oldEnd <= f);
    if (prev) return prev.newStart + (prev.oldEnd - prev.oldStart);
    return this.spanStart;
  }
}

const srcEnd = (c: TimelineItem) => c.srcInFrame + c.durationInFrames * c.playbackRate;

/** 主轨片段的源内容区间映射：编辑前（old）→ 编辑后已重排（packed）位置 */
function buildSegs(oldMain: TimelineItem[], packed: TimelineItem[]): Seg[] {
  const segs: Seg[] = [];
  const covered = new Map<string, Array<[number, number]>>(); // 旧片段 ID → 已被同 ID 新片段覆盖的源区间
  const overlapSeg = (oc: TimelineItem, nc: TimelineItem, lo: number, hi: number): Seg | null => {
    const ovStart = Math.max(lo, nc.srcInFrame);
    const ovEnd = Math.min(hi, srcEnd(nc));
    if (ovEnd - ovStart < 1e-6) return null;
    const oRate = Math.max(0.05, oc.playbackRate);
    const nRate = Math.max(0.05, nc.playbackRate);
    return {
      oldStart: oc.startFrame + (ovStart - oc.srcInFrame) / oRate,
      oldEnd: oc.startFrame + (ovEnd - oc.srcInFrame) / oRate,
      newStart: nc.startFrame + (ovStart - nc.srcInFrame) / nRate,
    };
  };
  const byId = new Map(oldMain.map((c) => [c.id, c]));
  // 1) 同 ID：移动 / 修剪 / 分割后的左半段
  for (const nc of packed) {
    const oc = byId.get(nc.id);
    if (!oc) continue;
    const seg = overlapSeg(oc, nc, oc.srcInFrame, srcEnd(oc));
    if (seg) {
      segs.push(seg);
      const list = covered.get(oc.id) ?? [];
      list.push([Math.max(oc.srcInFrame, nc.srcInFrame), Math.min(srcEnd(oc), srcEnd(nc))]);
      covered.set(oc.id, list);
    }
  }
  // 2) 新 ID（如分割出的右半段）：只认领旧片段中尚未被同 ID 片段覆盖的源内容（复制 / 粘贴不会抢走原片段的跟随）
  for (const nc of packed) {
    if (byId.has(nc.id)) continue;
    for (const oc of oldMain) {
      if (oc.sourceAssetId !== nc.sourceAssetId || oc.kind !== nc.kind) continue;
      const taken = (covered.get(oc.id) ?? []).sort((a, b) => a[0] - b[0]);
      let cursor = oc.srcInFrame;
      const free: Array<[number, number]> = [];
      for (const [a, b] of taken) {
        if (a > cursor) free.push([cursor, a]);
        cursor = Math.max(cursor, b);
      }
      if (srcEnd(oc) > cursor) free.push([cursor, srcEnd(oc)]);
      for (const [lo, hi] of free) {
        const seg = overlapSeg(oc, nc, lo, hi);
        if (seg) {
          segs.push(seg);
          const list = covered.get(oc.id) ?? [];
          list.push([Math.max(lo, nc.srcInFrame), Math.min(hi, srcEnd(nc))]);
          covered.set(oc.id, list);
        }
      }
    }
  }
  return segs;
}

/** 本次编辑直接改动过的片段（位置 / 轨道 / 时长与编辑前不同，或新出现） */
function touchedIds(prev: Timeline, next: Timeline): Set<string> {
  const before = new Map(prev.items.map((i) => [i.id, i]));
  const out = new Set<string>();
  for (const i of next.items) {
    const o = before.get(i.id);
    if (!o || o.trackId !== i.trackId || o.startFrame !== i.startFrame || o.durationInFrames !== i.durationInFrames) {
      out.add(i.id);
    }
  }
  return out;
}

/** 对一次编辑的前后时间轴应用主轨磁吸；主轨未变化时原样返回 next（force：开启磁吸时立即收拢已有空隙） */
export function magnetize(prev: Timeline, next: Timeline, force = false): Timeline {
  if (next.magnetic === false) return next;
  const main = mainTrackId(next);
  if (!main || next.tracks[main]?.locked) return next;
  const isMain = (i: TimelineItem) => i.trackId === main && i.kind !== "audio" && i.kind !== "text";
  const oldMain = prev.items.filter(isMain);
  const newMain = next.items.filter(isMain);
  const sameMain =
    oldMain.length === newMain.length && oldMain.every((o, idx) => o === newMain[idx]);
  if (sameMain && !force) return next;

  // 主轨首尾相接重排（插入语义）：本次拖入 / 新增的片段落在某段的前半部分则插到它前面，后半部分插到它后面；
  // 其余片段按开始时间保持原顺序
  const touched = touchedIds(prev, next);
  const rank = new Map(newMain.map((c, idx) => [c.id, idx]));
  const settled = newMain.filter((c) => !touched.has(c.id));
  const sortKey = (c: TimelineItem): number => {
    if (!touched.has(c.id)) return c.startFrame;
    const host = settled.find((u) => c.startFrame >= u.startFrame && c.startFrame < u.startFrame + u.durationInFrames);
    if (!host) return c.startFrame - 0.5;
    const mid = host.startFrame + host.durationInFrames / 2;
    return c.startFrame < mid ? host.startFrame - 0.5 : host.startFrame + host.durationInFrames - 0.5;
  };
  const keyOf = new Map(newMain.map((c) => [c.id, sortKey(c)]));
  const order = [...newMain].sort(
    (a, b) => keyOf.get(a.id)! - keyOf.get(b.id)! || rank.get(a.id)! - rank.get(b.id)!
  );
  let cursor = 0;
  const packedStart = new Map<string, number>();
  for (const c of order) {
    packedStart.set(c.id, cursor);
    cursor += c.durationInFrames;
  }
  const packed = order.map((c) => ({ ...c, startFrame: packedStart.get(c.id)! }));
  const changedPositions = order.some((c) => c.startFrame !== packedStart.get(c.id));
  const oldSpanStart = oldMain.length ? Math.min(...oldMain.map((c) => c.startFrame)) : 0;
  const oldSpanEnd = oldMain.length ? Math.max(...oldMain.map((c) => c.startFrame + c.durationInFrames)) : 0;
  const map = new RippleMap(buildSegs(oldMain, packed), oldSpanStart, oldSpanEnd, cursor);

  // 与主轨片段关联的片段（分离出的音频）：保持与主轨伙伴的相对错位（J/L 剪辑），而不是按内容映射
  const mainByGroup = new Map<string, TimelineItem>();
  for (const c of newMain) if (c.linkGroup && !mainByGroup.has(c.linkGroup)) mainByGroup.set(c.linkGroup, c);

  let rippled = false;
  const items = next.items.map((i) => {
    if (isMain(i)) {
      const s = packedStart.get(i.id)!;
      return s === i.startFrame ? i : { ...i, startFrame: s };
    }
    if (next.tracks[i.trackId]?.locked) return i;
    const partner = i.linkGroup ? mainByGroup.get(i.linkGroup) : undefined;
    if (partner) {
      const linkedStart = Math.max(0, packedStart.get(partner.id)! + (i.startFrame - partner.startFrame));
      if (linkedStart === i.startFrame) return i;
      rippled = true;
      return { ...i, startFrame: linkedStart };
    }
    if (touched.has(i.id)) return i;
    const oldStart = i.startFrame;
    const oldEnd = i.startFrame + i.durationInFrames;
    // 覆盖整条主轨的片段（如铺满全片的背景音乐）不跟随某一段内容，起点保持不变
    const coversMain = oldStart <= map.oldSpanStart && oldEnd >= map.oldSpanEnd;
    const newStart = coversMain ? oldStart : Math.max(0, Math.round(map.mapFrame(oldStart)));
    // 原本与主轨内容同时结束的片段，结尾跟随新的主轨结尾
    const endsWithMain = oldEnd === map.oldSpanEnd && oldStart < map.oldSpanEnd;
    let duration = endsWithMain
      ? Math.max(1, map.newEnd - newStart)
      : coversMain
        ? Math.max(1, oldEnd + map.tailDelta - newStart)
        : i.durationInFrames;
    // 音视频素材不能拉长到超出源文件，只跟随缩短
    if ((i.kind === "audio" || i.kind === "video") && duration > i.durationInFrames) duration = i.durationInFrames;
    if (newStart === i.startFrame && duration === i.durationInFrames) return i;
    rippled = true;
    return { ...i, startFrame: newStart, durationInFrames: duration };
  });
  const markers: MarkerItem[] = next.markers.map((m) => {
    const f = Math.max(0, Math.round(map.mapFrame(m.fromFrame)));
    if (f === m.fromFrame) return m;
    rippled = true;
    return { ...m, fromFrame: f };
  });
  if (!changedPositions && !rippled) return next;
  return { ...next, items, markers };
}
