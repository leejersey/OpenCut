/**
 * 音画同步：素材每秒一声「滴」、每帧画面带编号。导出一条剪过的时间轴，逐声核对响起的时刻、
 * 逐帧核对显示的是源素材哪一帧，两者都与时间轴应有的位置比，不互相参照。
 */
import { join } from "node:path";
import { buildClipFromAsset } from "../../apps/desktop/src/editor/commands.ts";
import { projectReduce, type AtomicAction } from "../../apps/desktop/src/editor/reducer.ts";
import { srcOffset } from "../../apps/desktop/src/editor/speedCurve.ts";
import { createLocalProjectDoc, getActiveTimeline, getTimelineEndFrame, type MediaAsset, type TimelineItem } from "../../apps/desktop/src/editor/types.ts";
import { BEEP_SEC, FFMPEG, frameTimes, run, type Invoke } from "./fixture.ts";

const FPS = 30;
const RATE = 48_000;
const W = 320;
const H = 180;
/** 声音允许的误差：正常速度 10 毫秒；变速要重叠拼接波形，放宽到 35 毫秒 */
const TOLERANCE = { plain: 0.01, stretched: 0.035 };

interface Piece {
  file: string;
  src: number;
  dur: number;
  patch?: Partial<TimelineItem>;
  curve?: string;
  reverse?: boolean;
}

const PIECES: Piece[] = [
  { file: "talk.mp4", src: 15, dur: 100 },
  { file: "screen.mkv", src: 95, dur: 95 },
  { file: "vfr.mp4", src: 20, dur: 80 },
  // 从静止段中间切入，直到画面重新动起来
  { file: "vfr.mp4", src: 100, dur: 130 },
  { file: "phone.mp4", src: 40, dur: 100 },
  { file: "talk.mp4", src: 200, dur: 70, patch: { playbackRate: 2 } },
  { file: "screen.mkv", src: 250, dur: 100, patch: { playbackRate: 0.5 } },
  { file: "talk.mp4", src: 100, dur: 90, curve: "montage" },
  { file: "vfr.mp4", src: 80, dur: 90, reverse: true },
  // 连着剪很多刀，误差会累加
  ...Array.from({ length: 24 }, (_, k): Piece => ({ file: k % 2 ? "vfr.mp4" : "talk.mp4", src: 160 + k * 11, dur: 23 + (k % 5) })),
  { file: "talk.mp4", src: 300, dur: 120 },
];

/** 从 320×180 的画面里读出 6 位编号（帧号除以 64 的余数） */
function readCode(frame: Uint8Array, aspect: number): number {
  const w = Math.min(W, H * aspect);
  let n = 0;
  for (let col = 0; col < 6; col += 1) {
    const x = Math.round((W - w) / 2 + w * (0.2 + 0.1 * (col + 0.5)));
    const y = Math.round(H * 0.6);
    if (frame[(y * W + x) * 3] > 128) n |= 1 << col;
  }
  return n;
}

/** 每声「滴」响起的时刻（秒） */
function beepStarts(pcm: Float32Array): number[] {
  const win = RATE / 1000;
  const out: number[] = [];
  let quiet = 100;
  for (let ms = 0; (ms + 1) * win <= pcm.length; ms += 1) {
    let peak = 0;
    for (let i = ms * win; i < (ms + 1) * win; i += 1) peak = Math.max(peak, Math.abs(pcm[i]));
    if (peak > 0.05) {
      if (quiet >= 30) out.push(ms / 1000);
      quiet = 0;
    } else quiet += 1;
  }
  return out;
}

