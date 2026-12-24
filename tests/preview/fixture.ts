/** 测试素材与测试工程：素材每帧带一条编号色块（错一帧画面就明显不同），工程覆盖常用剪辑操作 */
import { spawn } from "node:child_process";
import { existsSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { buildClipFromAsset } from "../../apps/desktop/src/editor/commands.ts";
import { projectReduce, type AtomicAction } from "../../apps/desktop/src/editor/reducer.ts";
import { srcOffset } from "../../apps/desktop/src/editor/speedCurve.ts";
import {
  createLocalProjectDoc,
  getActiveTimeline,
  getTimelineEndFrame,
  type MediaAsset,
  type ProjectDoc,
  type TimelineItem,
} from "../../apps/desktop/src/editor/types.ts";

export const FFMPEG = process.env.OPENCUT_FFMPEG_BIN ?? "ffmpeg";

export function run(bin: string, args: string[], input?: (write: (b: Buffer) => Promise<void>) => Promise<void>): Promise<Buffer> {
  return new Promise((resolve, reject) => {
    const p = spawn(bin, args, { stdio: [input ? "pipe" : "ignore", "pipe", "pipe"] });
    const out: Buffer[] = [];
    let err = "";
    p.stdout!.on("data", (b: Buffer) => out.push(b));
    p.stderr!.on("data", (b: Buffer) => (err += b));
    p.on("error", reject);
    p.on("close", (code) => (code === 0 ? resolve(Buffer.concat(out)) : reject(new Error(`${bin} 退出码 ${code}\n${err.slice(-2000)}`))));
    if (input) {
      p.stdin!.on("error", () => {});
      void input((b) => new Promise((r) => (p.stdin!.write(b) ? r() : p.stdin!.once("drain", r)))).then(() => p.stdin!.end(), reject);
    }
  });
}

/** 第 n 帧：渐变底色 + 中间两行共 12 个色块（n 的格雷码与二进制） */
function drawFrame(buf: Buffer, w: number, h: number, n: number, tint: [number, number, number]) {
  const gray = n ^ (n >> 1);
  const bx = Math.round(w * 0.2);
  const bw = Math.round((w * 0.6) / 6);
  const by = Math.round(h * 0.3);
  const bh = Math.round(h * 0.2);
  for (let y = 0; y < h; y += 1) {
    const row = Math.floor((y - by) / bh);
    for (let x = 0; x < w; x += 1) {
      const o = (y * w + x) * 3;
      const col = Math.floor((x - bx) / bw);
      if (row >= 0 && row < 2 && col >= 0 && col < 6) {
        const bit = row === 0 ? (gray >> col) & 1 : (n >> col) & 1;
        const v = bit ? 225 : 35;
        buf[o] = v;
        buf[o + 1] = v;
        buf[o + 2] = v;
      } else {
        const k = 0.45 + (0.4 * x) / w + (0.15 * y) / h;
        buf[o] = tint[0] * k;
        buf[o + 1] = tint[1] * k;
        buf[o + 2] = tint[2] * k;
      }
    }
  }
}

interface Media {
  file: string;
  w: number;
  h: number;
  fps: number;
  sec: number;
  tint: [number, number, number];
  /** 画面比声音晚多少秒 */
  lateSec?: number;
  /** 各帧的时间（ffmpeg 表达式，N 为帧号）；不写就是固定帧率 */
  at?: string;
}

/** 素材每个整秒响一声「滴」的长度 */
export const BEEP_SEC = 0.06;

const MEDIA: Media[] = [
  // 录屏：MKV，画面晚于声音
  { file: "screen.mkv", w: 1280, h: 720, fps: 30, sec: 16, tint: [210, 120, 90], lateSec: 0.055 },
  { file: "talk.mp4", w: 1280, h: 720, fps: 30, sec: 16, tint: [90, 160, 210], lateSec: 0.2 },
  { file: "phone.mp4", w: 720, h: 1280, fps: 25, sec: 6, tint: [120, 200, 110] },
  // 可变帧率录屏：头 2 秒正常，画面静止到第 5 秒，之后帧间隔长短不一
  { file: "vfr.mp4", w: 1280, h: 720, fps: 30, sec: 16, tint: [200, 190, 90], at: "if(lt(N,60),N/30,5+(N-60)/27+0.012*mod(N,3))" },
];

/** 视频每帧的显示时间（秒） */
export async function frameTimes(path: string): Promise<number[]> {
  const probe = FFMPEG.replace(/ffmpeg$/, "ffprobe");
  const out = await run(probe, ["-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pts_time", "-of", "csv=p=0", path]);
  return out.toString().split("\n").map(parseFloat).filter(Number.isFinite).sort((a, b) => a - b);
}

async function makeVideo(dir: string, m: Media) {
  const out = join(dir, m.file);
  if (existsSync(out)) return;
  const tmp = join(dir, `tmp_${m.file}`);
  await run(
    FFMPEG,
    [
      ..."-v error -y -f rawvideo -pix_fmt rgb24".split(" "),
      ...["-s", `${m.w}x${m.h}`, "-r", `${m.fps}`, "-i", "pipe:0"],
      ...["-f", "lavfi", "-i", `aevalsrc='if(gte(t,1)*lt(mod(t,1),${BEEP_SEC}),0.5*sin(2*PI*1000*t),0)':s=48000:d=${m.sec}`],
      ...["-vf", `settb=1/90000,setpts='${m.at ? `(${m.at})/TB` : `PTS+${m.lateSec ?? 0}/TB`}',scale=out_color_matrix=bt709:out_range=tv,format=yuv420p`],
      ..."-fps_mode passthrough -enc_time_base 1:90000 -c:v h264_videotoolbox -b:v 12M -allow_sw 1 -g 60".split(" "),
      ..."-color_primaries bt709 -color_trc bt709 -colorspace bt709 -c:a aac -b:a 128k".split(" "),
      tmp,
    ],
    async (write) => {
      for (let n = 0; n < m.fps * m.sec; n += 1) {
        const buf = Buffer.allocUnsafe(m.w * m.h * 3);
        drawFrame(buf, m.w, m.h, n, m.tint);
        await write(buf);
      }
    }
  );
  renameSync(tmp, out);
}

export async function makeMedia(dir: string) {
  await Promise.all(MEDIA.map((m) => makeVideo(dir, m)));
  const photo = join(dir, "photo.png");
  if (!existsSync(photo)) await run(FFMPEG, ["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=1000x1000", "-frames:v", "1", photo]);
  // 偏冷的 3D LUT
  const size = 9;
  const rows: string[] = [`LUT_3D_SIZE ${size}`];
  for (let b = 0; b < size; b += 1)
    for (let g = 0; g < size; g += 1)
      for (let r = 0; r < size; r += 1) rows.push([(r / 8) * 0.6, (g / 8) * 0.9, 0.2 + (b / 8) * 0.8].map((v) => v.toFixed(4)).join(" "));
  writeFileSync(join(dir, "cool.cube"), rows.join("\n") + "\n");
}

export type Invoke = <T>(cmd: string, args: Record<string, unknown>) => Promise<T>;

export async function buildProject(dir: string, invoke: Invoke): Promise<ProjectDoc> {
  let doc = createLocalProjectDoc("预览回归");
  const act = (a: AtomicAction) => {
    const next = projectReduce(doc, a);
    if (next === doc) throw new Error(`操作没有生效：${JSON.stringify(a).slice(0, 200)}`);
    doc = next;
  };
  const tl = () => getActiveTimeline(doc);
  const asset: Record<string, MediaAsset> = {};
  for (const f of ["screen.mkv", "talk.mp4", "phone.mp4", "vfr.mp4", "photo.png"]) asset[f] = await invoke<MediaAsset>("test_import", { path: join(dir, f) });
  act({ type: "asset.add", assets: Object.values(asset) });

  /** 在主轨末尾接一段 */
  const append = (file: string, id: string, src: number, dur: number, patch: Partial<TimelineItem> = {}) => {
    const end = Math.max(0, ...tl().items.filter((i) => i.trackId === "V1").map((i) => i.startFrame + i.durationInFrames));
    const base = buildClipFromAsset(doc, asset[file], { trackId: "V1", startFrame: end });
    act({ type: "item.add", item: { ...base, id, label: id, srcInFrame: src, durationInFrames: dur, ...patch } });
    return find(id);
  };
  const find = (id: string) => {
    const it = tl().items.find((i) => i.id === id);
    if (!it) throw new Error(`找不到片段 ${id}`);
    return it;
  };
  const tr = (p: Partial<TimelineItem["transform"]>) => ({ x: 0, y: 0, scaleX: 1, scaleY: 1, rotation: 0, opacity: 1, ...p });
  const fl = (p: Partial<TimelineItem["filters"]>) => ({ brightness: 1, contrast: 1, saturation: 1, blur: 0, ...p });

  append("screen.mkv", "开头", 0, 40);
  append("screen.mkv", "跳剪", 200, 30);
  append("talk.mp4", "换素材从头", 0, 30);
  append("talk.mp4", "两倍速", 60, 30, { playbackRate: 2 });
  append("talk.mp4", "半速", 150, 30, { playbackRate: 0.5 });
  append("talk.mp4", "速度曲线", 180, 60);
  act({ type: "item.setSpeedCurve", itemId: "速度曲线", curve: "montage" });

  append("talk.mp4", "定格", 250, 40);
  {
    const it = find("定格");
    const at = it.startFrame + 20;
    const still = await invoke<string>("test_still", {
      path: asset["talk.mp4"].src,
      timeSec: (it.srcInFrame + srcOffset(it, 20)) / 30,
      width: 1280,
      height: 720,
    });
    const stillAsset: MediaAsset = { id: "still", kind: "image", name: "定格.png", src: still, originalFilePath: still, width: 1280, height: 720 };
    act({ type: "item.freezeFrame", itemId: "定格", frame: at, stillAsset, durationFrames: 20, stillItemId: "定格静帧" });
  }

  append("screen.mkv", "倒放", 100, 40);
  {
    const path = await invoke<string>("test_reverse", { path: asset["screen.mkv"].src, startSec: 100 / 30, durationSec: 40 / 30 });
    const probed = await invoke<MediaAsset>("test_import", { path });
    act({ type: "item.reverse", itemId: "倒放", reversedAsset: { ...probed, id: "reversed" } });
  }

  append("talk.mp4", "裁剪缩放移动", 300, 25, { transform: tr({ x: 12, y: -8, scaleX: 0.8, scaleY: 0.8, cropLeft: 0.1, cropRight: 0.05, cropTop: 0.08 }) });
  append("talk.mp4", "旋转半透明", 330, 25, { transform: tr({ rotation: 12, opacity: 0.6 }) });
  append("phone.mp4", "竖屏裁剪", 20, 25, { transform: tr({ cropLeft: 0.2, cropBottom: 0.2 }) });
  append("talk.mp4", "调色", 360, 25, { filters: fl({ brightness: 1.15, contrast: 1.2, saturation: 0.6 }) });
  append("talk.mp4", "模糊", 390, 25, { filters: fl({ blur: 12 }) });
  append("talk.mp4", "推近", 420, 40);
  act({ type: "zoom.apply", itemIds: ["推近"], preset: "push-in" });
  append("talk.mp4", "淡入淡出", 100, 40, { fadeInFrames: 12, fadeOutFrames: 12 });
  append("talk.mp4", "LUT", 60, 25, { filters: fl({ lutPath: join(dir, "cool.cube"), lutStrength: 1 }) });
  append("photo.png", "图片", 0, 25, { transform: tr({ scaleX: 1.2, scaleY: 1.2 }) });

  append("talk.mp4", "转场前", 30, 40);
  append("screen.mkv", "转场后", 300, 40);
  act({ type: "transition.set", outgoingItemId: "转场前", kind: "crossfade", durationInFrames: 16 });

  append("screen.mkv", "复合甲", 340, 20);
  append("phone.mp4", "复合乙", 60, 20);
  act({ type: "item.packCompound", itemIds: ["复合甲", "复合乙"], compoundId: "复合片段", subTimelineId: "sub" });
  act({ type: "item.update", itemId: "复合片段", patch: { transform: tr({ scaleX: 0.7, scaleY: 0.7, x: 10 }), fadeOutFrames: 8 } });

  // 可变帧率：从静止段中间切入（要显示静止画面，不是之后的新画面）、跨到重新动起来、倍速
  append("vfr.mp4", "变帧率静止段", 90, 30);
  append("vfr.mp4", "变帧率跨静止", 130, 50);
  append("vfr.mp4", "变帧率两倍速", 200, 40, { playbackRate: 2 });

  append("talk.mp4", "素材末尾", 440, 40);

  // 画中画，跨过第一个切点
  const pip = buildClipFromAsset(doc, asset["phone.mp4"], { trackId: "V2", startFrame: 15 });
  act({ type: "item.add", item: { ...pip, id: "画中画", srcInFrame: 0, durationInFrames: 45, transform: tr({ x: 30, y: 25, scaleX: 0.4, scaleY: 0.4 }) } });

  // 字幕：短句、长句换行、emoji
  const texts = ["第一句字幕", "这一句特别长，用来检查预览和导出的自动换行位置是不是完全一致，一个字都不能少", "带表情 😀🎬 和 English mixed"];
  act({ type: "captionStyle.set", preset: "clean" });
  for (let i = 0, at = 0; at < getTimelineEndFrame(tl()) - 60; i += 1, at += 50) {
    const base = buildClipFromAsset(doc, asset["photo.png"], { trackId: "C1", startFrame: at });
    act({ type: "item.add", item: { ...base, id: `字幕${i}`, label: `字幕${i}`, kind: "text", sourceAssetId: null, text: texts[i % 3], durationInFrames: 42 } });
  }
  return doc;
}
