import assert from "node:assert/strict";
import test from "node:test";
import { BUILTIN_PRESETS, describeSettings, exportDims, loadUserPresets, outputExtension, saveUserPresets } from "./exportPresets.ts";

const preset = (id: string) => BUILTIN_PRESETS.find((p) => p.id === id)!.settings;

test("dimensions follow the timeline aspect via the long side", () => {
  assert.deepEqual(exportDims(preset("hd"), 1920, 1080), { width: 1920, height: 1080 });
  assert.deepEqual(exportDims(preset("fast"), 1080, 1920), { width: 720, height: 1280 }, "竖屏工程导出竖屏");
  assert.deepEqual(exportDims(preset("4k"), 1080, 1080), { width: 3840, height: 3840 });
  assert.equal(exportDims(preset("source"), 1920, 1080), null);
  assert.deepEqual(exportDims({ ...preset("hd"), longSide: 1280 }, 1000, 750), { width: 1280, height: 960 }, "宽高取偶数");
});

test("extensions, descriptions and user presets", () => {
  assert.equal(outputExtension(preset("hd")), "mp4");
  assert.equal(outputExtension(preset("audio-wav")), "wav");
  assert.match(describeSettings(preset("hd"), 1920, 1080, 30), /1920×1080 · 30fps · 7\.5Mbps（自动）/);
  assert.match(describeSettings(preset("4k"), 1920, 1080, 30), /放大/);
  assert.match(describeSettings(preset("audio-m4a"), 1920, 1080, 30), /只导出声音/);
  const mem = new Map<string, string>();
  const storage = { getItem: (k: string) => mem.get(k) ?? null, setItem: (k: string, v: string) => void mem.set(k, v) };
  saveUserPresets([{ id: "u1", name: "抖音 60 帧", settings: { ...preset("hd"), fps: 60 } }], storage);
  const loaded = loadUserPresets(storage);
  assert.equal(loaded[0].name, "抖音 60 帧");
  assert.equal(loaded[0].settings.fps, 60);
  assert.deepEqual(loadUserPresets({ getItem: () => "{bad json" }), []);
});
