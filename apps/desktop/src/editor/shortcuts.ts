import type { Timeline } from "./types.ts";

export type EditorToolMode = "select" | "blade";

export interface ShortcutItem {
  category: "工具模式" | "核心剪辑" | "播放与导航" | "视图与辅助" | "工程与导出";
  keys: string;
  label: string;
}

/** 剪映专业版官方默认快捷键清单（macOS 展示，Windows 对应 Ctrl） */
export const JIANYING_SHORTCUTS: ShortcutItem[] = [
  { category: "工具模式", keys: "A", label: "选择指针模式（拖拽移动/框选）" },
  { category: "工具模式", keys: "B", label: "分割/剃刀模式（点击片段即切开）" },
  { category: "核心剪辑", keys: "⌘B", label: "在播放头分割选中片段" },
  { category: "核心剪辑", keys: "⇧⌘B", label: "在播放头批量分割全部轨道" },
  { category: "核心剪辑", keys: "Q", label: "向左快裁（裁掉播放头左侧并波纹贴齐）" },
  { category: "核心剪辑", keys: "W", label: "向右快裁（裁掉播放头右侧并波纹贴齐）" },
  { category: "核心剪辑", keys: "V", label: "启用 / 停用（临时屏蔽）选中片段" },
  { category: "核心剪辑", keys: "Delete", label: "删除选中片段" },
  { category: "核心剪辑", keys: "⇧Delete", label: "波纹删除（自动左移补空）" },
  { category: "核心剪辑", keys: "⌘C / ⌘X / ⌘V", label: "复制 / 剪切 / 粘贴到播放头" },
  { category: "核心剪辑", keys: "⌘A / ⌘D", label: "全选未锁片段 / 快速副本" },
  { category: "核心剪辑", keys: "⌘Z / ⇧⌘Z", label: "撤销 / 重做" },
  { category: "播放与导航", keys: "Space", label: "播放 / 暂停" },
  { category: "播放与导航", keys: "J / K / L", label: "倒放(-1x/-2x/-4x) / 暂停 / 倍速快进(1x/2x/4x)" },
  { category: "播放与导航", keys: "← / →", label: "上一帧 / 下一帧" },
  { category: "播放与导航", keys: "⇧← / ⇧→", label: "快退 5 帧 / 快进 5 帧" },
  { category: "播放与导航", keys: "↑ / ↓", label: "跳到上一个 / 下一个剪辑点" },
  { category: "播放与导航", keys: "Home / End", label: "回到起点 / 跳到时间轴结尾" },
  { category: "视图与辅助", keys: "N", label: "开启 / 关闭磁性吸附" },
  { category: "视图与辅助", keys: "M", label: "在播放头添加时间轴标记（Marker）" },
  { category: "视图与辅助", keys: "⌘+ / ⌘- / ⌘滚轮", label: "放大 / 缩小时间轴" },
  { category: "视图与辅助", keys: "⇧Z", label: "一键缩放时间轴适配整屏" },
  { category: "工程与导出", keys: "⌘I", label: "导入本地媒体文件" },
  { category: "工程与导出", keys: "⌘E", label: "打开 GPU 硬件编码导出面板" },
];

/** 收集时间轴全部剪辑点（0、片段起止帧、标记帧），用于 ↑ / ↓ 精准跳转 */
export function findAdjacentEditPoint(
  tl: Timeline,
  currentFrame: number,
  direction: "prev" | "next"
): number {
  const set = new Set<number>([0]);
  for (const item of tl.items) {
    set.add(Math.max(0, item.startFrame));
    set.add(Math.max(0, item.startFrame + item.durationInFrames));
  }
  for (const marker of tl.markers) {
    set.add(Math.max(0, marker.fromFrame));
  }
  const sorted = Array.from(set).sort((a, b) => a - b);

  if (direction === "prev") {
    for (let i = sorted.length - 1; i >= 0; i -= 1) {
      if (sorted[i] < currentFrame) return sorted[i];
    }
    return 0;
  }

  for (let i = 0; i < sorted.length; i += 1) {
    if (sorted[i] > currentFrame) return sorted[i];
  }
  return sorted[sorted.length - 1] ?? currentFrame;
}
