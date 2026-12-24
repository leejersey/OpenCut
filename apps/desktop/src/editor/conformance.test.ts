/**
 * 手动剪辑（前端 reducer）与 AI 剪辑（Rust MCP 工具）一致性：同一工程、同一操作，两边结果必须相同。
 *
 * 本文件用前端规则跑每个用例，把规范化结果写进 tests/conformance/golden.json
 * （UPDATE_GOLDEN=1 时重写；否则校验前端行为没有意外变化）。
 * Rust 侧 `crates/mcp-server/tests/conformance.rs` 用同一份输入调用 MCP 工具并与这里的结果逐项比较。
 */
import assert from "node:assert/strict";
import { readFileSync, writeFileSync, existsSync } from "node:fs";
import test from "node:test";
import { projectReduce, type AtomicAction } from "./reducer.ts";
import { createLocalProjectDoc, getActiveTimeline, type ProjectDoc, type Timeline, type TimelineItem } from "./types.ts";

const GOLDEN = new URL("../../../../tests/conformance/golden.json", import.meta.url);

function clip(id: string, track: string, start: number, dur: number, src = 0, extra: Partial<TimelineItem> = {}): TimelineItem {
  return {
    id,
    kind: track.startsWith("A") ? "audio" : "video",
    trackId: track,
    startFrame: start,
    durationInFrames: dur,
    srcInFrame: src,
    playbackRate: 1,
    sourceAssetId: "talk",
    text: null,
    transform: { x: 0, y: 0, scaleX: 1, scaleY: 1, rotation: 0, opacity: 1 },
    filters: { brightness: 1, contrast: 1, saturation: 1, blur: 0 },
    volume: 1,
    fadeInFrames: 0,
    fadeOutFrames: 0,
    disabled: false,
    label: id,
    linkGroup: null,
    audioDetached: false,
    preservePitch: true,
    ...extra,
  } as unknown as TimelineItem;
}

function baseDoc(items: TimelineItem[], tweak?: (tl: Timeline) => void): ProjectDoc {
  const doc = createLocalProjectDoc("一致性");
  doc.assets = [{ id: "talk", kind: "video", name: "talk.mp4", src: "/talk.mp4", durationSec: 600, fps: 30, width: 1920, height: 1080 }];
  const tl = getActiveTimeline(doc);
  tl.items = items;
  tl.fps = 30;
  tweak?.(tl);
  return doc;
}

/** 主轨三段 a b c，V2 上压在 c 上的 B-Roll，A2 背景音乐 */
function talkDoc(tweak?: (tl: Timeline) => void): ProjectDoc {
  return baseDoc(
    [
      clip("a", "V1", 0, 90, 0),
      clip("b", "V1", 90, 90, 300),
      clip("c", "V1", 180, 90, 600),
      clip("broll", "V2", 200, 40, 0, { sourceAssetId: "talk" }),
      clip("bgm", "A2", 0, 270, 0),
    ],
    tweak
  );
}

/** b 的原声已分离到 A1 并关联 */
function linkedDoc(): ProjectDoc {
  return baseDoc([
    clip("a", "V1", 0, 90, 0),
    clip("b", "V1", 90, 90, 300, { audioDetached: true, linkGroup: "g1" }),
    clip("b_audio", "A1", 90, 90, 300, { linkGroup: "g1" }),
    clip("c", "V1", 180, 90, 600),
  ]);
}

interface Case {
  name: string;
  doc: ProjectDoc;
  /** 前端操作 */
  action: AtomicAction;
  /** 对应的 MCP 工具调用 */
  tool: { name: string; args: Record<string, unknown> };
}

