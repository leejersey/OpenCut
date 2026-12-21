import {
  getActiveTimeline,
  type MediaAsset,
  type ProjectDoc,
  type Timeline,
  type TimelineItem,
  type TrackFlags,
  type TrackKind,
  type TransitionItem,
  type CaptionStyle,
} from "./types.ts";
import { captionPreset, captionStyleOf } from "./captions.ts";
import { magnetize, mainTrackId } from "./magnetic.ts";
import { relinkedAsset } from "./relink.ts";
import { packCompound, unpackCompound } from "./compound.ts";
import { applySpeedCurve, clearSpeedCurve, rateAt, SPEED_CURVES, srcLength, srcOffset } from "./speedCurve.ts";
import {
  detachAudio,
  expandLinkedMoves,
  expandLinkedRemoval,
  jlCut,
  partnersOf,
  reattachAudio,
  regroupRightHalves,
  relinkPasted,
  rollCut,
  unlinkItems,
} from "./linked.ts";
import { applyZoomPreset, evalTransform, planJumpCutZoom, shiftTransform, splitTransform, ZOOM_PRESETS } from "./keyframes.ts";
import { findNextAdjacent, pruneTransitions } from "./transitions.ts";

export type AtomicAction =
  | { type: "project.rename"; name: string }
  | { type: "asset.add"; assets: MediaAsset[] }
  | { type: "asset.remove"; assetId: string }
  /** 补记素材内容指纹（后台自动，不进撤销栈） */
  | { type: "asset.setFingerprints"; fingerprints: Record<string, string> }
  /** 素材重新链接：换成新文件路径（素材 ID 不变，时间轴引用随之生效） */
  | { type: "asset.relink"; relinks: Array<{ assetId: string; path: string; probed?: Partial<MediaAsset> }> }
  | { type: "track.add"; kind: TrackKind }
  | { type: "track.remove"; trackId: string }
  | { type: "track.toggleFlag"; trackId: string; flag: "hidden" | "muted" | "locked" | "ducking" }
  | { type: "item.add"; item: TimelineItem }
  | { type: "item.addToNewTrack"; kind: TrackKind; item: TimelineItem }
  /** solo：只移动当前片段，不带动关联片段（⌥ 拖动） */
  | { type: "item.move"; itemId: string; startFrame: number; trackId?: string; solo?: boolean }
  | {
      type: "item.moveBatch";
      moves: Array<{ itemId: string; startFrame: number; trackId?: string }>;
    }
  | { type: "item.moveToNewTrack"; itemId: string; kind: TrackKind; startFrame: number }
  /** solo：只修剪当前片段，不带动边缘对齐的关联片段（⌥ 拖动，用于手动 J/L 剪辑） */
  | { type: "item.trimLeft"; itemId: string; newStartFrame: number; solo?: boolean }
  | { type: "item.trimRight"; itemId: string; newEndFrame: number; solo?: boolean }
  | { type: "item.detachAudio"; itemIds: string[] }
  | { type: "item.reattachAudio"; itemIds: string[] }
  | { type: "item.unlink"; itemIds: string[] }
  | { type: "item.jlCut"; itemId: string; mode: "J" | "L"; frames: number }
  /**
   * 定格帧：在 frame 处分割片段，插入一张从该帧截出的静帧图片（stillAsset），后面的内容顺延 durationFrames。
   * 静帧继承片段当时的位置 / 缩放 / 裁剪 / 调色；一步撤销。
   */
  | {
      type: "item.freezeFrame";
      itemId: string;
      frame: number;
      stillAsset: MediaAsset;
      durationFrames: number;
      stillItemId?: string;
    }
  /** 倒放：片段改为指向倒序文件（覆盖原片段的源区间），源区间对齐的关联片段一起倒放 */
  | { type: "item.reverse"; itemId: string; reversedAsset: MediaAsset }
  /** 取消倒放：恢复原素材（倒放后又修剪过也能换算回原区间） */
  | { type: "item.unreverse"; itemId: string }
  /** 变速曲线：套用预设（源内容不变、按平均速度重算时长；对齐的关联片段一起套用），curve = null 清除 */
  | { type: "item.setSpeedCurve"; itemId: string; curve: string | null }
  /** 打包为复合片段（选中片段移进子时间轴，原位置换成一个复合片段） */
  | { type: "item.packCompound"; itemIds: string[]; compoundId?: string; subTimelineId?: string }
  /** 解包复合片段 */
  | { type: "item.unpackCompound"; itemId: string; idSuffix?: string }
  /** 滚动编辑：移动相邻两段之间的切点（⌥ 拖动切点） */
  | { type: "item.roll"; leftItemId: string; rightItemId: string; deltaFrames: number }
  | { type: "item.split"; itemId: string; splitFrame: number; rightItemId?: string }
  | { type: "item.splitAtPlayhead"; frame: number; allTracks?: boolean }
  | { type: "item.trimToPlayheadLeft"; frame: number; ripple?: boolean }
  | { type: "item.trimToPlayheadRight"; frame: number; ripple?: boolean }
  | { type: "item.toggleDisabled"; itemIds: string[] }
  | { type: "item.update"; itemId: string; patch: Partial<TimelineItem> }
  /** 修改字幕样式：preset 先套预设，再叠加 patch */
  | { type: "captionStyle.set"; preset?: string; patch?: Partial<CaptionStyle> }
  /** 对指定片段套镜头缩放预设 */
  | { type: "zoom.apply"; itemIds: string[]; preset: string; amount?: number }
  /** 口播轨跳剪处交替推近 */
  | { type: "zoom.jumpCuts"; trackId: string; preset: string; amount?: number }
  /** 设置 / 移除某片段与其同轨下一片段之间的转场；kind 为 null 表示移除 */
  | { type: "transition.set"; outgoingItemId: string; kind: string | null; durationInFrames?: number }
  | { type: "item.remove"; itemIds: string[] }
  | { type: "item.rippleDelete"; itemIds: string[] }
  | { type: "item.duplicate"; itemId: string; copyId?: string }
  | { type: "item.paste"; items: TimelineItem[]; atFrame: number }
  | { type: "marker.add"; fromFrame: number; label?: string; color?: string }
  | { type: "marker.remove"; markerId: string }
  /** solo：只选中点击的片段，不连带关联片段（⌥ 点击） */
  | { type: "select"; itemIds: string[]; solo?: boolean }
  | { type: "selectAll" }
  | { type: "tl.switch"; timelineId: string }
  /** 主轨磁吸开关 */
  | { type: "tl.setMagnetic"; enabled: boolean }
  | { type: "tl.setFps"; fps: number };

export type AnyAction = AtomicAction | { type: "batch"; actions: AtomicAction[] };

