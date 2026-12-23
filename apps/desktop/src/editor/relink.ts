import type { MediaAsset, ProjectDoc } from "./types.ts";

/** 本地文件路径（网络 / blob 素材返回 null，不参与离线检测） */
export function localAssetPath(asset: MediaAsset): string | null {
  const p = asset.originalFilePath || asset.src;
  if (!p || /^(https?:|blob:|data:)/i.test(p)) return null;
  return p;
}

export function fileNameOf(path: string): string {
  return path.split(/[\\/]/).pop() || path;
}

/** 交给 Rust 查找的离线素材描述（原文件名 + 类型 + 时长 + 指纹） */
export function relinkTargets(assets: MediaAsset[], offline: Set<string>) {
  return assets
    .filter((a) => offline.has(a.id))
    .map((a) => ({
      assetId: a.id,
      name: fileNameOf(localAssetPath(a) ?? a.name),
      kind: a.kind,
      durationSec: a.durationSec ?? null,
      fingerprint: a.sourceContentHash ?? null,
    }));
}

/** 时间轴（全部时间轴）上用到的离线素材 */
export function offlineAssetsInUse(doc: ProjectDoc, offline: Set<string>): MediaAsset[] {
  const used = new Set(doc.timelines.flatMap((t) => t.items.map((i) => i.sourceAssetId).filter(Boolean)));
  return doc.assets.filter((a) => offline.has(a.id) && used.has(a.id));
}

/** 新文件与原素材的时长差（秒）；任一方未知时返回 0 */
export function durationMismatchSec(asset: MediaAsset, probed: Pick<MediaAsset, "durationSec">): number {
  if (!asset.durationSec || !probed.durationSec || asset.kind === "image") return 0;
  return Math.abs(asset.durationSec - probed.durationSec);
}

/** 重新链接实际使用的路径：HEIC 照片用导入时生成的 JPEG 副本，其余用所选文件 */
export function relinkPath(path: string, probed?: Partial<MediaAsset>): string {
  return /\.hei[cf]$/i.test(path) ? probed?.originalFilePath || path : path;
}

/** 重新链接后的素材：换路径与文件名，并用新文件的探测信息更新元数据（保留素材 ID，时间轴引用不变） */
export function relinkedAsset(asset: MediaAsset, path: string, probed?: Partial<MediaAsset>): MediaAsset {
  return {
    ...asset,
    src: path,
    originalFilePath: path,
    name: fileNameOf(path),
    durationSec: probed?.durationSec ?? asset.durationSec,
    width: probed?.width ?? asset.width,
    height: probed?.height ?? asset.height,
    fps: probed?.fps ?? asset.fps,
    sourceContentHash: probed?.sourceContentHash ?? asset.sourceContentHash,
  };
}
