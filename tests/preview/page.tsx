/** 预览回归测试页面：挂载真正的 PreviewStage，逐帧定位 / 连续播放，并让截图窗口拍下来 */
import { useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { flushSync } from "react-dom";
import { PreviewStage } from "../../apps/desktop/src/components/PreviewStage";
import { flattenTimeline } from "../../apps/desktop/src/editor/compound";
import { loadEngine } from "../../apps/desktop/src/editor/engine";
import { usePlaybackClock } from "../../apps/desktop/src/editor/usePlaybackClock";
import { getActiveTimeline, type ProjectDoc } from "../../apps/desktop/src/editor/types";
import "../../apps/desktop/src/styles.css";
import "../../apps/desktop/src/theme-pro.css";

interface Plan {
  doc: ProjectDoc;
  editProxyMap: Record<string, string>;
  /** 停住逐帧看 */
  seeks: number[];
  /** 调试：每处过 0.6 秒再拍一张 */
  late?: boolean;
  /** 调试：打印每处各个视频的状态 */
  trace?: boolean;
  /** 连续播放的区间 */
  plays: Array<[number, number]>;
}

const host = (msg: Record<string, unknown>): Promise<unknown> =>
  (window as unknown as { webkit: { messageHandlers: { host: { postMessage(m: unknown): Promise<unknown> } } } }).webkit.messageHandlers.host.postMessage(msg);
const log = (event: Record<string, unknown>) => host({ kind: "log", text: JSON.stringify(event) });
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

window.addEventListener("error", (e) => void log({ error: `${e.message} ${e.error?.stack ?? ""}` }));
window.addEventListener("unhandledrejection", (e) => void log({ error: String(e.reason?.stack ?? e.reason) }));

let pending = 0;
(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
  convertFileSrc: (p: string) => p,
  transformCallback: () => 0,
  invoke: async (cmd: string, args: unknown) => {
    pending += 1;
    try {
      const res = await fetch(`/invoke/${cmd}`, { method: "POST", body: JSON.stringify(args ?? {}) });
      if (!res.ok) {
        const why = await res.text();
        void log({ error: `${cmd}: ${why}` });
        throw new Error(why);
      }
      return res.headers.get("content-type")?.includes("json") ? await res.json() : await res.arrayBuffer();
    } finally {
      pending -= 1;
    }
  },
};

const live = { frame: 0, playing: false, seek: (_: number) => {}, play: (_: boolean) => {} };

function Harness({ plan }: { plan: Plan }) {
  const [frame, setFrame] = useState(0);
  const [isPlaying, setIsPlaying] = useState(false);
  const [speed, setSpeed] = useState(1);
  const playheadFrameRef = useRef(0);
  const masterClockRef = useRef<(() => number | null) | null>(null);
  const [timeline] = useState(() => flattenTimeline(plan.doc, getActiveTimeline(plan.doc)));
  usePlaybackClock({ isPlaying, playbackSpeed: speed, timeline, masterClockRef, playheadFrameRef, setPlayheadFrame: setFrame, setIsPlaying, setPlaybackSpeed: setSpeed });
  live.frame = frame;
  live.playing = isPlaying;
  live.seek = (f) => {
    playheadFrameRef.current = f;
    flushSync(() => setFrame(f));
  };
  live.play = (p) => flushSync(() => setIsPlaying(p));
  return (
    <PreviewStage
      doc={plan.doc}
      timeline={timeline}
      assets={plan.doc.assets}
      playheadFrame={frame}
      isPlaying={isPlaying}
      playbackSpeed={speed}
      masterClockRef={masterClockRef}
      editProxyMap={plan.editProxyMap}
      onTogglePlay={() => {}}
      onSeekFrame={() => {}}
      onBeginGesture={() => {}}
      onEndGesture={() => {}}
      onUpdateItem={() => {}}
    />
  );
}

/** 等画面稳定：没有在途的后台请求，看得见的视频都已定位并解码出画面 */
async function settle(): Promise<boolean> {
  const deadline = performance.now() + 5000;
  let quiet = 0;
  while (performance.now() < deadline) {
    const videos = [...document.querySelectorAll("video")].filter((v) => Number(v.style.opacity || 1) > 0.01);
    const images = [...document.querySelectorAll("img")];
    const ready =
      pending === 0 && videos.every((v) => !v.seeking && v.readyState >= 2) && images.every((i) => i.complete && i.naturalWidth > 0);
    quiet = ready ? quiet + 1 : 0;
    if (quiet >= 4) return true;
    await sleep(16);
  }
  return false;
}

const videoState = () =>
  [...document.querySelectorAll("video")].map(
    (v) => `${v.style.opacity || 1}${v.paused ? "停" : "播"}${v.seeking ? "找" : ""} t=${v.currentTime.toFixed(3)} rs${v.readyState} ${decodeURIComponent(v.src).split("/").pop()?.slice(0, 9)}`
  );

async function main() {
  await loadEngine();
  const plan = (await (await fetch(new URLSearchParams(location.search).get("plan")!)).json()) as Plan;
  createRoot(document.getElementById("root")!).render(<Harness plan={plan} />);
  await sleep(300);
  // 测试不出声
  document.querySelector<HTMLButtonElement>('[aria-label="声音开启"]')?.click();

  for (const [i, frame] of plan.seeks.entries()) {
    live.seek(frame);
    const settled = await settle();
    const name = `seek_${String(i).padStart(3, "0")}`;
    await host({ kind: "snap", name });
    await log({ snap: name, mode: "seek", from: frame, to: frame, settled });
    if (plan.trace) {
      await log({ late: frame, videos: videoState() });
    }
    if (plan.late) {
      const state = [...document.querySelectorAll("video")].map((v) => `${v.style.opacity || 1}:${v.currentTime.toFixed(4)}:rs${v.readyState}:${v.style.zIndex}`);
      await sleep(600);
      await host({ kind: "snap", name: `late_${i}` });
      await log({ late: frame, vis: document.visibilityState, state, after: [...document.querySelectorAll("video")].map((v) => v.currentTime.toFixed(4)) });
    }
  }
  let n = 0;
  for (const [from, to] of plan.plays) {
    live.seek(from);
    await settle();
    live.play(true);
    const deadline = performance.now() + ((to - from) / 30) * 1000 + 5000;
    while (live.playing && live.frame < to && performance.now() < deadline) {
      const name = `play_${String(n++).padStart(4, "0")}`;
      const before = live.frame;
      const t0 = performance.now();
      const state = plan.trace ? videoState() : undefined;
      // 取屏幕合成器里的画面：网页截图会等画面就绪，拍不到切换瞬间的闪黑
      await host({ kind: "snap", name, screen: true });
      await log({ snap: name, mode: "play", from: before, to: live.frame, settled: true, ms: Math.round(performance.now() - t0), state });
      await sleep(4);
    }
    if (live.frame < to) await log({ error: `播放卡住：从 ${from} 播到 ${live.frame} 就停了（应到 ${to}）` });
    live.play(false);
  }
  await host({ kind: "done" });
}

main().catch(async (e) => {
  await log({ error: String(e?.stack ?? e) });
  await host({ kind: "done" });
});