export type HistoryControlAction =
  | { type: "undo" }
  | { type: "redo" }
  | { type: "history.beginGesture" }
  | { type: "history.endGesture" }
  | { type: "doc.syncRevision"; revision: number; updatedAt: string }
  | { type: "doc.applyExternal"; doc: ProjectDoc }
  | { type: "doc.load"; doc: ProjectDoc };

export const MUTATING_ACTION_TYPES = new Set<AtomicAction["type"]>([
  "project.rename",
  "asset.add",
  "asset.remove",
  "asset.relink",
  "track.add",
  "track.remove",
  "track.toggleFlag",
  "item.add",
  "item.addToNewTrack",
  "item.move",
  "item.moveBatch",
  "item.moveToNewTrack",
  "item.trimLeft",
  "item.trimRight",
  "item.detachAudio",
  "item.reattachAudio",
  "item.unlink",
  "item.jlCut",
  "item.roll",
  "item.freezeFrame",
  "item.setSpeedCurve",
  "item.packCompound",
  "item.unpackCompound",
  "item.reverse",
  "item.unreverse",
  "item.split",
  "item.splitAtPlayhead",
  "item.trimToPlayheadLeft",
  "item.trimToPlayheadRight",
  "item.toggleDisabled",
  "item.update",
  "transition.set",
  "captionStyle.set",
  "tl.setMagnetic",
  "zoom.apply",
  "zoom.jumpCuts",
  "item.remove",
  "item.rippleDelete",
  "item.duplicate",
  "item.paste",
  "marker.add",
  "marker.remove",
  "tl.setFps",
]);

export function isClipCompatibleWithTrack(
  clipKind: TimelineItem["kind"],
  trackKind: TrackKind
): boolean {
  if (clipKind === "audio") return trackKind === "audio";
  if (clipKind === "text") return trackKind === "caption" || trackKind === "video";
  return trackKind === "video";
}

export function defaultTrackKindForClip(clipKind: TimelineItem["kind"]): TrackKind {
  if (clipKind === "audio") return "audio";
  if (clipKind === "text") return "caption";
  return "video";
}

function updateActiveTimeline(doc: ProjectDoc, updater: (tl: Timeline) => Timeline): ProjectDoc {
  const active = getActiveTimeline(doc);
  const nextTl = updater(active);
  if (nextTl === active) return doc;
  return {
    ...doc,
    updatedAt: new Date().toISOString(),
    timelines: doc.timelines.map((t) => (t.id === active.id ? nextTl : t)),
  };
}

function nextTrackId(tl: Timeline, kind: TrackKind): string {
  const prefix = kind === "video" ? "V" : kind === "audio" ? "A" : "C";
  let n = 1;
  while (tl.tracks[`${prefix}${n}`]) n += 1;
  return `${prefix}${n}`;
}

/** 关联片段：把移动 / 删除扩展到同组片段 */
function expandLinkedAction(doc: ProjectDoc, action: AtomicAction): AtomicAction {
  const tl = getActiveTimeline(doc);
  if (!tl.items.some((i) => i.linkGroup)) return action;
  switch (action.type) {
    case "item.move": {
      if (action.solo) return action;
      const moves = expandLinkedMoves(tl, [
        { itemId: action.itemId, startFrame: action.startFrame, trackId: action.trackId },
      ]);
      return moves.length > 1 ? { type: "item.moveBatch", moves } : action;
    }
    case "item.moveBatch":
      return { ...action, moves: expandLinkedMoves(tl, action.moves) };
    case "item.remove":
    case "item.rippleDelete":
      return { ...action, itemIds: expandLinkedRemoval(tl, action.itemIds) };
    default:
      return action;
  }
}

export function projectReduce(doc: ProjectDoc, action: AtomicAction): ProjectDoc {
  const next = reduceAction(doc, expandLinkedAction(doc, action));
  if (next === doc || !MUTATING_ACTION_TYPES.has(action.type)) return next;
  // 主轨磁吸：编辑后主轨首尾相接，其他轨道跟随主轨内容
  const prevTl = getActiveTimeline(doc);
  const nextTl = getActiveTimeline(next);
  if (prevTl.id !== nextTl.id || prevTl === nextTl) return next;
  const enabling = action.type === "tl.setMagnetic" && action.enabled;
  const magnetized = magnetize(prevTl, nextTl, enabling);
  if (magnetized === nextTl) return next;
  return { ...next, timelines: next.timelines.map((t) => (t.id === magnetized.id ? magnetized : t)) };
}

