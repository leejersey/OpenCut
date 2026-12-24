import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import test from "node:test";
import { targetsWindows, toWindowsText } from "../../platformText.ts";

test("Windows 版把按键符号换成键名", () => {
  assert.equal(toWindowsText("撤销 (⌘Z) / 重做 (⇧⌘Z)"), "撤销 (Ctrl+Z) / 重做 (Ctrl+Shift+Z)");
  assert.equal(toWindowsText("⌘+ / ⌘- / ⌘滚轮"), "Ctrl++ / Ctrl+- / Ctrl+滚轮");
  assert.equal(toWindowsText("⇧ 连选 · ⌘ 多选 · ⌫ 删除 · ⇧← · ⌥ 拖动"), "Shift 连选 · Ctrl 多选 · Backspace 删除 · Shift+← · Alt 拖动");
  assert.equal(toWindowsText("在 Finder 中显示，已保存在钥匙串"), "在 资源管理器 中显示，已保存在Windows 凭据管理器");
});

test("界面里没有漏掉的 Mac 专用符号", () => {
  const dir = new URL("../", import.meta.url);
  for (const f of readdirSync(dir, { recursive: true }) as string[]) {
    if (!/\.tsx?$/.test(f) || f.includes(".test.")) continue;
    const text = toWindowsText(readFileSync(new URL(f.replaceAll("\\", "/"), dir), "utf8"));
    assert.ok(!/[⌘⇧⌥⌫]/.test(text), f);
  }
});

test("按打包目标决定是否替换", () => {
  assert.equal(targetsWindows({ TAURI_ENV_PLATFORM: "windows" }, "darwin"), true);
  assert.equal(targetsWindows({ TAURI_ENV_PLATFORM: "darwin" }, "darwin"), false);
  assert.equal(targetsWindows({}, "win32"), true);
  assert.equal(targetsWindows({}, "darwin"), false);
});
