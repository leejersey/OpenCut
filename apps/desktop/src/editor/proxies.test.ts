import assert from "node:assert/strict";
import test from "node:test";
import { editProxyMap, pendingProxyCount, proxyBadge, type ProxyStatus } from "./proxies.ts";
import type { MediaAsset } from "./types.ts";

const asset = (id: string, path: string): MediaAsset => ({ id, kind: "video", name: id, src: path, originalFilePath: path });

test("edit proxy map only includes ready proxies and respects the toggle", () => {
  const assets = [asset("a", "/m/a.mov"), asset("b", "/m/b.mov"), asset("c", "/m/c.mp4")];
  const statuses: Record<string, ProxyStatus> = {
    "/m/a.mov": { state: "ready", proxyPath: "/p/a.mp4" },
    "/m/b.mov": { state: "building", progress: 0.4 },
    "/m/c.mp4": { state: "notNeeded" },
  };
  assert.deepEqual(editProxyMap(assets, statuses, true), { a: "/p/a.mp4" });
  assert.deepEqual(editProxyMap(assets, statuses, false), {});
  assert.equal(pendingProxyCount(statuses), 1);
  assert.equal(proxyBadge(statuses["/m/b.mov"]), "代理 40%");
  assert.equal(proxyBadge(statuses["/m/c.mp4"]), null);
  assert.equal(proxyBadge(statuses["/m/a.mov"]), "代理");
});
