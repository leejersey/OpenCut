/**
 * 音画同步（sync.ts）+ 预览 / 导出画面一致性：把同一个工程分别用真正的预览组件（系统 WebKit）和导出跑一遍，逐处比对画面，
 * 找出黑屏、错帧、字幕错位、缺图层。只能在 macOS 上运行。
 *
 *   npm run test:preview                      内置测试工程
 *   npm run test:preview -- --doc 工程.json   指定工程（只看前 --sec 秒，默认 40）
 *   --chromium                                用本机 Chrome 代替系统 WebKit（Windows 版界面用的是 Chromium 内核）
 *   --keep                                    保留全部截图
 */
import { spawn } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import { createInterface } from "node:readline";
import { flattenTimeline } from "../../apps/desktop/src/editor/compound.ts";
import { resolveTransitions } from "../../apps/desktop/src/editor/transitions.ts";
import { getActiveTimeline, getTimelineEndFrame, type ProjectDoc } from "../../apps/desktop/src/editor/types.ts";
import { checkSync } from "./sync.ts";
import { buildProject, FFMPEG, makeMedia, run, type Invoke } from "./fixture.ts";

const ROOT = new URL("../../", import.meta.url).pathname;
const WORK = join(ROOT, "target/preview-check");
const W = 320;
const H = 180;
/** 小块（20×20）平均色差超过它算不一样：密集字幕的抗锯齿差别可到 26，错一帧在 90 以上 */
const CELL_LIMIT = Number(process.env.PREVIEW_CELL_LIMIT ?? 40);
/** 播放中各图层各自追声音时钟，允许差几帧；只查这个范围内导出始终有画面、预览却黑掉的地方 */
const PLAY_SLACK = 10;

const argv = process.argv.slice(2);
const opt = (name: string) => (argv.includes(name) ? argv[argv.indexOf(name) + 1] : undefined);
const docPath = opt("--doc");
const maxSec = Number(opt("--sec") ?? 40);
const chromium = argv.includes("--chromium");

interface Shot {
  snap: string;
  mode: "seek" | "play";
  from: number;
  to: number;
  settled: boolean;
}

/**
 * macOS 播放 BT.709 视频时按 1.961 次方解码再转 sRGB，画面比原始数值略亮（播放成片同样如此）；
 * 图片、字幕、精绘层没有这一步。比较时每个像素取两种里较接近的
 */
const AS_PLAYED = Uint8Array.from({ length: 256 }, (_, v) => {
  const lin = (v / 255) ** 1.961;
  return Math.round(255 * (lin <= 0.0031308 ? lin * 12.92 : 1.055 * lin ** (1 / 2.4) - 0.055));
});

/** 两张图（a 预览、b 导出）按小块比较，返回差别最大的一块 */
function diff(a: Uint8Array, aStep: number, b: Uint8Array): number {
  const C = 20;
  let worst = 0;
  for (let cy = 0; cy < H; cy += C)
    for (let cx = 0; cx < W; cx += C) {
      let sum = 0;
      for (let y = cy; y < cy + C; y += 1)
        for (let x = cx; x < cx + C; x += 1) {
          const i = y * W + x;
          for (let c = 0; c < 3; c += 1) {
            const p = a[i * aStep + c];
            const q = b[i * 3 + c];
            sum += Math.min(Math.abs(p - q), Math.abs(p - AS_PLAYED[q]));
          }
        }
      worst = Math.max(worst, sum / (C * C * 3));
    }
  return worst;
}

/** 按小块取平均亮度 */
function cellLuma(a: Uint8Array, step: number): Float32Array {
  const C = 20;
  const out = new Float32Array((W / C) * (H / C));
  for (let y = 0; y < H; y += 1)
    for (let x = 0; x < W; x += 1) {
      const i = (y * W + x) * step;
      out[Math.floor(y / C) * (W / C) + Math.floor(x / C)] += (a[i] * 0.2126 + a[i + 1] * 0.7152 + a[i + 2] * 0.0722) / (C * C);
    }
  return out;
}

const luma = (a: Uint8Array, step: number) => {
  let s = 0;
  for (let i = 0; i < W * H; i += 1) s += a[i * step] * 0.2126 + a[i * step + 1] * 0.7152 + a[i * step + 2] * 0.0722;
  return s / (W * H);
};

function newer(src: string, out: string) {
  return !existsSync(out) || statSync(src).mtimeMs > statSync(out).mtimeMs;
}