function reduceAction(doc: ProjectDoc, action: AtomicAction): ProjectDoc {
  switch (action.type) {
    case "project.rename": {
      const name = action.name.trim();
      if (!name || name === doc.name) return doc;
      return { ...doc, name, updatedAt: new Date().toISOString() };
    }

    case "asset.add": {
      if (action.assets.length === 0) return doc;
      const existingPaths = new Set(
        doc.assets.map((a) => a.originalFilePath ?? a.src).filter(Boolean)
      );
      const fresh = action.assets.filter((a) => !existingPaths.has(a.originalFilePath ?? a.src));
      if (fresh.length === 0) return doc;
      return {
        ...doc,
        updatedAt: new Date().toISOString(),
        assets: [...doc.assets, ...fresh],
      };
    }

    case "asset.setFingerprints": {
      let changed = false;
      const assets = doc.assets.map((a) => {
        const fp = action.fingerprints[a.id];
        if (!fp || a.sourceContentHash === fp) return a;
        changed = true;
        return { ...a, sourceContentHash: fp };
      });
      return changed ? { ...doc, assets } : doc;
    }

    case "asset.relink": {
      const byId = new Map(action.relinks.map((r) => [r.assetId, r]));
      let changed = false;
      const assets = doc.assets.map((a) => {
        const r = byId.get(a.id);
        if (!r || r.path === (a.originalFilePath || a.src)) return a;
        changed = true;
        return relinkedAsset(a, r.path, r.probed);
      });
      return changed ? { ...doc, updatedAt: new Date().toISOString(), assets } : doc;
    }

    case "asset.remove": {
      const nextAssets = doc.assets.filter((a) => a.id !== action.assetId);
      if (nextAssets.length === doc.assets.length) return doc;
      return {
        ...doc,
        updatedAt: new Date().toISOString(),
        assets: nextAssets,
      };
    }

    case "track.add":
      return updateActiveTimeline(doc, (tl) => {
        const id = nextTrackId(tl, action.kind);
        const flags: TrackFlags = {
          kind: action.kind,
          hidden: false,
          muted: false,
          locked: false,
          collapsed: false,
        };
        const trackOrder =
          action.kind === "audio" ? [...tl.trackOrder, id] : [id, ...tl.trackOrder];
        return {
          ...tl,
          trackOrder,
          tracks: { ...tl.tracks, [id]: flags },
        };
      });

    case "track.remove":
      return updateActiveTimeline(doc, (tl) => {
        const target = tl.tracks[action.trackId];
        if (!target || target.locked) return tl;
        const hasItems = tl.items.some((i) => i.trackId === action.trackId);
        if (hasItems) return tl;
        const sameKindCount = tl.trackOrder.filter(
          (id) => tl.tracks[id]?.kind === target.kind
        ).length;
        if (sameKindCount <= 1) return tl;
        const nextTracks = { ...tl.tracks };
        delete nextTracks[action.trackId];
        return {
          ...tl,
          trackOrder: tl.trackOrder.filter((id) => id !== action.trackId),
          tracks: nextTracks,
        };
      });

    case "track.toggleFlag":
      return updateActiveTimeline(doc, (tl) => {
        const current = tl.tracks[action.trackId];
        if (!current) return tl;
        return {
          ...tl,
          tracks: {
            ...tl.tracks,
            [action.trackId]: {
              ...current,
              [action.flag]: !current[action.flag],
            },
          },
        };
      });

    case "item.add":
      return updateActiveTimeline(doc, (tl) => {
        const track = tl.tracks[action.item.trackId];
        if (!track || track.locked || !isClipCompatibleWithTrack(action.item.kind, track.kind)) {
          return tl;
        }
        return {
          ...tl,
          items: [...tl.items, action.item],
          selectedId: action.item.id,
          selectedIds: [action.item.id],
        };
      });

    case "item.addToNewTrack":
      return updateActiveTimeline(doc, (tl) => {
        if (!isClipCompatibleWithTrack(action.item.kind, action.kind)) return tl;
        const id = nextTrackId(tl, action.kind);
        const flags: TrackFlags = {
          kind: action.kind,
          hidden: false,
          muted: false,
          locked: false,
          collapsed: false,
        };
        const trackOrder =
          action.kind === "audio" ? [...tl.trackOrder, id] : [id, ...tl.trackOrder];
        const placed: TimelineItem = {
          ...action.item,
          trackId: id,
          startFrame: Math.max(0, Math.round(action.item.startFrame)),
        };
        return {
          ...tl,
          trackOrder,
          tracks: { ...tl.tracks, [id]: flags },
          items: [...tl.items, placed],
          selectedId: placed.id,
          selectedIds: [placed.id],
        };
      });

    case "item.move":
      return updateActiveTimeline(doc, (tl) => {
        const idx = tl.items.findIndex((i) => i.id === action.itemId);
        if (idx < 0) return tl;
        const item = tl.items[idx];
        const sourceTrack = tl.tracks[item.trackId];
        const targetTrackId = action.trackId ?? item.trackId;
        const targetTrack = tl.tracks[targetTrackId];
        if (
          sourceTrack?.locked ||
          !targetTrack ||
          targetTrack.locked ||
          !isClipCompatibleWithTrack(item.kind, targetTrack.kind)
        ) {
          return tl;
        }

        const nextStart = Math.max(0, Math.round(action.startFrame));
        if (nextStart === item.startFrame && targetTrackId === item.trackId) return tl;

        const items = tl.items.slice();
        items[idx] = { ...item, startFrame: nextStart, trackId: targetTrackId };
        return { ...tl, items };
      });

    case "item.moveBatch":
      return updateActiveTimeline(doc, (tl) => {
        if (action.moves.length === 0) return tl;
        const moveMap = new Map(action.moves.map((m) => [m.itemId, m]));
        let changed = false;
        const items = tl.items.map((item) => {
          const mv = moveMap.get(item.id);
          if (!mv) return item;
          const sourceTrack = tl.tracks[item.trackId];
          const targetTrackId = mv.trackId ?? item.trackId;
          const targetTrack = tl.tracks[targetTrackId];
          if (
            sourceTrack?.locked ||
            !targetTrack ||
            targetTrack.locked ||
            !isClipCompatibleWithTrack(item.kind, targetTrack.kind)
          ) {
            return item;
          }
          const nextStart = Math.max(0, Math.round(mv.startFrame));
          if (nextStart === item.startFrame && targetTrackId === item.trackId) return item;
          changed = true;
          return { ...item, startFrame: nextStart, trackId: targetTrackId };
        });
        return changed ? { ...tl, items } : tl;
      });

    case "item.moveToNewTrack":
      return updateActiveTimeline(doc, (tl) => {
        const idx = tl.items.findIndex((i) => i.id === action.itemId);
        if (idx < 0) return tl;
        const item = tl.items[idx];
        if (tl.tracks[item.trackId]?.locked) return tl;
        if (!isClipCompatibleWithTrack(item.kind, action.kind)) return tl;

        const newId = nextTrackId(tl, action.kind);
        const flags: TrackFlags = {
          kind: action.kind,
          hidden: false,
          muted: false,
          locked: false,
          collapsed: false,
        };
        const trackOrder =
          action.kind === "audio" ? [...tl.trackOrder, newId] : [newId, ...tl.trackOrder];
        const items = tl.items.slice();
        items[idx] = {
          ...item,
          trackId: newId,
          startFrame: Math.max(0, Math.round(action.startFrame)),
        };
        return {
          ...tl,
          trackOrder,
          tracks: { ...tl.tracks, [newId]: flags },
          items,
        };
      });

    case "item.trimLeft":
      return updateActiveTimeline(doc, (tl) => {
        const item = tl.items.find((i) => i.id === action.itemId);
        if (!item || tl.tracks[item.trackId]?.locked) return tl;
        // 左边缘对齐的关联片段一起修剪（solo 时只修剪当前片段）
        const group = [
          item,
          ...(action.solo ? [] : partnersOf(tl, item)).filter(
            (p) => p.startFrame === item.startFrame && !tl.tracks[p.trackId]?.locked
          ),
        ];
        const want = Math.round(action.newStartFrame);
        // 取各片段可达位置中最保守的一个，保证同组片段修剪后仍然对齐
        let clampedStart = want;
        for (const g of group) {
          const endFrame = g.startFrame + g.durationInFrames;
          const minStartBySrc =
            g.kind === "video" || g.kind === "audio"
              ? g.startFrame - Math.floor(g.srcInFrame / Math.max(0.05, rateAt(g, 0)))
              : 0;
          const c = Math.max(0, minStartBySrc, Math.min(endFrame - 1, want));
          clampedStart = want < item.startFrame ? Math.max(clampedStart, c) : Math.min(clampedStart, c);
        }
        const delta = clampedStart - item.startFrame;
        if (delta === 0) return tl;
        const ids = new Set(group.map((g) => g.id));
        const items = tl.items.map((g) => {
          if (!ids.has(g.id)) return g;
          const nextDuration = g.durationInFrames - delta;
          const nextSrcIn =
            g.kind === "video" || g.kind === "audio"
              ? Math.max(0, Math.round(g.srcInFrame + srcOffset(g, delta)))
              : g.srcInFrame;
          return {
            ...g,
            // 关键帧跟随内容平移
            transform: shiftTransform(g.transform, delta),
            startFrame: clampedStart,
            durationInFrames: nextDuration,
            srcInFrame: nextSrcIn,
            fadeInFrames: Math.min(g.fadeInFrames, nextDuration),
            fadeOutFrames: Math.min(g.fadeOutFrames, nextDuration),
          };
        });
        return { ...tl, items };
      });

    case "item.trimRight":
      return updateActiveTimeline(doc, (tl) => {
        const item = tl.items.find((i) => i.id === action.itemId);
        if (!item || tl.tracks[item.trackId]?.locked) return tl;
        const oldEnd = item.startFrame + item.durationInFrames;
        const nextEnd = Math.max(item.startFrame + 1, Math.round(action.newEndFrame));
        if (nextEnd === oldEnd) return tl;
        // 右边缘对齐的关联片段一起修剪（solo 时只修剪当前片段）
        const group = [
          item,
          ...(action.solo ? [] : partnersOf(tl, item)).filter(
            (p) =>
              p.startFrame + p.durationInFrames === oldEnd &&
              nextEnd > p.startFrame &&
              !tl.tracks[p.trackId]?.locked
          ),
        ];
        const ids = new Set(group.map((g) => g.id));
        const items = tl.items.map((g) => {
          if (!ids.has(g.id)) return g;
          const nextDuration = nextEnd - g.startFrame;
          return {
            ...g,
            durationInFrames: nextDuration,
            fadeInFrames: Math.min(g.fadeInFrames, nextDuration),
            fadeOutFrames: Math.min(g.fadeOutFrames, nextDuration),
          };
        });
        return { ...tl, items };
      });

    case "item.split":
      return updateActiveTimeline(doc, (tl) => {
        const idx = tl.items.findIndex((i) => i.id === action.itemId);
        if (idx < 0) return tl;
        const item = tl.items[idx];
        if (tl.tracks[item.trackId]?.locked) return tl;

        const cutFrame = Math.round(action.splitFrame);
        const offset = cutFrame - item.startFrame;
        if (offset <= 0 || offset >= item.durationInFrames) return tl;

        const leftDuration = offset;
        const rightDuration = item.durationInFrames - offset;
        const rightId = action.rightItemId ?? `clip_${crypto.randomUUID().replace(/-/g, "")}`;
        const rightSrcIn =
          item.kind === "video" || item.kind === "audio"
            ? item.srcInFrame + Math.round(srcOffset(item, offset))
            : item.srcInFrame;

        const [leftTransform, rightTransform] = splitTransform(item.transform, offset);
        const leftItem: TimelineItem = {
          ...item,
          transform: leftTransform,
          durationInFrames: leftDuration,
          fadeInFrames: Math.min(item.fadeInFrames, leftDuration),
          fadeOutFrames: 0,
        };
        const rightItem: TimelineItem = {
          ...item,
          transform: rightTransform,
          id: rightId,
          startFrame: cutFrame,
          durationInFrames: rightDuration,
          srcInFrame: rightSrcIn,
          fadeInFrames: 0,
          fadeOutFrames: Math.min(item.fadeOutFrames, rightDuration),
        };

        let items = tl.items.slice();
        items.splice(idx, 1, leftItem, rightItem);
        // 关联片段在同一帧一起分割，右半段组成新的关联组
        const rightIdOf = new Map<string, string>([[item.id, rightId]]);
        const leftGroupOf = new Map<string, string | null | undefined>([[item.id, item.linkGroup]]);
        for (const p of partnersOf(tl, item)) {
          if (tl.tracks[p.trackId]?.locked) continue;
          const pOffset = cutFrame - p.startFrame;
          if (pOffset <= 0 || pOffset >= p.durationInFrames) continue;
          const pRightId = `${rightId}_${p.kind === "audio" ? "a" : "l"}${rightIdOf.size}`;
          const [pl, pr] = splitTransform(p.transform, pOffset);
          const pIdx = items.findIndex((i) => i.id === p.id);
          items.splice(
            pIdx,
            1,
            { ...p, transform: pl, durationInFrames: pOffset, fadeInFrames: Math.min(p.fadeInFrames, pOffset), fadeOutFrames: 0 },
            {
              ...p,
              transform: pr,
              id: pRightId,
              startFrame: cutFrame,
              durationInFrames: p.durationInFrames - pOffset,
              srcInFrame:
                p.kind === "video" || p.kind === "audio"
                  ? p.srcInFrame + Math.round(srcOffset(p, pOffset))
                  : p.srcInFrame,
              fadeInFrames: 0,
              fadeOutFrames: Math.min(p.fadeOutFrames, p.durationInFrames - pOffset),
            }
          );
          rightIdOf.set(p.id, pRightId);
          leftGroupOf.set(p.id, p.linkGroup);
        }
        items = regroupRightHalves(items, rightIdOf, leftGroupOf);
        return {
          ...tl,
          items,
          // 原片段作为前一段的转场，现在由右半段与下一片段相接
          transitions: (tl.transitions ?? []).map((t) =>
            t.outgoingItemId === item.id ? { ...t, outgoingItemId: rightId } : t
          ),
          selectedId: rightId,
          selectedIds: [rightId],
        };
      });

    case "item.splitAtPlayhead":
      return updateActiveTimeline(doc, (tl) => {
        const cutFrame = Math.round(action.frame);
        const selectedSet = new Set(tl.selectedIds);
        let targets: TimelineItem[];

        if (action.allTracks) {
          targets = tl.items.filter(
            (i) =>
              !tl.tracks[i.trackId]?.locked &&
              cutFrame > i.startFrame &&
              cutFrame < i.startFrame + i.durationInFrames
          );
        } else if (selectedSet.size > 0) {
          targets = tl.items.filter(
            (i) =>
              selectedSet.has(i.id) &&
              !tl.tracks[i.trackId]?.locked &&
              cutFrame > i.startFrame &&
              cutFrame < i.startFrame + i.durationInFrames
          );
        } else {
          // 剪映单轨分割（⌘B）未选中时：切分播放头命中的最上层未锁片段
          const orderIdx = new Map(tl.trackOrder.map((id, idx) => [id, idx]));
          const hit = tl.items
            .filter(
              (i) =>
                !tl.tracks[i.trackId]?.locked &&
                cutFrame > i.startFrame &&
                cutFrame < i.startFrame + i.durationInFrames
            )
            .sort((a, b) => (orderIdx.get(a.trackId) ?? 999) - (orderIdx.get(b.trackId) ?? 999))[0];
          targets = hit ? [hit] : [];
        }

        if (targets.length === 0) return tl;
        // 关联片段一起分割
        for (const t of targets.slice()) {
          for (const p of partnersOf(tl, t)) {
            if (
              !targets.some((x) => x.id === p.id) &&
              !tl.tracks[p.trackId]?.locked &&
              cutFrame > p.startFrame &&
              cutFrame < p.startFrame + p.durationInFrames
            ) {
              targets.push(p);
            }
          }
        }
        const targetIds = new Set(targets.map((t) => t.id));
        const nextItems: TimelineItem[] = [];
        const newSelected: string[] = [];
        const rightIdOf = new Map<string, string>();

        for (const item of tl.items) {
          if (!targetIds.has(item.id)) {
            nextItems.push(item);
            continue;
          }
          const offset = cutFrame - item.startFrame;
          const rightDuration = item.durationInFrames - offset;
          const rightId = `clip_${crypto.randomUUID().replace(/-/g, "")}`;
          const rightSrcIn =
            item.kind === "video" || item.kind === "audio"
              ? item.srcInFrame + Math.round(srcOffset(item, offset))
              : item.srcInFrame;

          const [leftTransform, rightTransform] = splitTransform(item.transform, offset);
          rightIdOf.set(item.id, rightId);
          nextItems.push(
            {
              ...item,
              transform: leftTransform,
              durationInFrames: offset,
              fadeInFrames: Math.min(item.fadeInFrames, offset),
              fadeOutFrames: 0,
            },
            {
              ...item,
              transform: rightTransform,
              id: rightId,
              startFrame: cutFrame,
              durationInFrames: rightDuration,
              srcInFrame: rightSrcIn,
              fadeInFrames: 0,
              fadeOutFrames: Math.min(item.fadeOutFrames, rightDuration),
            }
          );
          newSelected.push(rightId);
        }
        const leftGroupOf = new Map(targets.map((t) => [t.id, t.linkGroup]));
        return {
          ...tl,
          items: regroupRightHalves(nextItems, rightIdOf, leftGroupOf),
          transitions: (tl.transitions ?? []).map((t) =>
            rightIdOf.has(t.outgoingItemId) ? { ...t, outgoingItemId: rightIdOf.get(t.outgoingItemId)! } : t
          ),
          selectedIds: newSelected,
          selectedId: newSelected[0] ?? null,
        };
      });

    case "item.trimToPlayheadLeft":
      return updateActiveTimeline(doc, (tl) => {
        const cutFrame = Math.round(action.frame);
        const ripple = action.ripple ?? true;
        const selectedSet = new Set(tl.selectedIds);
        const orderIdx = new Map(tl.trackOrder.map((id, idx) => [id, idx]));

        const candidates = tl.items
          .filter(
            (i) =>
              !tl.tracks[i.trackId]?.locked &&
              cutFrame > i.startFrame &&
              cutFrame < i.startFrame + i.durationInFrames &&
              (selectedSet.size === 0 || selectedSet.has(i.id))
          )
          .sort((a, b) => (orderIdx.get(a.trackId) ?? 999) - (orderIdx.get(b.trackId) ?? 999));

        const target = candidates[0];
        if (!target) return tl;

        const delta = cutFrame - target.startFrame;
        const nextDuration = target.durationInFrames - delta;
        const nextSrcIn =
          target.kind === "video" || target.kind === "audio"
            ? target.srcInFrame + Math.round(srcOffset(target, delta))
            : target.srcInFrame;

        const items = tl.items.map((item) => {
          if (item.id === target.id) {
            return {
              ...item,
              transform: shiftTransform(item.transform, delta),
              startFrame: ripple ? target.startFrame : cutFrame,
              durationInFrames: nextDuration,
              srcInFrame: nextSrcIn,
              fadeInFrames: Math.min(item.fadeInFrames, nextDuration),
              fadeOutFrames: Math.min(item.fadeOutFrames, nextDuration),
            };
          }
          if (ripple && item.trackId === target.trackId && item.startFrame >= target.startFrame + target.durationInFrames) {
            return { ...item, startFrame: Math.max(0, item.startFrame - delta) };
          }
          return item;
        });
        return { ...tl, items, selectedId: target.id, selectedIds: [target.id] };
      });

    case "item.trimToPlayheadRight":
      return updateActiveTimeline(doc, (tl) => {
        const cutFrame = Math.round(action.frame);
        const ripple = action.ripple ?? true;
        const selectedSet = new Set(tl.selectedIds);
        const orderIdx = new Map(tl.trackOrder.map((id, idx) => [id, idx]));

        const candidates = tl.items
          .filter(
            (i) =>
              !tl.tracks[i.trackId]?.locked &&
              cutFrame > i.startFrame &&
              cutFrame < i.startFrame + i.durationInFrames &&
              (selectedSet.size === 0 || selectedSet.has(i.id))
          )
          .sort((a, b) => (orderIdx.get(a.trackId) ?? 999) - (orderIdx.get(b.trackId) ?? 999));

        const target = candidates[0];
        if (!target) return tl;

        const nextDuration = cutFrame - target.startFrame;
        const cutDelta = target.durationInFrames - nextDuration;
        const oldEnd = target.startFrame + target.durationInFrames;

        const items = tl.items.map((item) => {
          if (item.id === target.id) {
            return {
              ...item,
              durationInFrames: nextDuration,
              fadeInFrames: Math.min(item.fadeInFrames, nextDuration),
              fadeOutFrames: Math.min(item.fadeOutFrames, nextDuration),
            };
          }
          if (ripple && item.trackId === target.trackId && item.startFrame >= oldEnd) {
            return { ...item, startFrame: Math.max(0, item.startFrame - cutDelta) };
          }
          return item;
        });
        return { ...tl, items, selectedId: target.id, selectedIds: [target.id] };
      });

    case "item.toggleDisabled":
      return updateActiveTimeline(doc, (tl) => {
        if (action.itemIds.length === 0) return tl;
        const idSet = new Set(action.itemIds);
        const targets = tl.items.filter(
          (i) => idSet.has(i.id) && !tl.tracks[i.trackId]?.locked
        );
        if (targets.length === 0) return tl;
        // 只要有一个未禁用，就全部禁用；否则全部恢复启用
        const nextDisabled = targets.some((i) => !i.disabled);
        const items = tl.items.map((i) =>
          idSet.has(i.id) && !tl.tracks[i.trackId]?.locked
            ? { ...i, disabled: nextDisabled }
            : i
        );
        return { ...tl, items };
      });

    case "item.update":
      return updateActiveTimeline(doc, (tl) => {
        const idx = tl.items.findIndex((i) => i.id === action.itemId);
        if (idx < 0) return tl;
        const item = tl.items[idx];
        if (tl.tracks[item.trackId]?.locked) return tl;
        const items = tl.items.slice();
        items[idx] = { ...item, ...action.patch, id: item.id };
        return { ...tl, items };
      });

    case "captionStyle.set":
      return updateActiveTimeline(doc, (tl) => {
        const base = action.preset ? captionPreset(action.preset) : captionStyleOf(tl);
        return { ...tl, captionStyle: { ...base, ...(action.patch ?? {}) } };
      });

    case "tl.setMagnetic":
      return updateActiveTimeline(doc, (tl) =>
        (tl.magnetic !== false) === action.enabled ? tl : { ...tl, magnetic: action.enabled }
      );

    case "zoom.apply":
    case "zoom.jumpCuts":
      return updateActiveTimeline(doc, (tl) => {
        const plan =
          action.type === "zoom.apply"
            ? action.itemIds.map((id) => ({ id, preset: action.preset }))
            : planJumpCutZoom(tl, action.trackId, action.preset);
        if (plan.length === 0) return tl;
        const presetOf = new Map(plan.map((p) => [p.id, p.preset]));
        const defaultAmount = ZOOM_PRESETS.find((p) => p.value === action.preset)?.amount ?? 0.12;
        const items = tl.items.map((i) => {
          const preset = presetOf.get(i.id);
          if (!preset || tl.tracks[i.trackId]?.locked) return i;
          return {
            ...i,
            transform: applyZoomPreset(i.transform, preset, i.durationInFrames, action.amount ?? defaultAmount),
          };
        });
        return { ...tl, items };
      });

    case "transition.set":
      return updateActiveTimeline(doc, (tl) => {
        const outgoing = tl.items.find((i) => i.id === action.outgoingItemId);
        if (!outgoing || tl.tracks[outgoing.trackId]?.locked) return tl;
        const others = (tl.transitions ?? []).filter((t) => t.outgoingItemId !== outgoing.id);
        if (action.kind === null) {
          return others.length === (tl.transitions ?? []).length ? tl : { ...tl, transitions: others };
        }
        const incoming = findNextAdjacent(tl, outgoing);
        if (!incoming) return tl;
        const existing = (tl.transitions ?? []).find((t) => t.outgoingItemId === outgoing.id);
        const transition: TransitionItem = {
          id: existing?.id ?? `tr_${Math.random().toString(36).slice(2, 10)}`,
          type: action.kind,
          durationInFrames: Math.max(1, Math.round(action.durationInFrames ?? existing?.durationInFrames ?? tl.fps * 0.5)),
          outgoingItemId: outgoing.id,
          incomingItemId: incoming.id,
          trackId: outgoing.trackId,
          enabled: true,
        };
        return { ...tl, transitions: [...others, transition] };
      });

    case "item.detachAudio":
      return updateActiveTimeline(doc, (tl) => detachAudio(tl, action.itemIds));

    case "item.reattachAudio":
      return updateActiveTimeline(doc, (tl) => reattachAudio(tl, action.itemIds));

    case "item.unlink":
      return updateActiveTimeline(doc, (tl) => unlinkItems(tl, action.itemIds));

    case "item.jlCut":
      return updateActiveTimeline(doc, (tl) => jlCut(tl, doc.assets, action.itemId, action.mode, action.frames));

    case "item.freezeFrame": {
      const tl0 = getActiveTimeline(doc);
      const item = tl0.items.find((i) => i.id === action.itemId);
      if (!item || tl0.tracks[item.trackId]?.locked) return doc;
      const frame = Math.round(action.frame);
      if (frame < item.startFrame || frame >= item.startFrame + item.durationInFrames) return doc;
      const dur = Math.max(1, Math.round(action.durationFrames));
      let next = reduceAction(doc, { type: "asset.add", assets: [action.stillAsset] });
      const rightId = `${item.id}_fr${frame}`;
      if (frame > item.startFrame) next = reduceAction(next, { type: "item.split", itemId: item.id, splitFrame: frame, rightItemId: rightId });
      const local = frame - item.startFrame;
      const still: TimelineItem = {
        ...item,
        id: action.stillItemId ?? `clip_${crypto.randomUUID().replace(/-/g, "")}`,
        kind: "image",
        sourceAssetId: action.stillAsset.id,
        startFrame: frame,
        durationInFrames: dur,
        srcInFrame: 0,
        playbackRate: 1,
        // 动画在这一帧的取值作为静态值（静帧不再带关键帧）
        transform: { ...evalTransform(item.transform, local), keyframes: undefined },
        fadeInFrames: 0,
        fadeOutFrames: 0,
        linkGroup: null,
        audioDetached: false,
        label: `定格 · ${item.label ?? ""}`.trim(),
      };
      return updateActiveTimeline(next, (tl) => {
        const magneticMain = tl.magnetic !== false && mainTrackId(tl) === item.trackId;
        // 磁吸主轨由重排顺延；其他情况手动把同轨后面的片段（连同关联片段）后移
        const shiftIds = new Set<string>();
        if (!magneticMain) {
          for (const i of tl.items) {
            if (i.trackId === item.trackId && i.startFrame >= frame) {
              shiftIds.add(i.id);
              for (const p of partnersOf(tl, i)) shiftIds.add(p.id);
            }
          }
        }
        const shifted = tl.items.map((i) => (shiftIds.has(i.id) ? { ...i, startFrame: i.startFrame + dur } : i));
        // 静帧排在后半段之前：磁吸同位置时按数组顺序决定先后
        const at = shifted.findIndex((i) => i.trackId === item.trackId && i.startFrame >= frame && i.id !== still.id);
        const items = shifted.slice();
        items.splice(at < 0 ? items.length : at, 0, still);
        return { ...tl, items, selectedId: still.id, selectedIds: [still.id] };
      });
    }

    case "item.reverse": {
      const tl0 = getActiveTimeline(doc);
      const item = tl0.items.find((i) => i.id === action.itemId);
      if (!item || !item.sourceAssetId || item.reversedFrom || tl0.tracks[item.trackId]?.locked) return doc;
      const srcLen = srcLength(item);
      const same = (i: TimelineItem) =>
        i.sourceAssetId === item.sourceAssetId && i.srcInFrame === item.srcInFrame &&
        i.startFrame === item.startFrame && i.durationInFrames === item.durationInFrames;
      const targets = new Set([item.id, ...partnersOf(tl0, item).filter(same).map((p) => p.id)]);
      const next = reduceAction(doc, { type: "asset.add", assets: [action.reversedAsset] });
      return updateActiveTimeline(next, (tl) => ({
        ...tl,
        items: tl.items.map((i) =>
          targets.has(i.id)
            ? {
                ...i,
                sourceAssetId: action.reversedAsset.id,
                srcInFrame: 0,
                reversedFrom: { assetId: item.sourceAssetId as string, srcInFrame: item.srcInFrame, srcLengthFrames: srcLen },
                label: `倒放 · ${i.label ?? ""}`.trim(),
              }
            : i
        ),
      }));
    }

    case "item.unreverse":
      return updateActiveTimeline(doc, (tl) => {
        const item = tl.items.find((i) => i.id === action.itemId);
        const rf = item?.reversedFrom;
        if (!item || !rf || tl.tracks[item.trackId]?.locked) return tl;
        const targets = new Set([item.id, ...partnersOf(tl, item).filter((p) => p.reversedFrom && p.sourceAssetId === item.sourceAssetId).map((p) => p.id)]);
        return {
          ...tl,
          items: tl.items.map((i) => {
            if (!targets.has(i.id) || !i.reversedFrom) return i;
            const f = i.reversedFrom;
            // 倒序文件里的 [r, r + 长度] 对应原素材的 [起点 + 总长 − r − 长度, 起点 + 总长 − r]
            const len = srcLength(i);
            const srcIn = Math.max(0, Math.round(f.srcInFrame + f.srcLengthFrames - i.srcInFrame - len));
            return {
              ...i,
              sourceAssetId: f.assetId,
              srcInFrame: srcIn,
              reversedFrom: null,
              label: (i.label ?? "").replace(/^倒放 · /, ""),
            };
          }),
        };
      });

    case "item.packCompound":
      return packCompound(doc, getActiveTimeline(doc), action.itemIds, {
        compoundId: action.compoundId ?? `clip_${crypto.randomUUID().replace(/-/g, "")}`,
        subTimelineId: action.subTimelineId ?? `tl_cmp_${crypto.randomUUID().replace(/-/g, "")}`,
      });

    case "item.unpackCompound":
      return unpackCompound(doc, getActiveTimeline(doc), action.itemId, action.idSuffix ?? crypto.randomUUID().slice(0, 6));

    case "item.setSpeedCurve":
      return updateActiveTimeline(doc, (tl) => {
        const item = tl.items.find((i) => i.id === action.itemId);
        if (!item || tl.tracks[item.trackId]?.locked || (item.kind !== "video" && item.kind !== "audio")) return tl;
        const preset = action.curve ? SPEED_CURVES.find((c) => c.id === action.curve) : null;
        if (action.curve && !preset) return tl;
        const aligned = (i: TimelineItem) =>
          i.sourceAssetId === item.sourceAssetId && i.srcInFrame === item.srcInFrame &&
          i.startFrame === item.startFrame && i.durationInFrames === item.durationInFrames;
        const targets = new Set([item.id, ...partnersOf(tl, item).filter(aligned).map((p) => p.id)]);
        return {
          ...tl,
          items: tl.items.map((i) =>
            targets.has(i.id) ? (preset ? applySpeedCurve(i, preset.points) : clearSpeedCurve(i)) : i
          ),
        };
      });

    case "item.roll":
      return updateActiveTimeline(doc, (tl) =>
        rollCut(tl, doc.assets, action.leftItemId, action.rightItemId, action.deltaFrames)
      );

    case "item.remove":
      return updateActiveTimeline(doc, (tl) => {
        const removeSet = new Set(action.itemIds);
        const nextItems = tl.items.filter((i) => {
          if (!removeSet.has(i.id)) return true;
          return Boolean(tl.tracks[i.trackId]?.locked);
        });
        if (nextItems.length === tl.items.length) return tl;
        const remainingSelected = tl.selectedIds.filter((id) => !removeSet.has(id));
        return pruneTransitions({
          ...tl,
          items: nextItems,
          selectedIds: remainingSelected,
          selectedId: remainingSelected[0] ?? null,
        });
      });

    case "item.rippleDelete":
      return updateActiveTimeline(doc, (tl) => {
        const removeSet = new Set(action.itemIds);
        const removedByTrack = new Map<string, TimelineItem[]>();
        const kept: TimelineItem[] = [];

        for (const item of tl.items) {
          if (removeSet.has(item.id) && !tl.tracks[item.trackId]?.locked) {
            const list = removedByTrack.get(item.trackId) ?? [];
            list.push(item);
            removedByTrack.set(item.trackId, list);
          } else {
            kept.push(item);
          }
        }
        if (removedByTrack.size === 0) return tl;

        const shifted = kept.map((item) => {
          const removedList = removedByTrack.get(item.trackId);
          if (!removedList || removedList.length === 0) return item;
          let shift = 0;
          for (const rem of removedList) {
            if (rem.startFrame + rem.durationInFrames <= item.startFrame) {
              shift += rem.durationInFrames;
            }
          }
          if (shift === 0) return item;
          return { ...item, startFrame: Math.max(0, item.startFrame - shift) };
        });

        const remainingSelected = tl.selectedIds.filter((id) => !removeSet.has(id));
        return pruneTransitions({
          ...tl,
          items: shifted,
          selectedIds: remainingSelected,
          selectedId: remainingSelected[0] ?? null,
        });
      });

    case "item.paste":
      return updateActiveTimeline(doc, (tl) => {
        if (action.items.length === 0) return tl;
        const minStart = Math.min(...action.items.map((i) => i.startFrame));
        const pasted: TimelineItem[] = [];
        for (const src of action.items) {
          const targetTrack = tl.tracks[src.trackId];
          const trackId =
            targetTrack && !targetTrack.locked && isClipCompatibleWithTrack(src.kind, targetTrack.kind)
              ? src.trackId
              : tl.trackOrder.find(
                  (id) =>
                    tl.tracks[id] &&
                    !tl.tracks[id].locked &&
                    isClipCompatibleWithTrack(src.kind, tl.tracks[id].kind)
                );
          if (!trackId) continue;
          pasted.push({
            ...structuredClone(src),
            id: `clip_${crypto.randomUUID().replace(/-/g, "")}`,
            trackId,
            startFrame: Math.max(0, Math.round(action.atFrame + (src.startFrame - minStart))),
          });
        }
        if (pasted.length === 0) return tl;
        const ids = pasted.map((p) => p.id);
        return {
          ...tl,
          items: [...tl.items, ...relinkPasted(pasted)],
          selectedIds: ids,
          selectedId: ids[0] ?? null,
        };
      });

    case "item.duplicate":
      return updateActiveTimeline(doc, (tl) => {
        const item = tl.items.find((i) => i.id === action.itemId);
        if (!item || tl.tracks[item.trackId]?.locked) return tl;
        const copyId = action.copyId ?? `clip_${crypto.randomUUID().replace(/-/g, "")}`;
        const copy: TimelineItem = {
          ...item,
          id: copyId,
          startFrame: item.startFrame + item.durationInFrames,
          linkGroup: item.linkGroup ? `lnk_${copyId}` : item.linkGroup,
        };
        // 关联片段一起复制，副本组成新的关联组
        const partnerCopies: TimelineItem[] = partnersOf(tl, item).map((p, n) => ({
          ...p,
          id: `${copyId}_${p.kind === "audio" ? "a" : "l"}${n}`,
          startFrame: p.startFrame + item.durationInFrames,
          linkGroup: `lnk_${copyId}`,
        }));
        return {
          ...tl,
          items: [...tl.items, copy, ...partnerCopies],
          selectedId: copyId,
          selectedIds: [copyId],
        };
      });

    case "marker.add":
      return updateActiveTimeline(doc, (tl) => {
        const frame = Math.max(0, Math.round(action.fromFrame));
        const existing = tl.markers.find((m) => m.fromFrame === frame);
        if (existing) return tl;
        const marker = {
          id: `mk_${crypto.randomUUID().replace(/-/g, "")}`,
          fromFrame: frame,
          durationFrames: 0,
          label: action.label?.trim() || `标记 ${tl.markers.length + 1}`,
          color: action.color ?? "#38bdf8",
        };
        return {
          ...tl,
          markers: [...tl.markers, marker].sort((a, b) => a.fromFrame - b.fromFrame),
        };
      });

    case "marker.remove":
      return updateActiveTimeline(doc, (tl) => {
        const next = tl.markers.filter((m) => m.id !== action.markerId);
        if (next.length === tl.markers.length) return tl;
        return { ...tl, markers: next };
      });

    case "select":
      return updateActiveTimeline(doc, (tl) => {
        const picked = new Set(action.itemIds);
        if (!action.solo) {
          // 选中片段时连带选中关联片段（主片段排在前面）
          for (const id of action.itemIds) {
            const it = tl.items.find((i) => i.id === id);
            if (it) for (const p of partnersOf(tl, it)) picked.add(p.id);
          }
        }
        const uniq = Array.from(picked);
        const same =
          uniq.length === tl.selectedIds.length &&
          uniq.every((id, idx) => tl.selectedIds[idx] === id);
        if (same) return tl;
        return {
          ...tl,
          selectedIds: uniq,
          selectedId: uniq[0] ?? null,
        };
      });

    case "selectAll":
      return updateActiveTimeline(doc, (tl) => {
        const ids = tl.items
          .filter((i) => !tl.tracks[i.trackId]?.locked)
          .map((i) => i.id);
        return {
          ...tl,
          selectedIds: ids,
          selectedId: ids[0] ?? null,
        };
      });

    case "tl.switch": {
      if (doc.activeTimelineId === action.timelineId) return doc;
      if (!doc.timelines.some((t) => t.id === action.timelineId)) return doc;
      return { ...doc, activeTimelineId: action.timelineId };
    }

    case "tl.setFps": {
      const nextFps = Math.max(12, Math.min(120, Math.round(action.fps)));
      return updateActiveTimeline(doc, (tl) => {
        if (tl.fps === nextFps) return tl;
        const ratio = nextFps / Math.max(1, tl.fps);
        return {
          ...tl,
          fps: nextFps,
          items: tl.items.map((item) => ({
            ...item,
            startFrame: Math.max(0, Math.round(item.startFrame * ratio)),
            durationInFrames: Math.max(1, Math.round(item.durationInFrames * ratio)),
            srcInFrame: Math.max(0, Math.round(item.srcInFrame * ratio)),
            fadeInFrames: Math.max(0, Math.round(item.fadeInFrames * ratio)),
            fadeOutFrames: Math.max(0, Math.round(item.fadeOutFrames * ratio)),
          })),
          markers: tl.markers.map((mk) => ({
            ...mk,
            fromFrame: Math.max(0, Math.round(mk.fromFrame * ratio)),
          })),
        };
      });
    }
  }
}

