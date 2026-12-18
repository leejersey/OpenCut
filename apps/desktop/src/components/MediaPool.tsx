import { memo } from "react";
import type { MediaAsset } from "../editor/types";
import { assetSourcePath, proxyBadge, type ProxyStatus } from "../editor/proxies";

interface MediaPoolProps {
  assets: MediaAsset[];
  importing: boolean;
  transcribingAssetId: string | null;
  onImportClick: () => void;
  onAddToTimeline: (asset: MediaAsset) => void;
  onStartDragAsset: (asset: MediaAsset, clientX: number, clientY: number) => void;
  onTranscribeAsset: (asset: MediaAsset) => void;
  onAddTextClip: () => void;
  onRemoveAsset: (assetId: string) => void;
  onRevealAsset: (asset: MediaAsset) => void;
  /** 剪辑代理：源文件路径 → 状态 */
  proxyStatuses: Record<string, ProxyStatus>;
  onGenerateProxy: (asset: MediaAsset) => void;
  onCancelProxy: (asset: MediaAsset) => void;
  onDeleteProxy: (asset: MediaAsset) => void;
  /** 离线素材（文件被移动 / 改名 / 删除） */
  offlineAssetIds: Set<string>;
  onRelinkAsset: (asset: MediaAsset) => void;
  onRelinkFromFolder: () => void;
}

function formatDuration(sec?: number | null): string {
  if (!sec || !Number.isFinite(sec)) return "--";
  const m = Math.floor(sec / 60);
  const s = Math.floor(sec % 60);
  return `${m}:${String(s).padStart(2, "0")}`;
}

