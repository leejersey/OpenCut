import { convertFileSrc } from "@tauri-apps/api/core";
import { memo, useEffect, useRef, useState } from "react";
import { desktopBridge, isTauriRuntime, resolvePlayableMediaUrl } from "../bridge";
import type { MediaAsset } from "../editor/types";
import { assetSourcePath, proxyBadge, type ProxyStatus } from "../editor/proxies";
import {
  IconCaptions,
  IconFilm,
  IconFolder,
  IconGrid,
  IconImage,
  IconList,
  IconMore,
  IconMusic,
  IconPlus,
  IconTrash,
  IconType,
  IconUpload,
} from "./Icons";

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
  if (!sec || !Number.isFinite(sec)) return "--:--";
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
  const [viewMode, setViewMode] = useState<"grid" | "list">(() =>
    localStorage.getItem("opencut.mediaView") === "list" ? "list" : "grid"
  );
  const [thumbs, setThumbs] = useState<Record<string, string>>({});
  const requestedThumbsRef = useRef<Map<string, string>>(new Map());
  const mountedRef = useRef(true);
  const [openMenuId, setOpenMenuId] = useState<string | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    try {
      localStorage.setItem("opencut.mediaView", viewMode);
    } catch {
      // ignore
    }
  }, [viewMode]);

  useEffect(() => {
    if (!openMenuId) return;
    const onDown = (e: PointerEvent) => {
      if (!(e.target as HTMLElement)?.closest(".asset-menu-wrap")) {
        setOpenMenuId(null);
      }
    };
    window.addEventListener("pointerdown", onDown);
    return () => window.removeEventListener("pointerdown", onDown);
  }, [openMenuId]);

  // 异步懒加载视频封面微缩图（不因 assets/offlineAssetIds 刷新或 StrictMode 重跑而丢弃在途响应）
  useEffect(() => {
    if (!isTauriRuntime()) return;
    for (const asset of assets) {
      if (asset.kind !== "video" || offlineAssetIds.has(asset.id)) continue;
      const rawPath = asset.originalFilePath || asset.src;
      if (!rawPath || rawPath.startsWith("http://") || rawPath.startsWith("https://")) continue;
      if (requestedThumbsRef.current.get(asset.id) === rawPath) continue;
      requestedThumbsRef.current.set(asset.id, rawPath);
      const assetId = asset.id;
      desktopBridge
        .getAssetThumbnail(rawPath)
        .then((thumbPath) => {
          if (!mountedRef.current || !thumbPath) {
            requestedThumbsRef.current.delete(assetId);
            return;
          }
          const url = thumbPath.startsWith("data:") ? thumbPath : convertFileSrc(thumbPath);
          setThumbs((prev) => ({ ...prev, [assetId]: url }));
        })
        .catch(() => {
          requestedThumbsRef.current.delete(assetId);
        });
    }
  }, [assets, offlineAssetIds]);

  const handleAssetPointerDown = (e: React.PointerEvent, asset: MediaAsset) => {
    if (e.button !== 0) return;
    const target = e.target as HTMLElement;
    if (target.closest("button") || target.closest(".popover-menu")) return;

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

  const renderAssetMenu = (asset: MediaAsset) => {
    const state = proxyStatuses[assetSourcePath(asset)]?.state;
    return (
      <div className="asset-menu-wrap">
        <button
          className={`btn-icon btn-icon-sm ${openMenuId === asset.id ? "active" : ""}`}
          onClick={(e) => {
            e.stopPropagation();
            setOpenMenuId((cur) => (cur === asset.id ? null : asset.id));
          }}
          title="更多操作"
          aria-label="更多操作"
        >
          <IconMore size={13} />
        </button>
        {openMenuId === asset.id && (
          <div className="popover-menu popover-right">
            {(asset.kind === "video" || asset.kind === "audio") && (
              <button
                disabled={transcribingAssetId !== null}
                onClick={() => {
                  setOpenMenuId(null);
                  onTranscribeAsset(asset);
                }}
              >
                <IconCaptions size={13} />
                <span>{transcribingAssetId === asset.id ? "转写中…" : "语音转写字幕"}</span>
              </button>
            )}
            {asset.kind === "video" && state === "ready" && (
              <button
                onClick={() => {
                  setOpenMenuId(null);
                  onDeleteProxy(asset);
                }}
              >
                <span>删除剪辑代理</span>
              </button>
            )}
            {asset.kind === "video" && (state === "queued" || state === "building") && (
              <button
                onClick={() => {
                  setOpenMenuId(null);
                  onCancelProxy(asset);
                }}
              >
                <span>取消代理生成</span>
              </button>
            )}
            {asset.kind === "video" && state !== "ready" && state !== "queued" && state !== "building" && (
              <button
                onClick={() => {
                  setOpenMenuId(null);
                  onGenerateProxy(asset);
                }}
              >
                <span>生成 720p 剪辑代理</span>
              </button>
            )}
            {asset.originalFilePath && (
              <button
                onClick={() => {
                  setOpenMenuId(null);
                  onRevealAsset(asset);
                }}
              >
                <IconFolder size={13} />
                <span>在访达中定位</span>
              </button>
            )}
            <div className="popover-divider" />
            <button
              className="danger"
              onClick={() => {
                setOpenMenuId(null);
                onRemoveAsset(asset.id);
              }}
            >
              <IconTrash size={13} />
              <span>从素材库移除</span>
            </button>
          </div>
        )}
      </div>
    );
  };

  return (
    <aside className="panel media-pool">
      <div className="panel-header">
        <span className="panel-title-with-count">
          <span>素材</span>
          <span className="count-badge">{assets.length}</span>
        </span>
        <div className="header-actions">
          <button
            className="btn-icon"
            onClick={() => setViewMode((v) => (v === "grid" ? "list" : "grid"))}
            title={viewMode === "grid" ? "切换紧凑列表视图" : "切换封面画廊视图"}
            aria-label="切换视图"
          >
            {viewMode === "grid" ? <IconList size={14} /> : <IconGrid size={14} />}
          </button>
          <button
            className="btn-icon"
            onClick={onAddTextClip}
            title="在播放头添加文字片段"
            aria-label="添加文字"
          >
            <IconType size={14} />
          </button>
          <button
            className="btn-pill btn-pill-bright"
            onClick={onImportClick}
            disabled={importing}
            title="导入本地视频 / 音频 / 图片 (⌘I)"
          >
            <IconPlus size={12} />
            <span>{importing ? "导入中…" : "导入"}</span>
          </button>
        </div>
      </div>

      <div className="panel-body">
        {offlineAssetIds.size > 0 && (
          <div className="offline-banner">
            <span>{offlineAssetIds.size} 个素材离线</span>
            <button
              className="btn-pill active"
              onClick={onRelinkFromFolder}
              title="选择文件夹自动找回移动或改名的原文件"
            >
              批量找回
            </button>
          </div>
        )}
        {assets.length === 0 ? (
          <div className="empty-drop" onClick={onImportClick} role="button" tabIndex={0}>
            <div className="empty-drop-icon">
              <IconUpload size={20} />
            </div>
            <p>拖入或点击导入素材</p>
            <span>支持 MP4 / MKV / MOV / WAV / PNG，拖入即可直拖上轨</span>
          </div>
        ) : viewMode === "grid" ? (
          <ul className="asset-grid">
            {assets.map((asset) => {
              const isOffline = offlineAssetIds.has(asset.id);
              const status = proxyStatuses[assetSourcePath(asset)];
              const badge = proxyBadge(status);
              const thumbUrl =
                asset.kind === "image"
                  ? resolvePlayableMediaUrl(asset)
                  : thumbs[asset.id] || null;
              return (
                <li
                  key={asset.id}
                  className={`asset-tile draggable-asset${isOffline ? " offline" : ""}`}
                  onPointerDown={(e) => handleAssetPointerDown(e, asset)}
                  onDoubleClick={() => onAddToTimeline(asset)}
                  title="按住拖入时间轴任意轨道，或双击直接入轨"
                >
                  <div className="asset-thumb-box">
                    {thumbUrl ? (
                      <img
                        src={thumbUrl}
                        alt={asset.name}
                        className="asset-thumb-img"
                        draggable={false}
                        onError={() => {
                          setThumbs((prev) => {
                            if (!(asset.id in prev)) return prev;
                            const next = { ...prev };
                            delete next[asset.id];
                            return next;
                          });
                        }}
                      />
                    ) : (
                      <div className={`asset-thumb-placeholder ${asset.kind}`}>
                        {asset.kind === "audio" ? (
                          <IconMusic size={20} />
                        ) : asset.kind === "image" ? (
                          <IconImage size={20} />
                        ) : (
                          <IconFilm size={20} />
                        )}
                      </div>
                    )}
                    <span className="asset-dur-badge mono">{formatDuration(asset.durationSec)}</span>
                    {isOffline ? (
                      <span className="asset-corner-tag offline">离线</span>
                    ) : badge ? (
                      <span className={`asset-corner-tag proxy ${status?.state ?? ""}`}>{badge}</span>
                    ) : null}
                    <div className="asset-tile-overlay">
                      {isOffline ? (
                        <button
                          className="tile-quick-btn primary"
                          onClick={(e) => {
                            e.stopPropagation();
                            onRelinkAsset(asset);
                          }}
                        >
                          重新链接
                        </button>
                      ) : (
                        <button
                          className="tile-quick-btn primary"
                          onClick={(e) => {
                            e.stopPropagation();
                            onAddToTimeline(asset);
                          }}
                          title="添加到时间轴"
                        >
                          <IconPlus size={12} />
                          <span>入轨</span>
                        </button>
                      )}
                      {(asset.kind === "video" || asset.kind === "audio") && !isOffline && (
                        <button
                          className="tile-quick-btn"
                          disabled={transcribingAssetId !== null}
                          onClick={(e) => {
                            e.stopPropagation();
                            onTranscribeAsset(asset);
                          }}
                          title="语音转写字幕"
                        >
                          <IconCaptions size={12} />
                        </button>
                      )}
                    </div>
                  </div>
                  <div className="asset-tile-foot">
                    <span className="asset-tile-name" title={asset.originalFilePath ?? asset.name}>
                      {asset.name}
                    </span>
                    {renderAssetMenu(asset)}
                  </div>
                </li>
              );
            })}
          </ul>
        ) : (
          <ul className="asset-list">
            {assets.map((asset) => {
              const isOffline = offlineAssetIds.has(asset.id);
              const status = proxyStatuses[assetSourcePath(asset)];
              const badge = proxyBadge(status);
              const thumbUrl =
                asset.kind === "image"
                  ? resolvePlayableMediaUrl(asset)
                  : thumbs[asset.id] || null;
              return (
                <li
                  key={asset.id}
                  className={`asset-row draggable-asset${isOffline ? " offline" : ""}`}
                  onPointerDown={(e) => handleAssetPointerDown(e, asset)}
                  onDoubleClick={() => onAddToTimeline(asset)}
                  title="按住拖入下方任意轨道与时间点，或双击追加到轨道"
                >
                  {thumbUrl ? (
                    <span className="asset-row-thumb">
                      <img src={thumbUrl} alt={asset.name} draggable={false} />
                    </span>
                  ) : (
                    <span className={`asset-row-icon ${asset.kind}`}>
                      {asset.kind === "audio" ? (
                        <IconMusic size={14} />
                      ) : asset.kind === "image" ? (
                        <IconImage size={14} />
                      ) : (
                        <IconFilm size={14} />
                      )}
                    </span>
                  )}
                  <div className="asset-row-info">
                    <strong className="asset-name" title={asset.originalFilePath ?? asset.name}>
                      {asset.name}
                    </strong>
                    <div className="asset-meta mono">
                      <span>{formatDuration(asset.durationSec)}</span>
                      {asset.width && asset.height && (
                        <span>
                          {asset.width}×{asset.height}
                        </span>
                      )}
                      {asset.fps && <span>{Math.round(asset.fps)}fps</span>}
                      {isOffline && <span className="offline-tag">离线</span>}
                      {badge && <span className={`proxy-badge ${status?.state ?? ""}`}>{badge}</span>}
                    </div>
                  </div>
                  <div className="asset-row-actions">
                    {isOffline ? (
                      <button className="btn-pill active" onClick={() => onRelinkAsset(asset)}>
                        链接
                      </button>
                    ) : (
                      <button
                        className="btn-icon btn-icon-sm"
                        onClick={() => onAddToTimeline(asset)}
                        title="入轨"
                      >
                        <IconPlus size={13} />
                      </button>
                    )}
                    {renderAssetMenu(asset)}
                  </div>
                </li>
              );
            })}
          </ul>
        )}
      </div>
    </aside>
  );
});
