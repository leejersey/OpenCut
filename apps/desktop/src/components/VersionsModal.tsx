import { useCallback, useEffect, useState } from "react";
import { formatDuration, relativeTime, snapshotTitle, type SnapshotInfo } from "../editor/versions";

interface VersionsModalProps {
  projectId: string;
  list: (projectId: string) => Promise<SnapshotInfo[]>;
  /** 存一个手动版本（调用方负责先落盘） */
  create: (label: string) => Promise<void>;
  restore: (snapshot: SnapshotInfo) => Promise<void>;
  rename: (id: number, label: string) => Promise<void>;
  remove: (id: number) => Promise<void>;
  onClose: () => void;
}

/** 历史版本：自动 / 手动 / 工具修改前 / 恢复前的工程快照，可恢复（恢复后可 ⌘Z 撤回） */
export function VersionsModal({ projectId, list, create, restore, rename, remove, onClose }: VersionsModalProps) {
  const [items, setItems] = useState<SnapshotInfo[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [label, setLabel] = useState("");
  const [busy, setBusy] = useState(false);
  const [editing, setEditing] = useState<{ id: number; label: string } | null>(null);

  const reload = useCallback(() => {
    list(projectId)
      .then((v) => {
        setItems(v);
        setError(null);
      })
      .catch((e) => setError(String(e)));
  }, [list, projectId]);
  useEffect(reload, [reload]);

  const run = async (fn: () => Promise<void>) => {
    setBusy(true);
    try {
      await fn();
      reload();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="modal-card versions-modal" onClick={(e) => e.stopPropagation()}>
        <div className="panel-header">
          <span>历史版本</span>
          <button className="btn-xs" onClick={onClose}>
            关闭
          </button>
        </div>
        <div className="versions-create">
          <input
            className="tr-search"
            placeholder="版本名称（可选，如「粗剪完成」）"
            value={label}
            onChange={(e) => setLabel(e.target.value)}
            onKeyDown={(e) => {
              e.stopPropagation();
              if (e.key === "Enter") void run(async () => { await create(label); setLabel(""); });
            }}
          />
          <button className="btn-xs primary" disabled={busy} onClick={() => void run(async () => { await create(label); setLabel(""); })}>
            存一个版本
          </button>
        </div>
        <p className="muted small-hint versions-hint">
          每 5 分钟、AI / 工具修改前、恢复旧版本前都会自动存一个版本（自动版本保留最近 60 个，手动版本一直保留）。
        </p>
        {error && <div className="cap-error cap-error-bar">{error}</div>}
        <div className="versions-list">
          {items === null && <div className="tr-empty">读取中…</div>}
          {items?.length === 0 && <div className="tr-empty">还没有历史版本：编辑一会儿或点「存一个版本」。</div>}
          {items?.map((s) => (
            <div key={s.id} className={`version-row ${s.reason}`}>
              <div className="version-main">
                {editing?.id === s.id ? (
                  <input
                    className="tr-search"
                    autoFocus
                    value={editing.label}
                    onChange={(e) => setEditing({ id: s.id, label: e.target.value })}
                    onKeyDown={(e) => {
                      e.stopPropagation();
                      if (e.key === "Enter") void run(async () => { await rename(s.id, editing.label); setEditing(null); });
                      if (e.key === "Escape") setEditing(null);
                    }}
                    onBlur={() => setEditing(null)}
                  />
                ) : (
                  <strong className="version-title">{snapshotTitle(s)}</strong>
                )}
                <span className="version-meta">
                  {relativeTime(s.createdAt)} · {formatDuration(s.durationSec)} · {s.itemCount} 个片段
                </span>
              </div>
              <div className="version-actions">
                <button
                  className="btn-xs primary"
                  disabled={busy}
                  onClick={() => void run(() => restore(s))}
                  title="恢复到这个版本（会先自动保存当前状态，也可 ⌘Z 撤回）"
                >
                  恢复
                </button>
                <button className="btn-xs" disabled={busy} onClick={() => setEditing({ id: s.id, label: s.label ?? "" })} title="命名后变为手动版本，不会被自动清理">
                  命名
                </button>
                <button className="btn-xs danger" disabled={busy} onClick={() => void run(() => remove(s.id))}>
                  删除
                </button>
              </div>
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