const CASES: Case[] = [
  {
    name: "分割普通片段",
    doc: talkDoc(),
    action: { type: "item.split", itemId: "b", splitFrame: 120 },
    tool: { name: "split_clip", args: { itemId: "b", splitFrame: 120 } },
  },
  {
    name: "分割带分离原声的片段（关联音频一起切）",
    doc: linkedDoc(),
    action: { type: "item.split", itemId: "b", splitFrame: 120 },
    tool: { name: "split_clip", args: { itemId: "b", splitFrame: 120 } },
  },
  {
    name: "分割锁定轨道上的片段（拒绝）",
    doc: talkDoc((tl) => {
      tl.tracks.V1 = { ...tl.tracks.V1, locked: true };
    }),
    action: { type: "item.split", itemId: "b", splitFrame: 120 },
    tool: { name: "split_clip", args: { itemId: "b", splitFrame: 120 } },
  },
  {
    name: "删除主轨中间片段（磁吸：后面内容前移补位）",
    doc: talkDoc(),
    action: { type: "item.remove", itemIds: ["b"] },
    tool: { name: "remove_clip", args: { itemId: "b" } },
  },
  {
    name: "删除主轨片段（关闭磁吸：保留空隙）",
    doc: talkDoc((tl) => {
      tl.magnetic = false;
    }),
    action: { type: "item.remove", itemIds: ["b"] },
    tool: { name: "remove_clip", args: { itemId: "b" } },
  },
  {
    name: "删除带分离原声的片段（关联音频一起删）",
    doc: linkedDoc(),
    action: { type: "item.remove", itemIds: ["b"] },
    tool: { name: "remove_clip", args: { itemId: "b" } },
  },
  {
    name: "删除 B-Roll（非主轨，不影响主轨）",
    doc: talkDoc(),
    action: { type: "item.remove", itemIds: ["broll"] },
    tool: { name: "remove_clip", args: { itemId: "broll" } },
  },
  {
    name: "波纹删除主轨中间片段",
    doc: talkDoc(),
    action: { type: "item.rippleDelete", itemIds: ["b"] },
    tool: { name: "ripple_delete_clip", args: { itemId: "b" } },
  },
  {
    name: "波纹删除带分离原声的片段",
    doc: linkedDoc(),
    action: { type: "item.rippleDelete", itemIds: ["b"] },
    tool: { name: "ripple_delete_clip", args: { itemId: "b" } },
  },
  {
    name: "套用子弹时间曲线（时长变化，后面内容顺延）",
    doc: talkDoc(),
    action: { type: "item.setSpeedCurve", itemId: "b", curve: "bullet" },
    tool: { name: "set_speed", args: { itemId: "b", curve: "bullet" } },
  },
  {
    name: "删除主轨第一个片段",
    doc: talkDoc(),
    action: { type: "item.remove", itemIds: ["a"] },
    tool: { name: "remove_clip", args: { itemId: "a" } },
  },
  {
    name: "波纹删除非主轨片段（只影响本轨）",
    doc: baseDoc([
      clip("a", "V1", 0, 300, 0),
      clip("b1", "V2", 30, 40, 0),
      clip("b2", "V2", 100, 40, 100),
      clip("b3", "V2", 200, 40, 200),
    ]),
    action: { type: "item.rippleDelete", itemIds: ["b2"] },
    tool: { name: "ripple_delete_clip", args: { itemId: "b2" } },
  },
  {
    name: "解包复合片段",
    doc: (() => {
      const d = talkDoc();
      return projectReduce(d, { type: "item.packCompound", itemIds: ["a", "b"], compoundId: "C", subTimelineId: "sub" });
    })(),
    action: { type: "item.unpackCompound", itemId: "C", idSuffix: "u" },
    tool: { name: "unpack_compound", args: { itemId: "C" } },
  },
  {
    name: "分离音频",
    doc: talkDoc(),
    action: { type: "item.detachAudio", itemIds: ["b"] },
    tool: { name: "detach_audio", args: { itemIds: ["b"] } },
  },
  {
    name: "J 剪辑（下一段声音先进 15 帧）",
    doc: talkDoc(),
    action: { type: "item.jlCut", itemId: "b", mode: "J", frames: 15 },
    tool: { name: "jl_cut", args: { itemId: "b", mode: "J", seconds: 0.5 } },
  },
  {
    name: "L 剪辑（上一段声音延续 15 帧）",
    doc: talkDoc(),
    action: { type: "item.jlCut", itemId: "c", mode: "L", frames: 15 },
    tool: { name: "jl_cut", args: { itemId: "c", mode: "L", seconds: 0.5 } },
  },
  {
    name: "打包两个主轨片段为复合片段",
    doc: talkDoc(),
    action: { type: "item.packCompound", itemIds: ["a", "b"], compoundId: "C", subTimelineId: "sub" },
    tool: { name: "pack_compound", args: { itemIds: ["a", "b"] } },
  },
  {
    name: "添加片段压住 B-Roll（放到上方新轨道，原内容不动）",
    doc: talkDoc(),
    action: { type: "item.add", item: clip("new", "V2", 210, 60, 0) },
    tool: { name: "add_clip", args: { kind: "video", sourceAssetId: "talk", trackId: "V2", startFrame: 210, durationInFrames: 60 } },
  },
  {
    name: "挪动 B-Roll 压住同轨片段（换轨道）",
    doc: (() => {
      const doc = talkDoc();
      getActiveTimeline(doc).items.push(clip("broll2", "V2", 20, 40, 0));
      return doc;
    })(),
    action: { type: "item.move", itemId: "broll", startFrame: 30 },
    tool: { name: "update_clip", args: { itemId: "broll", startFrame: 30 } },
  },
];

