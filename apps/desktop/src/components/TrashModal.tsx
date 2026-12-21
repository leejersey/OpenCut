import { useCallback, useEffect, useState } from "react";
import { desktopBridge, type TrashedProject } from "../bridge";

function formatTime(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString("zh-CN", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" });
}

/** 删除后剩余保留天数 */
function daysLeft(deletedAt: string): number {
  const t = new Date(deletedAt).getTime();
  return Math.max(0, 30 - Math.floor((Date.now() - t) / 86_400_000));
}

interface Props {
  onClose: () => void;
  /** 恢复后打开该工程 */
  onRestored: (id: string) => void;
}

/** 工程回收站：删除的工程保留 30 天，可恢复或彻底删除 */
export function TrashModal({ onClose, onRestored }: Props) {
  const [items, setItems] = useState<TrashedProject[]>([]);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    setItems(await desktopBridge.listTrash());
  }, []);
  useEffect(() => {
    void refresh();
  }, [refresh]);

  const restore = async (p: TrashedProject) => {
    setBusy(p.id);
    try {
      await desktopBridge.restoreProject(p.id);
      onRestored(p.id);
    } catch (err) {
      setError(`恢复失败：${String(err)}`);
    } finally {
      setBusy(null);
    }
  };

  const purge = async (p: TrashedProject) => {
    if (!window.confirm(`彻底删除「${p.name}」（${p.itemCount} 个片段）？\n彻底删除后无法恢复，工程的历史版本也会一起删除。`)) return;
    setBusy(p.id);
    try {
      await desktopBridge.purgeProject(p.id);
      await refresh();
    } catch (err) {
      setError(`删除失败：${String(err)}`);
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal-card trash-modal" onClick={(e) => e.stopPropagation()}>
        <div className="panel-header">
          <span>🗑 回收站</span>
          <button className="btn-xs" onClick={onClose}>
            关闭
          </button>
        </div>
        <div className="trash-body">
          <p className="muted">删除的工程会在这里保留 30 天（连同历史版本），到期后自动彻底清除。</p>
          {error && <div className="model-dl-error">{error}</div>}
          {items.length === 0 ? (
            <div className="trash-empty">回收站是空的</div>
          ) : (
            <ul className="trash-list">
              {items.map((p) => (
                <li key={p.id} className="trash-item">
                  <div className="trash-info">
                    <strong>{p.name}</strong>
                    <span className="muted">
                      {p.itemCount} 个片段 · {p.assetCount} 个素材 · 最后修改 {formatTime(p.updatedAt)} · 删除于 {formatTime(p.deletedAt)}（还剩 {daysLeft(p.deletedAt)} 天）
                    </span>
                  </div>
                  <div className="trash-actions">
                    <button className="btn-xs primary" disabled={busy !== null} onClick={() => void restore(p)}>
                      恢复并打开
                    </button>
                    <button className="btn-xs danger" disabled={busy !== null} onClick={() => void purge(p)}>
                      彻底删除
                    </button>
                  </div>
                </li>
              ))}
            </ul>
          )}
        </div>
      </div>
    </div>
  );
}