export interface EditorHistory {
  past: ProjectDoc[];
  present: ProjectDoc;
  future: ProjectDoc[];
  gesture?: "open" | "pushed";
}

export const HISTORY_LIMIT = 100;

function pushHistory(past: ProjectDoc[], doc: ProjectDoc): ProjectDoc[] {
  return [...past, doc].slice(-HISTORY_LIMIT);
}

export function applyAnyAction(
  present: ProjectDoc,
  action: AnyAction
): { next: ProjectDoc; mutating: boolean } {
  if (action.type !== "batch") {
    const next = projectReduce(present, action);
    return { next, mutating: next !== present && MUTATING_ACTION_TYPES.has(action.type) };
  }
  let next = present;
  let mutating = false;
  for (const entry of action.actions) {
    const reduced = projectReduce(next, entry);
    if (reduced !== next && MUTATING_ACTION_TYPES.has(entry.type)) {
      mutating = true;
    }
    next = reduced;
  }
  return { next, mutating };
}

export function createEditorHistory(doc: ProjectDoc): EditorHistory {
  return { past: [], present: doc, future: [] };
}

export function historyReduce(
  h: EditorHistory,
  action: AnyAction | HistoryControlAction
): EditorHistory {
  switch (action.type) {
    case "history.beginGesture":
      return h.gesture ? h : { ...h, gesture: "open" };
    case "history.endGesture":
      return h.gesture ? { ...h, gesture: undefined } : h;
    case "undo": {
      if (h.past.length === 0) return h;
      const previous = h.past[h.past.length - 1];
      return {
        past: h.past.slice(0, -1),
        present: previous,
        future: [h.present, ...h.future],
        gesture: undefined,
      };
    }
    case "redo": {
      if (h.future.length === 0) return h;
      const next = h.future[0];
      return {
        past: pushHistory(h.past, h.present),
        present: next,
        future: h.future.slice(1),
        gesture: undefined,
      };
    }
    case "doc.syncRevision":
      return {
        ...h,
        present: {
          ...h.present,
          revision: action.revision,
          updatedAt: action.updatedAt,
        },
      };
    case "doc.applyExternal":
      return {
        past: pushHistory(h.past, h.present),
        present: action.doc,
        future: [],
        gesture: undefined,
      };
    case "doc.load":
      return createEditorHistory(action.doc);
    default: {
      const { next, mutating } = applyAnyAction(h.present, action);
      if (next === h.present) return h;
      if (mutating) {
        if (h.gesture === "pushed") {
          return { ...h, present: next, future: [] };
        }
        return {
          past: pushHistory(h.past, h.present),
          present: next,
          future: [],
          ...(h.gesture ? { gesture: "pushed" as const } : {}),
        };
      }
      return { ...h, present: next };
    }
  }
}
