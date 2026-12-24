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
import { captionPresetFor, captionStyleOf, followOrientation } from "./captions.ts";
import { magnetize } from "./magnetic.ts";
import { isDifferentContent, relinkedAsset, renameAssetId } from "./relink.ts";
import { packCompound, unpackCompound } from "./compound.ts";
import {
  engineDetachAudio,
  engineEdit,
  engineJlCut,
  engineMove,
  engineReattachAudio,
  engineRemove,
  engineRippleDelete,
  engineRoll,
  engineSplit,
  engineTrimLeft,
  engineTrimRight,
  engineTrimToPlayhead,
} from "./engine.ts";
import { partnersOf, relinkPasted, unlinkItems } from "./linked.ts";
import { applyZoomPreset, planJumpCutZoom, ZOOM_PRESETS } from "./keyframes.ts";
import { findNextAdjacent } from "./transitions.ts";

export type AtomicAction =
  | { type: "project.rename"; name: string }
  | { type: "asset.add"; assets: MediaAsset[] }
  /** 校正素材宽高（旧版本把带旋转信息的竖屏视频记反了）；不进撤销栈 */
  | { type: "asset.setSizes"; sizes: Record<string, [number, number]> }
  /** withClips：连同全部时间轴里用到它的片段一起删除；有片段在锁定轨道上时整个操作不生效 */
  | { type: "asset.remove"; assetId: string; withClips?: boolean }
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
  /** 换画布尺寸（画幅）：片段的缩放与位置按画面比例保存，不用改 */
  | { type: "tl.setCanvas"; width: number; height: number }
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
  "tl.setCanvas",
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

/** 第一个画面决定横竖：竖屏素材放进横屏画布会两侧黑边、字幕伸到黑边里 */
function fitCanvasToFirstClip(doc: ProjectDoc, tl: Timeline, item: TimelineItem): Timeline {
  const isVisual = (kind: TimelineItem["kind"]) => kind === "video" || kind === "image";
  if (!isVisual(item.kind) || tl.items.some((i) => isVisual(i.kind))) return tl;
  const asset = doc.assets.find((a) => a.id === item.sourceAssetId);
  if (!asset?.width || !asset.height) return tl;
  const mismatch =
    (asset.width > asset.height && tl.width < tl.height) || (asset.width < asset.height && tl.width > tl.height);
  if (!mismatch) return tl;
  return resizeCanvas(tl, tl.height, tl.width);
}

