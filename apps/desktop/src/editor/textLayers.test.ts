import assert from "node:assert/strict";
import test from "node:test";
import { createLocalProjectDoc, getActiveTimeline, type TimelineItem } from "./types.ts";
import { TextLayerCache, textLayerRequest, upcomingTextItems, type RenderedText, type TextLayerRequest } from "./textLayers.ts";

const text = (id: string, startFrame: number, over: Partial<TimelineItem> = {}) =>
  ({ id, kind: "text", trackId: "C1", startFrame, durationInFrames: 30, text: id, ...over }) as TimelineItem;
const pic: RenderedText = { dataUrl: "x", left: 0, top: 0, width: 1, height: 1 };
const req = (key: string): TextLayerRequest => ({ key, text: key, style: null, width: 2, height: 2 });
const settle = () => new Promise((r) => setTimeout(r, 0));

test("captions use the timeline style, other text layers the default one", () => {
  const tl = { ...getActiveTimeline(createLocalProjectDoc("t")), width: 2160, height: 3840 };
  const c = textLayerRequest(text("a", 0), tl)!;
  assert.equal(c.style?.preset, "boxed");
  assert.deepEqual([c.width, c.height], [1080, 1920]);
  assert.equal(textLayerRequest(text("a", 0, { trackId: "V2" }), tl)!.style, null);
  assert.equal(textLayerRequest(text("a", 0, { text: "  " }), tl), null);
});

test("upcoming text covers what is on screen and what starts soon", () => {
  const items = [text("later", 200), text("next", 60), text("now", 10), text("past", 0, { durationInFrames: 5 })];
  assert.deepEqual(upcomingTextItems(items, 20, 90).map((i) => i.id), ["now", "next"]);
});

test("cache renders each text once, drops stale queued work and remembers failures", async () => {
  const calls: string[] = [];
  let release: (() => void) | null = null;
  const cache = new TextLayerCache(
    (r) => {
      calls.push(r.key);
      if (r.key === "bad") return Promise.reject(new Error("x"));
      return new Promise((ok) => (release = () => ok(pic)));
    },
    () => {},
    2
  );
  cache.want([req("a"), req("b")]);
  cache.want([req("bad")]); // b 还没开始画就不需要了
  release!();
  await settle();
  assert.deepEqual(calls, ["a", "bad"]);
  assert.equal(cache.get("a"), pic);
  assert.equal(cache.get("bad"), "failed");
  cache.want([req("a"), req("c")]); // a 刚用过，超出容量时先丢 bad
  release!();
  await settle();
  assert.deepEqual(calls, ["a", "bad", "c"]);
  assert.equal(cache.get("bad"), undefined);
  assert.equal(cache.get("a"), pic);
});
