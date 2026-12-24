import { applyAnyAction, type AtomicAction } from "./reducer.ts";
import {
  defaultClipFilters,
  defaultClipTransform,
  getActiveTimeline,
  type MediaAsset,
  type ProjectDoc,
  type TimelineItem,
  type TrackKind,
} from "./types.ts";

export interface DraftResult {
  baseDoc: ProjectDoc;
  resultDoc: ProjectDoc;
  actions: AtomicAction[];
}

export function pickDefaultTrackForAsset(doc: ProjectDoc, kind: MediaAsset["kind"]): string {
  const tl = getActiveTimeline(doc);
  const desiredKind: TrackKind =
    kind === "audio" ? "audio" : kind === "subtitle" ? "caption" : "video";
  for (const id of tl.trackOrder) {
    const flags = tl.tracks[id];
    if (flags && flags.kind === desiredKind && !flags.locked) {
      return id;
    }
  }
  return tl.trackOrder[0] ?? "V1";
}

export function buildClipFromAsset(
  doc: ProjectDoc,
  asset: MediaAsset,
  options?: { trackId?: string; startFrame?: number }
): TimelineItem {
  const tl = getActiveTimeline(doc);
  const trackId = options?.trackId ?? pickDefaultTrackForAsset(doc, asset.kind);
  const durationSec = asset.durationSec && asset.durationSec > 0 ? asset.durationSec : 5;
  const durationInFrames = Math.max(1, Math.round(durationSec * tl.fps));

  let startFrame = options?.startFrame;
  if (typeof startFrame !== "number") {
    let trackEnd = 0;
    for (const item of tl.items) {
      if (item.trackId === trackId) {
        trackEnd = Math.max(trackEnd, item.startFrame + item.durationInFrames);
      }
    }
    startFrame = trackEnd;
  }

  return {
    id: `clip_${crypto.randomUUID().replace(/-/g, "")}`,
    kind: asset.kind === "audio" ? "audio" : asset.kind === "image" ? "image" : "video",
    trackId,
    startFrame: Math.max(0, Math.round(startFrame)),
    durationInFrames,
    srcInFrame: 0,
    playbackRate: 1,
    sourceAssetId: asset.id,
    text: null,
    transform: defaultClipTransform(),
    filters: defaultClipFilters(),
    volume: 1,
    fadeInFrames: 0,
    fadeOutFrames: 0,
    disabled: false,
    label: asset.name,
  };
}

export function buildTextClip(
  doc: ProjectDoc,
  text: string,
  startFrame: number,
  durationInFrames = 90
): TimelineItem {
  const tl = getActiveTimeline(doc);
  const trackId =
    tl.trackOrder.find((id) => tl.tracks[id]?.kind === "caption" && !tl.tracks[id]?.locked) ??
    tl.trackOrder.find((id) => tl.tracks[id]?.kind === "video" && !tl.tracks[id]?.locked) ??
    "V2";
  return {
    id: `clip_${crypto.randomUUID().replace(/-/g, "")}`,
    kind: "text",
    trackId,
    startFrame: Math.max(0, Math.round(startFrame)),
    durationInFrames: Math.max(1, Math.round(durationInFrames)),
    srcInFrame: 0,
    playbackRate: 1,
    sourceAssetId: null,
    text,
    transform: defaultClipTransform(),
    filters: defaultClipFilters(),
    volume: 1,
    fadeInFrames: 0,
    fadeOutFrames: 0,
    disabled: false,
    label: text.slice(0, 20) || "字幕文本",
    // 来源素材为空 = 人工添加（含导入的 SRT）：重新转写时保留
    captionSource: { assetId: "", text },
  };
}

/**
 * 隔离 Draft 沙箱（对齐 OpenChatCut `makeDraft`）：
 * UI 复合操作与 Phase 4 Agent/MCP 工具共用同一套命令录制，批准后可作为单步 batch 原子提交。
 */
export function makeDraft(baseDoc: ProjectDoc) {
  let current = baseDoc;
  const actions: AtomicAction[] = [];

  const dispatch = (action: AtomicAction) => {
    const { next } = applyAnyAction(current, action);
    if (next !== current) {
      current = next;
      actions.push(action);
    }
    return current;
  };

  return {
    get doc() {
      return current;
    },
    dispatch,
    addAssetToTimeline(asset: MediaAsset, options?: { trackId?: string; startFrame?: number }) {
      dispatch({ type: "asset.add", assets: [asset] });
      const clip = buildClipFromAsset(current, asset, options);
      dispatch({ type: "item.add", item: clip });
      return clip;
    },
    splitAt(itemId: string, splitFrame: number) {
      dispatch({ type: "item.split", itemId, splitFrame });
    },
    removeItems(itemIds: string[]) {
      dispatch({ type: "item.remove", itemIds });
    },
    commit(): DraftResult {
      return { baseDoc, resultDoc: current, actions: actions.slice() };
    },
  };
}
