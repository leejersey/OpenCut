import type { ProjectDoc } from "./types.ts";

/**
 * 文档为不可变结构：除 revision / updatedAt 外任一顶层字段引用变化即视为内容变化。
 * 用于判断未保存改动、以及预览音频是否需要按新工程重新混音（保存回写 revision 不算变化）。
 */
export function docContentChanged(doc: ProjectDoc, other: ProjectDoc | null): boolean {
  if (!other) return true;
  if (doc === other) return false;
  const keys = new Set([...Object.keys(doc), ...Object.keys(other)]) as Set<keyof ProjectDoc>;
  for (const key of keys) {
    if (key === "revision" || key === "updatedAt") continue;
    if (doc[key] !== other[key]) return true;
  }
  return false;
}