function resizeCanvas(tl: Timeline, width: number, height: number): Timeline {
  return { ...tl, width, height, captionStyle: followOrientation(captionStyleOf(tl), tl.height > tl.width, height > width) };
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
  // 切换帧率只是换算单位，内容与先后顺序不变；磁吸按帧比较前后位置，会把已换算过的标记再移动一次
  if (action.type === "tl.setFps") return next;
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

    case "asset.setSizes": {
      let changed = false;
      const assets = doc.assets.map((a) => {
        const size = action.sizes[a.id];
        if (!size || (a.width === size[0] && a.height === size[1])) return a;
        changed = true;
        return { ...a, width: size[0], height: size[1] };
      });
      return changed ? { ...doc, assets } : doc;
    }

    case "asset.relink": {
      const byId = new Map(action.relinks.map((r) => [r.assetId, r]));
      const replaced: string[] = [];
      let changed = false;
      const assets = doc.assets.map((a) => {
        const r = byId.get(a.id);
        if (!r || r.path === (a.originalFilePath || a.src)) return a;
        changed = true;
        if (isDifferentContent(a, r.probed)) replaced.push(a.id);
        return relinkedAsset(a, r.path, r.probed);
      });
      if (!changed) return doc;
      const next = { ...doc, updatedAt: new Date().toISOString(), assets };
      return replaced.reduce((d, id) => renameAssetId(d, id, `asset_${crypto.randomUUID().replace(/-/g, "")}`), next);
    }

    case "asset.remove": {
      const nextAssets = doc.assets.filter((a) => a.id !== action.assetId);
      if (nextAssets.length === doc.assets.length) return doc;
      const uses = (i: TimelineItem) => i.sourceAssetId === action.assetId;
      const timelines = action.withClips
        ? doc.timelines.map((tl) => {
            const ids = tl.items.filter(uses).map((i) => i.id);
            if (ids.length === 0) return tl;
            const next = engineRemove(tl, ids);
            const selectedIds = tl.selectedIds.filter((id) => next.items.some((i) => i.id === id));
            return { ...next, selectedIds, selectedId: selectedIds[0] ?? null };
          })
        : doc.timelines;
      if (action.withClips && timelines.some((tl) => tl.items.some(uses))) return doc;
      return {
        ...doc,
        updatedAt: new Date().toISOString(),
        assets: nextAssets,
        timelines,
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
          ...fitCanvasToFirstClip(doc, tl, action.item),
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
          ...fitCanvasToFirstClip(doc, tl, placed),
          trackOrder,
          tracks: { ...tl.tracks, [id]: flags },
          items: [...tl.items, placed],
          selectedId: placed.id,
          selectedIds: [placed.id],
        };
      });

    case "item.move":
      // 移动规则（关联片段跟随、锁定 / 轨道类型检查）由剪辑引擎执行
      return updateActiveTimeline(doc, (tl) =>
        engineMove(tl, [{ itemId: action.itemId, startFrame: action.startFrame, trackId: action.trackId }], action.solo ?? false)
      );

    case "item.moveBatch":
      return updateActiveTimeline(doc, (tl) => (action.moves.length === 0 ? tl : engineMove(tl, action.moves)));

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
      // 修剪规则（边缘对齐的关联片段一起修剪、素材开头限制、关键帧跟随）由剪辑引擎执行
      return updateActiveTimeline(doc, (tl) => engineTrimLeft(tl, action.itemId, action.newStartFrame, action.solo ?? false));

    case "item.trimRight":
      return updateActiveTimeline(doc, (tl) => engineTrimRight(tl, action.itemId, action.newEndFrame, action.solo ?? false));

    case "item.split":
      return updateActiveTimeline(doc, (tl) => {
        const item = tl.items.find((i) => i.id === action.itemId);
        if (!item || tl.tracks[item.trackId]?.locked) return tl;
        const cutFrame = Math.round(action.splitFrame);
        const offset = cutFrame - item.startFrame;
        if (offset <= 0 || offset >= item.durationInFrames) return tl;
        // 分割规则（关键帧拆分、源入点、关联片段一起分割、转场改接右半段）由剪辑引擎执行，与 AI 工具同一份实现
        const rightId = action.rightItemId ?? `clip_${crypto.randomUUID().replace(/-/g, "")}`;
        const next = engineSplit(tl, item.id, cutFrame, rightId);
        return next === tl ? tl : { ...next, selectedId: rightId, selectedIds: [rightId] };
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

        // 每个目标都交给剪辑引擎分割（与剃刀、AI 的 split_clip 同一份实现）；关联片段由引擎一起切，已切过的跳过
        let next = tl;
        for (const t of targets) {
          const cur = next.items.find((i) => i.id === t.id);
          if (!cur || cutFrame >= cur.startFrame + cur.durationInFrames) continue;
          next = engineSplit(next, t.id, cutFrame, `clip_${crypto.randomUUID().replace(/-/g, "")}`);
        }
        if (next === tl) return tl;
        const before = new Set(tl.items.map((i) => i.id));
        const rights = next.items.filter((i) => !before.has(i.id)).map((i) => i.id);
        return { ...next, selectedIds: rights, selectedId: rights[0] ?? null };
      });

    case "item.trimToPlayheadLeft":
      return updateActiveTimeline(doc, (tl) => {
        const r = engineTrimToPlayhead(tl, action.frame, true, action.ripple ?? true, tl.selectedIds);
        return r.targetId ? { ...r.tl, selectedId: r.targetId, selectedIds: [r.targetId] } : tl;
      });

    case "item.trimToPlayheadRight":
      return updateActiveTimeline(doc, (tl) => {
        const r = engineTrimToPlayhead(tl, action.frame, false, action.ripple ?? true, tl.selectedIds);
        return r.targetId ? { ...r.tl, selectedId: r.targetId, selectedIds: [r.targetId] } : tl;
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
        const base = action.preset ? captionPresetFor(action.preset, tl.height > tl.width) : captionStyleOf(tl);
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
      return updateActiveTimeline(doc, (tl) => engineDetachAudio(tl, action.itemIds));

    case "item.reattachAudio":
      return updateActiveTimeline(doc, (tl) => engineReattachAudio(tl, action.itemIds));

    case "item.unlink":
      return updateActiveTimeline(doc, (tl) => unlinkItems(tl, action.itemIds));

    case "item.jlCut":
      // J/L 剪辑与滚动编辑由剪辑引擎执行（与 AI 的 jl_cut 工具同一份实现）
      return updateActiveTimeline(doc, (tl) => engineJlCut(tl, doc.assets, action.itemId, action.mode, action.frames));

    case "item.freezeFrame": {
      const tl0 = getActiveTimeline(doc);
      const item = tl0.items.find((i) => i.id === action.itemId);
      if (!item || tl0.tracks[item.trackId]?.locked) return doc;
      const frame = Math.round(action.frame);
      if (frame < item.startFrame || frame >= item.startFrame + item.durationInFrames) return doc;
      const stillId = action.stillItemId ?? `clip_${crypto.randomUUID().replace(/-/g, "")}`;
      const next = reduceAction(doc, { type: "asset.add", assets: [action.stillAsset] });
      // 定格规则（切开片段与关联片段、插入静帧、后续顺延）由剪辑引擎执行（与 AI 的 freeze_frame 同一份实现）
      return updateActiveTimeline(next, (tl) => {
        const r = engineEdit("freeze", tl, {
          itemId: item.id,
          frame,
          duration: Math.max(1, Math.round(action.durationFrames)),
          assetId: action.stillAsset.id,
          stillId,
        });
        return r === tl ? tl : { ...r, selectedId: stillId, selectedIds: [stillId] };
      });
    }

    case "item.reverse": {
      const tl0 = getActiveTimeline(doc);
      const item = tl0.items.find((i) => i.id === action.itemId);
      if (!item || !item.sourceAssetId || item.reversedFrom || tl0.tracks[item.trackId]?.locked) return doc;
      const next = reduceAction(doc, { type: "asset.add", assets: [action.reversedAsset] });
      return updateActiveTimeline(next, (tl) => engineEdit("reverse", tl, { itemId: item.id, assetId: action.reversedAsset.id }));
    }

    case "item.unreverse":
      return updateActiveTimeline(doc, (tl) => {
        const item = tl.items.find((i) => i.id === action.itemId);
        if (!item?.reversedFrom || tl.tracks[item.trackId]?.locked) return tl;
        return engineEdit("unreverse", tl, { itemId: item.id });
      });

    case "item.packCompound":
      return packCompound(doc, getActiveTimeline(doc), action.itemIds, {
        compoundId: action.compoundId ?? `clip_${crypto.randomUUID().replace(/-/g, "")}`,
        subTimelineId: action.subTimelineId ?? `tl_cmp_${crypto.randomUUID().replace(/-/g, "")}`,
      });

    case "item.unpackCompound":
      return unpackCompound(doc, getActiveTimeline(doc), action.itemId, action.idSuffix ?? crypto.randomUUID().slice(0, 6));

    case "item.setSpeedCurve":
      // 曲线变速（源内容不变、按平均速度重算时长、对齐的关联原声一起变）由剪辑引擎执行
      return updateActiveTimeline(doc, (tl) => engineEdit("speedCurve", tl, { itemId: action.itemId, curve: action.curve }));

    case "item.roll":
      return updateActiveTimeline(doc, (tl) =>
        engineRoll(tl, doc.assets, action.leftItemId, action.rightItemId, action.deltaFrames)
      );

    case "item.remove":
      return updateActiveTimeline(doc, (tl) => {
        const removeSet = new Set(action.itemIds);
        // 删除规则（关联片段一起删、锁定轨道跳过、转场清理）由剪辑引擎执行
        const next = engineRemove(tl, action.itemIds);
        if (next === tl) return tl;
        const remainingSelected = tl.selectedIds.filter((id) => !removeSet.has(id) && next.items.some((i) => i.id === id));
        return { ...next, selectedIds: remainingSelected, selectedId: remainingSelected[0] ?? null };
      });

    case "item.rippleDelete":
      return updateActiveTimeline(doc, (tl) => {
        const removeSet = new Set(action.itemIds);
        // 波纹删除规则（关联片段一起删、各轨按被删时长前移、锁定轨道跳过）由剪辑引擎执行
        const next = engineRippleDelete(tl, action.itemIds);
        if (next === tl) return tl;
        const remainingSelected = tl.selectedIds.filter((id) => !removeSet.has(id) && next.items.some((i) => i.id === id));
        return { ...next, selectedIds: remainingSelected, selectedId: remainingSelected[0] ?? null };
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

    case "tl.setCanvas": {
      const { width, height } = action;
      if (!(width >= 16 && height >= 16 && width <= 8192 && height <= 8192)) return doc;
      return updateActiveTimeline(doc, (tl) => (tl.width === width && tl.height === height ? tl : resizeCanvas(tl, width, height)));
    }

    case "tl.setFps": {
      const nextFps = Math.max(12, Math.min(120, Math.round(action.fps)));
      return updateActiveTimeline(doc, (tl) => {
        if (tl.fps === nextFps) return tl;
        // 所有以帧计的量（片段、入点、关键帧、转场、标记…）由剪辑引擎按物理时间换算
        return { ...engineEdit("convertFps", tl, { fps: nextFps }), fps: nextFps };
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
