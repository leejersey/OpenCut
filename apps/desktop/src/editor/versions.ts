/** 工程历史版本：显示文案（纯函数） */

export interface SnapshotInfo {
  id: number;
  projectId: string;
  createdAt: string;
  revision: number;
  reason: string;
  label?: string | null;
  durationSec: number;
  itemCount: number;
}

const TOOL_NAMES: Record<string, string> = {
  apply_script: "AI 按文字剪辑",
  clean_script: "AI 清理口癖",
  apply_transcript_cuts: "AI 粗剪",
  apply_transcript_edits: "逐字稿剪辑",
  apply_transcript_deletions: "逐字稿删字",
  refine_cuts: "修复切点",
  fix_repeats: "删连读口误",
  normalize_loudness: "响度标准化",
  reframe_timeline: "转竖屏",
  auto_place_captions: "字幕避脸",
  edit_captions: "AI 改字幕",
};

/** 版本原因 → 显示名称 */
export function snapshotTitle(s: Pick<SnapshotInfo, "reason" | "label">): string {
  switch (s.reason) {
    case "manual":
      return s.label?.trim() || "手动保存的版本";
    case "auto":
      return "自动保存";
    case "before-restore":
      return "恢复旧版本前";
    case "tool": {
      const name = s.label ? TOOL_NAMES[s.label] ?? s.label : "工具";
      return `${name}前`;
    }
    default:
      return s.label || s.reason;
  }
}

/** 相对时间：刚刚 / N 分钟前 / N 小时前 / 昨天 HH:MM / M月D日 HH:MM */
export function relativeTime(iso: string, now: Date = new Date()): string {
  const t = new Date(iso);
  const diff = (now.getTime() - t.getTime()) / 1000;
  const hm = `${String(t.getHours()).padStart(2, "0")}:${String(t.getMinutes()).padStart(2, "0")}`;
  if (diff < 60) return "刚刚";
  if (diff < 3600) return `${Math.floor(diff / 60)} 分钟前`;
  const sameDay = t.toDateString() === now.toDateString();
  if (sameDay) return `${Math.floor(diff / 3600)} 小时前`;
  const yesterday = new Date(now);
  yesterday.setDate(now.getDate() - 1);
  if (t.toDateString() === yesterday.toDateString()) return `昨天 ${hm}`;
  return `${t.getMonth() + 1}月${t.getDate()}日 ${hm}`;
}

export function formatDuration(sec: number): string {
  const s = Math.max(0, Math.round(sec));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}
