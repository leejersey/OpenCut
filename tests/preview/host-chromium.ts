/**
 * 预览回归测试的 Chromium 截图窗口：Windows 版界面跑在 WebView2（Chromium）里，用本机 Chrome 检查同一套预览。
 * 与 host.swift 用法、输出一致：node host-chromium.ts <网址> <输出目录>。用独立的临时配置无界面运行，不碰用户的 Chrome。
 */
import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { inflateSync } from "node:zlib";

const [url, out] = process.argv.slice(2);
const CHROME = [
  process.env.CHROME_BIN,
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  "C:/Program Files/Google/Chrome/Application/chrome.exe",
  "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
].find((p) => p && existsSync(p));
if (!CHROME) throw new Error("没有找到 Chrome，可用环境变量 CHROME_BIN 指定");

/** 8 位、不隔行的 RGB(A) PNG → RGBA */
function decodePng(png: Buffer): Buffer {
  const width = png.readUInt32BE(16);
  const height = png.readUInt32BE(20);
  const bpp = png[25] === 6 ? 4 : 3;
  const parts: Buffer[] = [];
  for (let at = 8; at < png.length; ) {
    const len = png.readUInt32BE(at);
    if (png.toString("latin1", at + 4, at + 8) === "IDAT") parts.push(png.subarray(at + 8, at + 8 + len));
    at += len + 12;
  }
  const raw = inflateSync(Buffer.concat(parts));
  const stride = width * bpp;
  const px = Buffer.alloc(stride * height);
  const rgba = Buffer.alloc(width * height * 4, 255);
  for (let y = 0; y < height; y += 1) {
    const filter = raw[y * (stride + 1)];
    for (let x = 0; x < stride; x += 1) {
      const i = y * stride + x;
      const a = x >= bpp ? px[i - bpp] : 0;
      const b = y ? px[i - stride] : 0;
      const c = x >= bpp && y ? px[i - stride - bpp] : 0;
      const [pa, pb, pc] = [Math.abs(b - c), Math.abs(a - c), Math.abs(a + b - 2 * c)];
      const paeth = pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
      px[i] = raw[y * (stride + 1) + 1 + x] + [0, a, b, (a + b) >> 1, paeth][filter];
    }
    for (let x = 0; x < width; x += 1) px.copy(rgba, (y * width + x) * 4, y * stride + x * bpp, y * stride + x * bpp + 3);
  }
  return rgba;
}

const profile = mkdtempSync(join(tmpdir(), "oc-chromium-"));
const chrome = spawn(CHROME, [
  "--headless=new", "--remote-debugging-port=0", `--user-data-dir=${profile}`, "--window-size=960,540", "--hide-scrollbars",
  "--no-first-run", "--no-default-browser-check", "--mute-audio", "--autoplay-policy=no-user-gesture-required", "--force-color-profile=srgb",
  ...(process.env.CHROME_ARGS?.split(" ") ?? []), "about:blank",
], { stdio: "ignore" });
const quit = async (code: number) => {
  const gone = new Promise((ok) => chrome.once("exit", ok));
  chrome.kill();
  await Promise.race([gone, new Promise((ok) => setTimeout(ok, 3000))]);
  try {
    rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  } catch {
    // 系统临时目录，留着也会被清理
  }
  process.exit(code);
};
process.on("SIGTERM", () => void quit(1));

const portFile = join(profile, "DevToolsActivePort");
for (let k = 0; k < 150 && !(existsSync(portFile) && readFileSync(portFile, "utf8").includes("\n")); k += 1) await new Promise((r) => setTimeout(r, 100));
const port = readFileSync(portFile, "utf8").split("\n")[0];
const pages = (await (await fetch(`http://127.0.0.1:${port}/json`)).json()) as Array<{ type: string; webSocketDebuggerUrl: string }>;
const ws = new WebSocket(pages.find((p) => p.type === "page")!.webSocketDebuggerUrl);
await new Promise((ok, bad) => ((ws.onopen = ok), (ws.onerror = bad)));

let seq = 0;
const waiting = new Map<number, { ok: (v: any) => void; bad: (e: Error) => void }>();
const send = (method: string, params: object = {}): Promise<any> =>
  new Promise((ok, bad) => {
    waiting.set((seq += 1), { ok, bad });
    ws.send(JSON.stringify({ id: seq, method, params }));
  });

async function handle({ id, msg }: { id: number; msg: { kind: string; name?: string; text?: string } }) {
  if (msg.kind === "log") console.log(msg.text);
  if (msg.kind === "snap") {
    const clip = { x: 0, y: 0, width: 960, height: 540, scale: 1 / 3 };
    const shot = await send("Page.captureScreenshot", { format: "png", clip });
    writeFileSync(join(out, `${msg.name}.rgba`), decodePng(Buffer.from(shot.data, "base64")));
  }
  await send("Runtime.evaluate", { expression: `__hostReply(${id})` });
  if (msg.kind === "done") await quit(0);
}

ws.onmessage = (e) => {
  const m = JSON.parse(String(e.data));
  if (m.id) {
    const w = waiting.get(m.id);
    waiting.delete(m.id);
    if (m.error) w?.bad(new Error(m.error.message));
    else w?.ok(m.result);
  } else if (m.method === "Runtime.bindingCalled") {
    handle(JSON.parse(m.params.payload)).catch(async (err) => {
      console.log(JSON.stringify({ error: String(err) }));
      await quit(1);
    });
  }
};
await send("Runtime.enable");
await send("Page.enable");
await send("Emulation.setDeviceMetricsOverride", { width: 960, height: 540, deviceScaleFactor: 1, mobile: false });
await send("Runtime.addBinding", { name: "__hostSend" });
await send("Page.addScriptToEvaluateOnNewDocument", {
  source: `{
    let n = 0;
    const wait = new Map();
    window.__hostReply = (id) => { wait.get(id)?.(true); wait.delete(id); };
    window.webkit = { messageHandlers: { host: { postMessage: (msg) => new Promise((ok) => { wait.set(++n, ok); __hostSend(JSON.stringify({ id: n, msg })); }) } } };
  }`,
});
await send("Page.navigate", { url });