export const MediaPool = memo(function MediaPool({
  assets,
  importing,
  transcribingAssetId,
  onImportClick,
  onAddToTimeline,
  onStartDragAsset,
  onTranscribeAsset,
  onAddTextClip,
  onRemoveAsset,
  onRevealAsset,
  proxyStatuses,
  onGenerateProxy,
  onCancelProxy,
  onDeleteProxy,
  offlineAssetIds,
  onRelinkAsset,
  onRelinkFromFolder,
}: MediaPoolProps) {
  const handleAssetPointerDown = (e: React.PointerEvent, asset: MediaAsset) => {
    if (e.button !== 0) return;
    const target = e.target as HTMLElement;
    if (target.closest("button")) return;

    const startX = e.clientX;
    const startY = e.clientY;
    let started = false;

    const onMove = (ev: PointerEvent) => {
      if (!started && Math.hypot(ev.clientX - startX, ev.clientY - startY) >= 5) {
        started = true;
        onStartDragAsset(asset, ev.clientX, ev.clientY);
        cleanup();
      }
    };
    const cleanup = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", cleanup);
      window.removeEventListener("pointercancel", cleanup);
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", cleanup);
    window.addEventListener("pointercancel", cleanup);
  };

  return (
    <aside className="panel media-pool">
      <div className="panel-header">
        <span>素材池 ({assets.length})</span>
        <div className="header-actions">
          <button className="btn-xs" onClick={onAddTextClip} title="在播放头添加文字/字幕片段">
            + 文字
          </button>
          <button className="btn-xs primary" onClick={onImportClick} disabled={importing}>
            {importing ? "探针中…" : "+ 导入媒体"}
          </button>
        </div>
      </div>

      <div className="panel-body">
        {offlineAssetIds.size > 0 && (
          <div className="offline-banner">
            <span>⚠ {offlineAssetIds.size} 个素材离线（文件被移动、改名或删除）</span>
            <button className="btn-xs primary" onClick={onRelinkFromFolder} title="选择文件夹，按内容指纹 / 文件名 + 时长自动找回">
              在文件夹中查找
            </button>
          </div>
        )}
        {assets.length === 0 ? (
          <div className="empty-drop">
            <p>拖拽本地视频 / 音频 / 图片到窗口</p>
            <span>导入后可直接按住素材卡片拖到下方任意轨道与时间点</span>
          </div>
        ) : (
          <ul className="asset-list">
            {assets.map((asset) => (
              <li
                key={asset.id}
                className={`asset-card draggable-asset${offlineAssetIds.has(asset.id) ? " offline" : ""}`}
                onPointerDown={(e) => handleAssetPointerDown(e, asset)}
                onDoubleClick={() => onAddToTimeline(asset)}
                title="按住拖入下方任意轨道与时间点，或双击追加到轨道"
              >
                <div className="asset-top">
                  <span className={`kind-tag ${asset.kind}`}>{asset.kind.toUpperCase()}</span>
                  {offlineAssetIds.has(asset.id) && (
                    <span className="offline-tag" title={`找不到文件：${asset.originalFilePath ?? asset.src}`}>
                      离线
                    </span>
                  )}
                  <strong className="asset-name" title={asset.originalFilePath ?? asset.name}>
                    {asset.name}
                  </strong>
                  <span className="drag-grip" aria-hidden="true">
                    ⋮⋮
                  </span>
                </div>
                <div className="asset-meta">
                  <span>{formatDuration(asset.durationSec)}</span>
                  {asset.width && asset.height && (
                    <span>
                      {asset.width}×{asset.height}
                    </span>
                  )}
                  {asset.fps && <span>{Math.round(asset.fps)}fps</span>}
                  {(() => {
                    const status = proxyStatuses[assetSourcePath(asset)];
                    const badge = proxyBadge(status);
                    if (!badge) return null;
                    return (
                      <span
                        className={`proxy-badge ${status?.state ?? ""}`}
                        title={
                          status?.state === "failed"
                            ? status.error
                            : "剪辑代理（720p 短 GOP）：预览拖动更流畅，导出始终使用原片"
                        }
                      >
                        {badge}
                      </span>
                    );
                  })()}
                </div>
                <div className="asset-actions">
                  {offlineAssetIds.has(asset.id) ? (
                    <button className="btn-xs primary" onClick={() => onRelinkAsset(asset)} title="选择移动 / 改名后的文件">
                      重新链接
                    </button>
                  ) : (
                    <button className="btn-xs primary" onClick={() => onAddToTimeline(asset)}>
                      入轨
                    </button>
                  )}
                  {(asset.kind === "video" || asset.kind === "audio") && (
                    <button
                      className="btn-xs"
                      disabled={transcribingAssetId !== null}
                      onClick={() => onTranscribeAsset(asset)}
                      title="调用本地 whisper.cpp 离线转写并生成字幕轨"
                    >
                      {transcribingAssetId === asset.id ? "转写中…" : "转写字幕"}
                    </button>
                  )}
                  {asset.kind === "video" &&
                    (() => {
                      const state = proxyStatuses[assetSourcePath(asset)]?.state;
                      if (state === "ready") {
                        return (
                          <button className="btn-xs" onClick={() => onDeleteProxy(asset)} title="删除剪辑代理，预览改回原片">
                            删代理
                          </button>
                        );
                      }
                      if (state === "queued" || state === "building") {
                        return (
                          <button className="btn-xs" onClick={() => onCancelProxy(asset)}>
                            取消代理
                          </button>
                        );
                      }
                      return (
                        <button
                          className="btn-xs"
                          onClick={() => onGenerateProxy(asset)}
                          title="生成 720p 短 GOP 剪辑代理：拖动播放头 / 倒放更流畅，导出仍用原片"
                        >
                          生成代理
                        </button>
                      );
                    })()}
                  {asset.originalFilePath && (
                    <button className="btn-xs" onClick={() => onRevealAsset(asset)}>
                      定位
                    </button>
                  )}
                  <button className="btn-xs danger" onClick={() => onRemoveAsset(asset.id)}>
                    移除
                  </button>
                </div>
              </li>
            ))}
          </ul>
        )}
      </div>
    </aside>
  );
});
