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
import { magnetize } from "./magnetic.ts";
import { applyZoomPreset, planJumpCutZoom, shiftTransform, splitTransform, ZOOM_PRESETS } from "./keyframes.ts";
import { findNextAdjacent, pruneTransitions } from "./transitions.ts";

export type AtomicAction =
  | { type: "project.rename"; name: string }
  | { type: "asset.add"; assets: MediaAsset[] }
  | { type: "asset.remove"; assetId: string }
  | { type: "track.add"; kind: TrackKind }
  | { type: "track.remove"; trackId: string }
  | { type: "track.toggleFlag"; trackId: string; flag: "hidden" | "muted" | "locked" | "ducking" }
  | { type: "item.add"; item: TimelineItem }
  | { type: "item.addToNewTrack"; kind: TrackKind; item: TimelineItem }
  | { type: "item.move"; itemId: string; startFrame: number; trackId?: string }
  | {
      type: "item.moveBatch";
      moves: Array<{ itemId: string; startFrame: number; trackId?: string }>;
    }
  | { type: "item.moveToNewTrack"; itemId: string; kind: TrackKind; startFrame: number }
  | { type: "item.trimLeft"; itemId: string; newStartFrame: number }
  | { type: "item.trimRight"; itemId: string; newEndFrame: number }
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
  | { type: "select"; itemIds: string[] }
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

export function projectReduce(doc: ProjectDoc, action: AtomicAction): ProjectDoc {
  const next = reduceAction(doc, action);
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
        const idx = tl.items.findIndex((i) => i.id === action.itemId);
        if (idx < 0) return tl;
        const item = tl.items[idx];
        if (tl.tracks[item.trackId]?.locked) return tl;

        const endFrame = item.startFrame + item.durationInFrames;
        const minStartBySrc =
          item.kind === "video" || item.kind === "audio"
            ? item.startFrame - Math.floor(item.srcInFrame / Math.max(0.05, item.playbackRate))
            : 0;
        const clampedStart = Math.max(
          0,
          minStartBySrc,
          Math.min(endFrame - 1, Math.round(action.newStartFrame))
        );
        const delta = clampedStart - item.startFrame;
        if (delta === 0) return tl;

        const nextDuration = item.durationInFrames - delta;
        const nextSrcIn =
          item.kind === "video" || item.kind === "audio"
            ? Math.max(0, Math.round(item.srcInFrame + delta * item.playbackRate))
            : item.srcInFrame;

        const items = tl.items.slice();
        items[idx] = {
          ...item,
          // 关键帧跟随内容平移
          transform: shiftTransform(item.transform, delta),
          startFrame: clampedStart,
          durationInFrames: nextDuration,
          srcInFrame: nextSrcIn,
          fadeInFrames: Math.min(item.fadeInFrames, nextDuration),
          fadeOutFrames: Math.min(item.fadeOutFrames, nextDuration),
        };
        return { ...tl, items };
      });

    case "item.trimRight":
      return updateActiveTimeline(doc, (tl) => {
        const idx = tl.items.findIndex((i) => i.id === action.itemId);
        if (idx < 0) return tl;
        const item = tl.items[idx];
        if (tl.tracks[item.trackId]?.locked) return tl;

        const nextEnd = Math.max(item.startFrame + 1, Math.round(action.newEndFrame));
        const nextDuration = nextEnd - item.startFrame;
        if (nextDuration === item.durationInFrames) return tl;

        const items = tl.items.slice();
        items[idx] = {
          ...item,
          durationInFrames: nextDuration,
          fadeInFrames: Math.min(item.fadeInFrames, nextDuration),
          fadeOutFrames: Math.min(item.fadeOutFrames, nextDuration),
        };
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
            ? item.srcInFrame + Math.round(offset * item.playbackRate)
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

        const items = tl.items.slice();
        items.splice(idx, 1, leftItem, rightItem);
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
              ? item.srcInFrame + Math.round(offset * item.playbackRate)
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
        return {
          ...tl,
          items: nextItems,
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
            ? target.srcInFrame + Math.round(delta * target.playbackRate)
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
          items: [...tl.items, ...pasted],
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
        };
        return {
          ...tl,
          items: [...tl.items, copy],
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
        const uniq = Array.from(new Set(action.itemIds));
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