export async function checkSync(media: string, data: string, invoke: Invoke): Promise<string[]> {
  let doc = createLocalProjectDoc("音画同步");
  const act = (a: AtomicAction) => {
    const next = projectReduce(doc, a);
    if (next === doc) throw new Error(`操作没有生效：${JSON.stringify(a).slice(0, 200)}`);
    doc = next;
  };
  const asset: Record<string, MediaAsset> = {};
  const times: Record<string, number[]> = {};
  await Promise.all(
    [...new Set(PIECES.map((p) => p.file))].map(async (f) => {
      [asset[f], times[f]] = await Promise.all([invoke<MediaAsset>("test_import", { path: join(media, f) }), frameTimes(join(media, f))]);
    })
  );
  act({ type: "asset.add", assets: Object.values(asset) });
  let at = 0;
  const placed: Array<{ p: Piece; item: TimelineItem }> = [];
  for (const [k, p] of PIECES.entries()) {
    const id = `片段${k}`;
    const base = buildClipFromAsset(doc, asset[p.file], { trackId: "V1", startFrame: at });
    act({ type: "item.add", item: { ...base, id, label: id, srcInFrame: p.src, durationInFrames: p.dur, ...p.patch } });
    if (p.curve) act({ type: "item.setSpeedCurve", itemId: id, curve: p.curve });
    // 期望位置按倒放前的源位置算
    placed.push({ p, item: getActiveTimeline(doc).items.find((i) => i.id === id)! });
    if (p.reverse) {
      const path = await invoke<string>("test_reverse", { path: asset[p.file].src, startSec: p.src / FPS, durationSec: p.dur / FPS });
      const probed = await invoke<MediaAsset>("test_import", { path });
      act({ type: "item.reverse", itemId: id, reversedAsset: { ...probed, id: `rev${k}` } });
    }
    // 套变速曲线会改变片段长度
    at += placed.at(-1)!.item.durationInFrames;
  }
  const end = getTimelineEndFrame(getActiveTimeline(doc));
  if (end !== at) throw new Error(`时间轴 ${end} 帧，应为 ${at} 帧`);

  const mp4 = await invoke<string>("test_export", { doc, name: "sync.mp4" });
  const [video, audio] = await Promise.all([
    run(FFMPEG, ["-v", "error", "-i", mp4, "-vf", `scale=${W}:${H}:flags=area,format=rgb24`, "-f", "rawvideo", "pipe:1"]),
    run(FFMPEG, ["-v", "error", "-i", mp4, "-vn", "-ac", "1", "-ar", `${RATE}`, "-f", "f32le", "pipe:1"]),
  ]);
  const problems: string[] = [];
  const frames = video.length / (W * H * 3);
  if (frames !== end) problems.push(`导出 ${frames} 帧，应为 ${end} 帧`);
  const beeps = beepStarts(new Float32Array(audio.buffer.slice(audio.byteOffset, audio.byteOffset + (audio.length & ~3))));

  const claimed = new Set<number>();
  let heard = 0;
  let worst = 0;
  for (const { p, item } of placed) {
    const len = item.durationInFrames;
    const name = `${item.label}（${p.file}${p.reverse ? " 倒放" : p.curve ? " 变速曲线" : p.patch?.playbackRate ? ` ${p.patch.playbackRate} 倍速` : ""}）`;
    /** 时间轴片段内的帧（可为小数）→ 源时间（秒） */
    const srcSec = (local: number) => (p.src + (p.reverse ? p.dur - local : srcOffset(item, local))) / FPS;

    // 画面：该帧的编号应是源上那一刻显示着的帧；源与时间轴帧率不同、恰在两帧之间时，前后各放宽半格
    const wrong: string[] = [];
    for (let f = 0; f < len; f += 1) {
      const t = p.reverse ? srcSec(f + 1) : srcSec(f);
      const index = (sec: number) => Math.max(0, times[p.file].findLastIndex((x) => x <= sec));
      const slack = (p.reverse ? 1.05 : 0.55) / FPS;
      const lo = index(t - slack);
      const hi = index(t + slack);
      const o = (item.startFrame + f) * W * H * 3;
      const got = readCode(video.subarray(o, o + W * H * 3), asset[p.file].width! / asset[p.file].height!);
      if (!Array.from({ length: hi - lo + 1 }, (_, k) => (lo + k) % 64).includes(got)) wrong.push(`+${f} 显示 ${got}，应为 ${lo % 64}~${hi % 64}`);
    }
    if (wrong.length) problems.push(`${name} 有 ${wrong.length} 帧画面不对：${wrong.slice(0, 3).join("；")}`);

    // 声音：整声落在片段内的「滴」
    const allowed = p.curve || p.patch?.playbackRate ? TOLERANCE.stretched : TOLERANCE.plain;
    for (let s = 1; s < 16; s += 1) {
      const local = (sec: number) => {
        let [lo, hi] = [0, len];
        const rising = !p.reverse;
        for (let k = 0; k < 40; k += 1) {
          const mid = (lo + hi) / 2;
          if (srcSec(mid) < sec === rising) lo = mid;
          else hi = mid;
        }
        return (lo + hi) / 2;
      };
      const [a, b] = p.reverse ? [srcSec(len), srcSec(0)] : [srcSec(0), srcSec(len)];
      if (s < a + 0.05 || s + BEEP_SEC > b - 0.05) continue;
      const want = (item.startFrame + local(p.reverse ? s + BEEP_SEC : s)) / FPS;
      const near = beeps.reduce((x, y) => (Math.abs(y - want) < Math.abs(x - want) ? y : x), Infinity);
      heard += 1;
      const off = near - want;
      if (Math.abs(off) > allowed) problems.push(`${name} ${want.toFixed(2)}s 的声音${Math.abs(off) > 0.5 ? "没有响" : `${off > 0 ? "晚" : "早"}了 ${Math.abs(off * 1000).toFixed(0)} 毫秒`}`);
      else {
        claimed.add(near);
        if (allowed === TOLERANCE.plain) worst = Math.max(worst, Math.abs(off));
      }
    }
  }
  if (heard < 15) problems.push(`只核对到 ${heard} 声，素材或时间轴不对`);
  console.log(`  音画同步：${end} 帧画面、${heard} 声逐一核对，${problems.length} 处不对，正常速度的声音最多差 ${(worst * 1000).toFixed(0)} 毫秒`);
  return problems;
}