const step = async <T>(label: string, work: Promise<T>): Promise<T> => {
  const t = Date.now();
  const r = await work;
  console.log(`  ${label} ${((Date.now() - t) / 1000).toFixed(1)}s`);
  return r;
};

/** 指定工程只看前 maxSec 秒：去掉后面的片段，跨过边界的截短 */
function trimDoc(doc: ProjectDoc): ProjectDoc {
  const tl = getActiveTimeline(doc);
  const end = Math.round(maxSec * tl.fps);
  const items = tl.items
    .filter((i) => i.startFrame < end)
    .map((i) => ({ ...i, durationInFrames: Math.min(i.durationInFrames, end - i.startFrame) }));
  const next = { ...tl, items, selectedId: null, selectedIds: [] };
  return { ...doc, timelines: doc.timelines.map((t) => (t.id === tl.id ? next : t)) };
}

async function main() {
  if (process.platform !== "darwin") {
    console.log("预览画面回归只支持 macOS，跳过");
    return;
  }
  const media = join(WORK, "media-2");
  const web = join(WORK, "web");
  const data = join(WORK, "data");
  const shots = join(WORK, "shots");
  const fails = join(WORK, "fails");
  for (const d of [data, shots, fails]) rmSync(d, { recursive: true, force: true });
  for (const d of [media, web, data, shots, fails]) mkdirSync(d, { recursive: true });

  const hostBin = join(WORK, "host");
  const hostSrc = join(ROOT, "tests/preview/host.swift");
  await Promise.all([
    step("素材", makeMedia(media)),
    step("页面", run(join(ROOT, "node_modules/.bin/esbuild"), [
      join(ROOT, "tests/preview/page.tsx"),
      ..."--bundle --format=iife --jsx=automatic --target=safari17 --log-level=error".split(" "),
      "--define:import.meta.url=location.href",
      "--external:*.woff2",
      `--outfile=${join(web, "page.js")}`,
    ])),
    step("后端", run("cargo", ["build", "-q", "-p", "opencut-desktop", "--example", "preview_server", "--offline"])),
    !chromium && newer(hostSrc, hostBin) ? step("截图窗口", run("swiftc", ["-O", hostSrc, "-o", hostBin])) : null,
  ]);
  writeFileSync(join(web, "page.html"), readFileSync(join(ROOT, "tests/preview/page.html")));
  mkdirSync(join(web, "engine"), { recursive: true });
  copyFileSync(join(ROOT, "apps/desktop/src/editor/engine/opencut_edit.wasm"), join(web, "engine/opencut_edit.wasm"));

  const server = spawn(join(ROOT, "target/debug/examples/preview_server"), [web, data], { stdio: ["ignore", "pipe", "inherit"] });
  try {
    const { port } = JSON.parse(await new Promise<string>((ok, bad) => {
      createInterface({ input: server.stdout }).once("line", ok);
      server.once("exit", (c) => bad(new Error(`测试后端退出 ${c}`)));
    })) as { port: number };
    const invoke: Invoke = async (cmd, args) => {
      const res = await fetch(`http://127.0.0.1:${port}/invoke/${cmd}`, { method: "POST", body: JSON.stringify(args) });
      if (!res.ok) throw new Error(`${cmd}: ${await res.text()}`);
      return res.json();
    };

    // 与下面的导出同时跑；预览对比开始前等它结束，不影响播放
    const syncing = docPath || opt("--at") || opt("--play") ? Promise.resolve([]) : step("音画同步", checkSync(media, data, invoke));
    syncing.catch(() => {});
    const doc = docPath ? trimDoc(JSON.parse(readFileSync(docPath, "utf8"))) : await step("搭工程", buildProject(media, invoke));
    const flat = flattenTimeline(doc, getActiveTimeline(doc));
    const end = getTimelineEndFrame(flat);

    // 每个片段的头、尾、中间，以及转场中间
    const marks = new Set<number>([0, 1, end - 1]);
    for (const i of flat.items) {
      if (i.disabled) continue;
      const last = i.startFrame + i.durationInFrames - 1;
      const picks = i.kind === "audio" ? [] : i.kind === "text" ? [i.startFrame, last] : [i.startFrame, i.startFrame + 1, (i.startFrame + last) >> 1, last];
      for (const f of picks) marks.add(f);
    }
    for (const t of resolveTransitions(flat)) for (const k of [0, 0.3, 0.7]) marks.add(Math.round(t.startFrame + (t.endFrame - t.startFrame) * k));
    let seeks = [...marks].filter((f) => f >= 0 && f < end).sort((a, b) => a - b);
    const cap = 150;
    if (seeks.length > cap) seeks = seeks.filter((_, k) => k % Math.ceil(seeks.length / cap) === 0);
    if (opt("--at")) seeks = opt("--at")!.split(",").map(Number);
    // 再跳着看几处并回到开头，模拟来回拖动播放头
    seeks.push(seeks[seeks.length >> 1], 0, seeks[(seeks.length * 3) >> 2], 5, 0);

    const editProxyMap: Record<string, string> = {};
    const passes: Array<{ name: string; proxies: Record<string, string> }> = [{ name: "原片", proxies: {} }];
    const used = new Set(flat.items.map((i) => i.sourceAssetId));
    await step("导出与代理", Promise.all([
      invoke<string>("test_export", { doc }).then(async (mp4) => {
        writeFileSync(join(data, "export.rgb"), await run(FFMPEG, [
          "-v", "error", "-i", mp4, "-vf", `scale=${W}:${H}:flags=area:in_color_matrix=bt709,format=rgb24`, "-f", "rawvideo", "pipe:1",
        ]));
      }),
      ...doc.assets
        .filter((a) => a.kind === "video" && used.has(a.id))
        .map(async (a) => {
          editProxyMap[a.id] = await invoke<string>("test_edit_proxy", { path: a.originalFilePath || a.src });
        }),
    ]));
    const syncProblems = await syncing;
    for (const p of syncProblems) console.log(`  ${p}`);
    passes.push({ name: "剪辑代理", proxies: editProxyMap });
    const exported = readFileSync(join(data, "export.rgb"));
    const frameBytes = W * H * 3;
    const exportFrames = exported.length / frameBytes;
    const exportAt = (f: number) => exported.subarray(f * frameBytes, (f + 1) * frameBytes);
    if (exportFrames !== end && end >= flat.fps) console.log(`  注意：导出 ${exportFrames} 帧，时间轴 ${end} 帧`);

    const cells = new Map<number, Float32Array>();
    const exportCells = (f: number) => {
      const hit = cells.get(f) ?? cellLuma(exportAt(f), 3);
      cells.set(f, hit);
      return hit;
    };

    const describe = (f: number) =>
      flat.items.filter((i) => i.kind !== "audio" && !i.disabled && f >= i.startFrame && f < i.startFrame + i.durationInFrames)
        .map((i) => `${(i.kind === "text" ? "字幕" : i.label || i.id).slice(0, 14)}+${f - i.startFrame}`).join(" / ") || "空白";

    // 两种素材来源同时跑，输出各自攒好再打印
    const check = async (pass: (typeof passes)[number]) => {
      const lines: string[] = [];
      const say = (t: string) => lines.push(t);
      const dir = join(shots, pass.name);
      mkdirSync(dir, { recursive: true });
      writeFileSync(join(web, `plan_${pass.name}.json`), JSON.stringify({ doc, editProxyMap: pass.proxies, seeks, plays: argv.includes("--no-play") ? [] : opt("--play") ? opt("--play")!.split(",").map((r) => r.split("-").map(Number)) : [[0, end - 2]], late: argv.includes("--late"), trace: argv.includes("--trace") }));
      const t0 = Date.now();
      const [bin, ...pre] = chromium ? [process.execPath, "--disable-warning=MODULE_TYPELESS_PACKAGE_JSON", join(ROOT, "tests/preview/host-chromium.ts")] : [hostBin];
      const host = spawn(bin, [...pre, `http://127.0.0.1:${port}/web/page.html?plan=${encodeURIComponent(`plan_${pass.name}.json`)}`, dir], { stdio: ["ignore", "pipe", "inherit"] });
      const guard = setTimeout(() => host.kill(), 180_000);
      const got: Shot[] = [];
      const errors: string[] = [];
      for await (const line of createInterface({ input: host.stdout })) {
        if (!line.startsWith("{")) continue;
        const e = JSON.parse(line) as Shot & { error?: string };
        if (e.error) errors.push(e.error);
        else if ("late" in e) say(`  ${line}`);
        else got.push(e);
      }
      clearTimeout(guard);

      const problems: Array<{ shot: Shot; why: string; score: number }> = [];
      const scores: number[] = [];
      for (const s of got) {
        const img = readFileSync(join(dir, `${s.snap}.rgba`));
        if (s.mode === "play") {
          const shown = cellLuma(img, 4);
          const floor = new Float32Array(shown.length).fill(255);
          for (let f = Math.max(0, s.from - PLAY_SLACK); f <= Math.min(exportFrames - 1, s.to + PLAY_SLACK); f += 1)
            exportCells(f).forEach((v, k) => (floor[k] = Math.min(floor[k], v)));
          const dark = shown.reduce((n, v, k) => n + (v < 8 && floor[k] > 24 ? 1 : 0), 0);
          if (dark > 0) problems.push({ shot: s, why: `闪黑：${dark}/${shown.length} 块画面是黑的`, score: 255 });
          continue;
        }
        const best = diff(img, 4, exportAt(s.from));
        scores.push(best);
        if (best <= CELL_LIMIT && s.settled) continue;
        let why = `局部色差 ${best.toFixed(0)}`;
        if (!s.settled) why = `画面 5 秒没有准备好，${why}`;
        else if (luma(img, 4) < 8 && luma(exportAt(s.from), 3) > 20) why = "黑屏";
        else {
          // 与附近的导出帧比，判断是不是错帧
          let near = { f: s.from, d: best };
          for (let f = Math.max(0, s.from - 45); f <= Math.min(exportFrames - 1, s.from + 45); f += 1) {
            const d = diff(img, 4, exportAt(f));
            if (d < near.d) near = { f, d };
          }
          if (near.d <= CELL_LIMIT) why = `错帧：显示的是第 ${near.f} 帧（差 ${near.f - s.from}）`;
        }
        problems.push({ shot: s, why, score: best });
      }
      const played = got.filter((s) => s.mode === "play").length;
      scores.sort((a, b) => a - b);
      say(
        `\n[${pass.name}] 停住 ${got.length - played} 处、播放中抽查 ${played} 处，${problems.length} 处不一致，${errors.length} 个错误（${((Date.now() - t0) / 1000).toFixed(0)}s，色差中位 ${scores[scores.length >> 1]?.toFixed(1)}）`
      );
      if (argv.includes("--trace")) writeFileSync(join(WORK, `trace_${pass.name}.json`), JSON.stringify({ got, dark: problems.map((p) => p.shot.snap) }));
      for (const e of new Set(errors)) say(`  错误 ${e.slice(0, 300)}`);
      for (const [k, p] of problems.entries()) {
        const at = p.shot.from === p.shot.to ? `${p.shot.from}` : `${p.shot.from}~${p.shot.to}`;
        if (k < 60) say(`  ${p.shot.mode === "seek" ? "停在" : "播到"} ${at} 帧 [${describe(p.shot.from)}] ${p.why}`);
        if (k < 40) {
          // 左：预览，右：导出
          const pair = Buffer.alloc(W * 2 * H * 3);
          const img = readFileSync(join(dir, `${p.shot.snap}.rgba`));
          const ex = exportAt(Math.min(exportFrames - 1, p.shot.from));
          for (let y = 0; y < H; y += 1)
            for (let x = 0; x < W; x += 1)
              for (let c = 0; c < 3; c += 1) {
                pair[(y * W * 2 + x) * 3 + c] = img[(y * W + x) * 4 + c];
                pair[(y * W * 2 + W + x) * 3 + c] = ex[(y * W + x) * 3 + c];
              }
          await run(FFMPEG, ["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", `${W * 2}x${H}`, "-i", "pipe:0", join(fails, `${pass.name}_${p.shot.snap}_f${p.shot.from}.png`)], (w) => w(pair));
        }
      }
      let bad = problems.length + errors.length;
      if (got.filter((s) => s.mode === "seek").length < seeks.length) {
        say("  错误 测试页面提前退出");
        bad += 1;
      }
      console.log(lines.join("\n"));
      return bad;
    };
    const bad = (await Promise.all(passes.map(check))).reduce((x, y) => x + y, syncProblems.length);
    if (!argv.includes("--keep")) rmSync(shots, { recursive: true, force: true });
    if (bad) {
      console.log(`\n有 ${bad} 处问题，左预览右导出的对比图在 ${fails}`);
      process.exitCode = 1;
    } else console.log(`\n${docPath ? "" : "音画同步，"}预览与导出一致${docPath ? `（${basename(docPath)}）` : ""}`);
  } finally {
    server.kill();
  }
}

await main();
