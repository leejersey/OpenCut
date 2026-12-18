import type { MediaAsset } from "./types.ts";

/** 与 Rust `opencut_media_io::ProxyStatus` 对应 */
export type ProxyStatus =
  | { state: "notNeeded" }
  | { state: "none" }
  | { state: "queued" }
  | { state: "building"; progress: number }
  | { state: "ready"; proxyPath: string }
  | { state: "failed"; error: string };

/** 代理自动生成规则 */
export type ProxyMode = "auto" | "all" | "manual";

export const PROXY_MODES: { value: ProxyMode; label: string; hint: string }[] = [
  { value: "auto", label: "自动", hint: "只为 4K / HEVC / ProRes / 高帧率等拖动不流畅的素材生成（推荐）" },
  { value: "all", label: "所有视频", hint: "为所有视频生成代理（占用更多磁盘空间）" },
  { value: "manual", label: "仅手动", hint: "不自动生成，只在素材池点「生成代理」" },
];

export function assetSourcePath(asset: MediaAsset): string {
  return asset.originalFilePath || asset.src;
}

/** 预览可用的剪辑代理：素材 ID → 代理文件路径（关闭代理时为空） */
export function editProxyMap(
  assets: MediaAsset[],
  statuses: Record<string, ProxyStatus>,
  enabled: boolean
): Record<string, string> {
  const out: Record<string, string> = {};
  if (!enabled) return out;
  for (const a of assets) {
    const s = statuses[assetSourcePath(a)];
    if (s?.state === "ready") out[a.id] = s.proxyPath;
  }
  return out;
}

/** 素材卡片上的代理状态文字；没有代理且不需要时不显示 */
export function proxyBadge(status: ProxyStatus | undefined): string | null {
  switch (status?.state) {
    case "ready":
      return "代理";
    case "queued":
      return "代理排队中";
    case "building":
      return `代理 ${Math.round(status.progress * 100)}%`;
    case "failed":
      return "代理失败";
    default:
      return null;
  }
}

/** 正在排队 / 生成的代理数量 */
export function pendingProxyCount(statuses: Record<string, ProxyStatus>): number {
  return Object.values(statuses).filter((s) => s.state === "queued" || s.state === "building").length;
}
