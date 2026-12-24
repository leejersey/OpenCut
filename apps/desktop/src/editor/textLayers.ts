import { captionStyleOf } from "./captions.ts";
import { usesCaptionStyle, type CaptionStyle, type Timeline, type TimelineItem } from "./types.ts";

/** 画好的一条文字（位置与尺寸为占画面的比例） */
export interface RenderedText {
  dataUrl: string;
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface TextLayerRequest {
  key: string;
  text: string;
  style: CaptionStyle | null;
  width: number;
  height: number;
}

/** 预览文字图的最长边；排版只按比例换算，分辨率不影响换行 */
const MAX_SIDE = 1920;

/** 与合成器一致：字幕轨用时间轴字幕样式，其他文字层用默认样式；内容为空时不画 */
export function textLayerRequest(item: TimelineItem, timeline: Timeline): TextLayerRequest | null {
  const text = item.text ?? item.label ?? "";
  if (item.kind !== "text" || !text.trim()) return null;
  const style = usesCaptionStyle(timeline, item.trackId) ? captionStyleOf(timeline) : null;
  const k = Math.min(1, MAX_SIDE / Math.max(timeline.width, timeline.height, 1));
  const width = Math.max(2, Math.round(timeline.width * k));
  const height = Math.max(2, Math.round(timeline.height * k));
  return { key: JSON.stringify([text, style, width, height]), text, style, width, height };
}

/** 播放头附近要提前画好的文字：正在显示的排最前，其次是接下来 `aheadFrames` 内开始的 */
export function upcomingTextItems(items: TimelineItem[], frame: number, aheadFrames: number): TimelineItem[] {
  return items
    .filter((i) => i.kind === "text" && i.startFrame + i.durationInFrames > frame && i.startFrame <= frame + aheadFrames)
    .sort((a, b) => a.startFrame - b.startFrame);
}

/**
 * 文字图缓存：同一内容只画一次；画的时候正在显示的优先，保留最近用到的若干张。
 * 失败的内容记为 "failed"，由界面改用 CSS 后备样式。
 */
export class TextLayerCache {
  private readonly done = new Map<string, RenderedText | null | "failed">();
  private queue: TextLayerRequest[] = [];
  private running: string | null = null;
  private readonly render: (req: TextLayerRequest) => Promise<RenderedText | null>;
  private readonly onChange: () => void;
  private readonly capacity: number;

  constructor(render: (req: TextLayerRequest) => Promise<RenderedText | null>, onChange: () => void, capacity = 120) {
    this.render = render;
    this.onChange = onChange;
    this.capacity = capacity;
  }

  /** undefined = 还没画好；null = 没有可见内容 */
  get(key: string): RenderedText | null | "failed" | undefined {
    return this.done.get(key);
  }

  /** 设定当前需要的文字（按优先级）；不再需要的排队任务直接丢弃 */
  want(requests: TextLayerRequest[]): void {
    for (const r of requests) {
      const hit = this.done.get(r.key);
      if (hit === undefined) continue;
      this.done.delete(r.key);
      this.done.set(r.key, hit);
    }
    this.queue = requests.filter((r) => !this.done.has(r.key) && r.key !== this.running);
    void this.pump();
  }

  private async pump(): Promise<void> {
    if (this.running !== null) return;
    const next = this.queue.shift();
    if (!next) return;
    this.running = next.key;
    let result: RenderedText | null | "failed";
    try {
      result = await this.render(next);
    } catch {
      result = "failed";
    }
    this.running = null;
    this.done.set(next.key, result);
    while (this.done.size > this.capacity) this.done.delete(this.done.keys().next().value as string);
    this.queue = this.queue.filter((r) => r.key !== next.key);
    this.onChange();
    void this.pump();
  }
}
