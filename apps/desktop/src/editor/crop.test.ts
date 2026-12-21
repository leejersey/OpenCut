import assert from "node:assert/strict";
import test from "node:test";
import { cropBox, cropClipPath } from "./crop.ts";
import { defaultClipTransform } from "./types.ts";

test("crop insets are relative to the picture inside the letterboxed canvas", () => {
  const t = { ...defaultClipTransform(), cropLeft: 0.4, cropBottom: 0.25 };
  assert.equal(cropClipPath(defaultClipTransform(), 1920, 1080, 1920, 1080), null, "不裁剪不加 clip-path");
  assert.equal(cropClipPath(t, 1920, 1080, 1920, 1080), "inset(0.000% 0.000% 25.000% 40.000%)");
  // 16:9 素材放进 9:16 竖屏画布：素材只占中间一条，裁掉素材顶部 50% 的上边界在画布中间偏上
  const v = cropClipPath({ ...defaultClipTransform(), cropTop: 0.4 }, 1920, 1080, 1080, 1920);
  const contentH = (1080 / 1920) / (1920 / 1080);
  const top = ((1 - contentH) / 2 + 0.4 * contentH) * 100;
  assert.ok(v?.startsWith(`inset(${top.toFixed(3)}%`), v ?? "");
  assert.deepEqual(cropBox({ ...defaultClipTransform(), cropRight: 0.9 }), [0, 0, 0.51, 1], "单边最多裁 49%");
});
