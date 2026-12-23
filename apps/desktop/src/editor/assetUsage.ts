import type { ProjectDoc } from "./types.ts";

export interface AssetUsage {
  /** 全部时间轴（含复合片段内部）里直接用到该素材的片段数 */
  clips: number;
  /** 其中位于锁定轨道上的片段数 */
  locked: number;
  /** 由该素材倒放而来的片段数（删除后无法再恢复正放） */
  reversed: number;
}

export function assetUsage(doc: ProjectDoc, assetId: string): AssetUsage {
  const usage: AssetUsage = { clips: 0, locked: 0, reversed: 0 };
  for (const tl of doc.timelines) {
    for (const item of tl.items) {
      if (item.sourceAssetId === assetId) {
        usage.clips += 1;
        if (tl.tracks[item.trackId]?.locked) usage.locked += 1;
      } else if (item.reversedFrom?.assetId === assetId) {
        usage.reversed += 1;
      }
    }
  }
  return usage;
}

/** 删除素材前的确认文字；没有被用到时返回 null（直接删除） */
export function removeAssetWarning(name: string, usage: AssetUsage): string | null {
  const parts: string[] = [];
  if (usage.clips > 0) parts.push(`时间轴上有 ${usage.clips} 个片段正在使用它，会一起删除（含复合片段内的）`);
  if (usage.reversed > 0) parts.push(`有 ${usage.reversed} 个倒放片段来自它，之后不能再恢复正放`);
  return parts.length > 0 ? `从素材库移除「${name}」？\n${parts.join("；")}。\n源文件不会被删除，可以用 ⌘Z 撤回。` : null;
}