const r3 = (v: number) => Math.round(v * 1000) / 1000;

/** 规范化：去掉 ID / 选择状态，按轨道与位置排序；关联组换成出现顺序编号 */
export function normalize(doc: ProjectDoc) {
  const tl = getActiveTimeline(doc);
  const items = [...tl.items].sort(
    (x, y) => x.trackId.localeCompare(y.trackId) || x.startFrame - y.startFrame || x.kind.localeCompare(y.kind) || x.srcInFrame - y.srcInFrame
  );
  const groups = new Map<string, number>();
  const sub = (id: string | undefined | null) => doc.timelines.find((t) => t.id === id);
  return {
    items: items.map((i) => {
      let group: number | null = null;
      if (i.linkGroup) {
        if (!groups.has(i.linkGroup)) groups.set(i.linkGroup, groups.size);
        group = groups.get(i.linkGroup) ?? null;
      }
      const compound = i.kind === "sequence" ? sub(i.sourceAssetId) : undefined;
      return {
        track: i.trackId,
        kind: i.kind,
        start: i.startFrame,
        dur: i.durationInFrames,
        src: i.srcInFrame,
        rate: r3(i.playbackRate),
        asset: i.kind === "sequence" ? null : (i.sourceAssetId ?? null),
        group,
        detached: Boolean(i.audioDetached),
        fadeIn: i.fadeInFrames,
        fadeOut: i.fadeOutFrames,
        keys: (i.transform.keyframes ?? [])
          .map((k) => [k.prop, k.frame, r3(k.value)] as [string, number, number])
          .sort((p, q) => p[0].localeCompare(q[0]) || p[1] - q[1]),
        inner: compound ? normalize({ ...doc, activeTimelineId: compound.id }).items : null,
      };
    }),
    markers: tl.markers.map((m) => m.fromFrame).sort((p, q) => p - q),
  };
}

test("manual-edit results match the conformance golden file", () => {
  const out = CASES.map((c) => {
    const after = projectReduce(structuredClone(c.doc), c.action);
    return { name: c.name, doc: c.doc, tool: c.tool, expected: normalize(after) };
  });
  const text = `${JSON.stringify(out, null, 1)}\n`;
  if (process.env.UPDATE_GOLDEN === "1" || !existsSync(GOLDEN)) {
    writeFileSync(GOLDEN, text);
    return;
  }
  const prev = JSON.parse(readFileSync(GOLDEN, "utf8")) as typeof out;
  for (const c of out) {
    const old = prev.find((p) => p.name === c.name);
    assert.ok(old, `golden 缺少用例「${c.name}」，用 UPDATE_GOLDEN=1 重新生成`);
    assert.deepEqual(c.expected, old.expected, `前端规则对「${c.name}」的结果变了；确认是预期改动后用 UPDATE_GOLDEN=1 更新（Rust 侧也要同步）`);
  }
});
