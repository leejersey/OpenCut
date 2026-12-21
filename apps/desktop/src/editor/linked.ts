import type { Timeline, TimelineItem } from "./types.ts";

/**
 * 关联片段（视频 + 分离出的音频）。移动 / 修剪 / 分割 / 删除 / J-L 剪辑 / 分离与恢复原声的规则在剪辑引擎
 * （Rust opencut-core，与 AI 工具共用）里；这里只保留界面侧用到的辅助（查同组片段、分割后重新分组、
 * 取消关联、粘贴后换组）。
 */

export function partnersOf(tl: Timeline, item: TimelineItem): TimelineItem[] {
  if (!item.linkGroup) return [];
  return tl.items.filter((i) => i.id !== item.id && i.linkGroup === item.linkGroup);
}

/** 分割后的右半段重新分组：同一组被分割出的右半段组成新组（以第一段右半段 ID 命名） */
export function regroupRightHalves(
  items: TimelineItem[],
  rightIdOf: Map<string, string>,
  leftGroupOf: Map<string, string | null | undefined>
): TimelineItem[] {
  const newGroupFor = new Map<string, string>();
  for (const [leftId, rightId] of rightIdOf) {
    const g = leftGroupOf.get(leftId);
    if (g && !newGroupFor.has(g)) newGroupFor.set(g, `lnk_${rightId}`);
  }
  if (newGroupFor.size === 0) return items;
  const rightToLeft = new Map(Array.from(rightIdOf, ([l, r]) => [r, l]));
  return items.map((i) => {
    const leftId = rightToLeft.get(i.id);
    if (!leftId) return i;
    const g = leftGroupOf.get(leftId);
    return g && newGroupFor.has(g) ? { ...i, linkGroup: newGroupFor.get(g)! } : i;
  });
}

/** 取消关联：同组片段之后各自独立编辑（视频保持静音状态） */
export function unlinkItems(tl: Timeline, itemIds: string[]): Timeline {
  const groups = new Set(
    tl.items.filter((i) => itemIds.includes(i.id) && i.linkGroup).map((i) => i.linkGroup as string)
  );
  if (groups.size === 0) return tl;
  return {
    ...tl,
    items: tl.items.map((i) => (i.linkGroup && groups.has(i.linkGroup) ? { ...i, linkGroup: null } : i)),
  };
}

/** 粘贴：关联组换成新 ID；落单的已分离视频（音频没一起复制）恢复原声 */
export function relinkPasted(pasted: TimelineItem[]): TimelineItem[] {
  const count = new Map<string, number>();
  for (const i of pasted) if (i.linkGroup) count.set(i.linkGroup, (count.get(i.linkGroup) ?? 0) + 1);
  const fresh = new Map<string, string>();
  return pasted.map((i) => {
    if (!i.linkGroup) return i;
    if ((count.get(i.linkGroup) ?? 0) < 2) {
      return { ...i, linkGroup: null, audioDetached: i.kind === "video" ? false : i.audioDetached };
    }
    if (!fresh.has(i.linkGroup)) fresh.set(i.linkGroup, `lnk_${i.id}`);
    return { ...i, linkGroup: fresh.get(i.linkGroup)! };
  });
}
