import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { desktopBridge, isTauriRuntime, type AsrModelInfo, type ModelDownloadProgress } from "../bridge";

const SOURCE_KEY = "opencut:model-download-source";

function formatBytes(n: number): string {
  if (n >= 1024 ** 3) return `${(n / 1024 ** 3).toFixed(2)} GB`;
  if (n >= 1024 ** 2) return `${(n / 1024 ** 2).toFixed(0)} MB`;
  return `${Math.max(1, Math.round(n / 1024))} KB`;
}

interface Props {
  /** 下载完成（kind = asr 时可自动选中该模型） */
  onDownloaded: (model: AsrModelInfo) => void;
}

/** 语音模型一键下载：推荐清单、下载源切换、进度 / 速度 / 取消、断点续传与校验 */
export function AsrModelDownloads({ onDownloaded }: Props) {
  const [models, setModels] = useState<AsrModelInfo[]>([]);
  const [source, setSource] = useState<"hf" | "mirror">(() =>
    localStorage.getItem(SOURCE_KEY) === "mirror" ? "mirror" : "hf"
  );
  const [progress, setProgress] = useState<Record<string, ModelDownloadProgress>>({});
  const [errors, setErrors] = useState<Record<string, string>>({});
  const speedRef = useRef<Record<string, { at: number; bytes: number; bps: number }>>({});
  const [, force] = useState(0);

  const refresh = useCallback(async () => {
    setModels(await desktopBridge.listAsrModels());
  }, []);

  useEffect(() => {
    void refresh();
    if (!isTauriRuntime()) return;
    let unlisten: (() => void) | null = null;
    listen<ModelDownloadProgress>("model-download-progress", (e) => {
      const p = e.payload;
      // 下载速度：按最近一次采样平滑
      const now = Date.now();
      const prev = speedRef.current[p.id];
      if (p.phase === "downloading") {
        if (prev && now > prev.at) {
          const inst = ((p.received - prev.bytes) * 1000) / (now - prev.at);
          speedRef.current[p.id] = { at: now, bytes: p.received, bps: prev.bps ? prev.bps * 0.7 + inst * 0.3 : inst };
        } else {
          speedRef.current[p.id] = { at: now, bytes: p.received, bps: 0 };
        }
      }
      setProgress((m) => ({ ...m, [p.id]: p }));
      force((x) => x + 1);
    })
      .then((fn) => {
        unlisten = fn;
      })
      .catch(() => {});
    return () => unlisten?.();
  }, [refresh]);

  const busy = (id: string) => {
    const ph = progress[id]?.phase;
    return ph === "probing" || ph === "downloading" || ph === "verifying";
  };

  const download = useCallback(
    async (m: AsrModelInfo) => {
      setErrors((e) => ({ ...e, [m.id]: "" }));
      delete speedRef.current[m.id];
      try {
        await desktopBridge.downloadAsrModel(m.id, source);
        const list = await desktopBridge.listAsrModels();
        setModels(list);
        const done = list.find((x) => x.id === m.id);
        if (done) onDownloaded(done);
        return true;
      } catch (err) {
        const msg = String(err);
        if (!msg.includes("已取消")) setErrors((e) => ({ ...e, [m.id]: msg }));
        await refresh();
        return false;
      }
    },
    [onDownloaded, refresh, source]
  );

  /** 一键下载推荐组合（识别模型 + VAD），先下小的 VAD */
  const downloadRecommended = async () => {
    const wanted = models.filter((m) => m.recommended && !m.downloaded).sort((a, b) => a.sizeMb - b.sizeMb);
    for (const m of wanted) {
      if (!(await download(m))) break;
    }
  };

  const changeSource = (s: "hf" | "mirror") => {
    setSource(s);
    localStorage.setItem(SOURCE_KEY, s);
  };

  const missingRecommended = models.filter((m) => m.recommended && !m.downloaded);
  const anyBusy = models.some((m) => busy(m.id));

  return (
    <div className="model-dl">
      <div className="model-dl-head">
        <strong>下载语音模型</strong>
        <label className="model-dl-source">
          下载源
          <select className="project-select" value={source} onChange={(e) => changeSource(e.target.value as "hf" | "mirror")} disabled={anyBusy}>
            <option value="hf">Hugging Face（官方）</option>
            <option value="mirror">hf-mirror（国内镜像，更快）</option>
          </select>
        </label>
        {missingRecommended.length > 0 && (
          <button type="button" className="btn-xs primary" disabled={anyBusy} onClick={() => void downloadRecommended()}>
            一键下载推荐（约 {missingRecommended.reduce((s, m) => s + m.sizeMb, 0)} MB）
          </button>
        )}
      </div>
      <ul className="model-dl-list">
        {models.map((m) => {
          const p = progress[m.id];
          const isBusy = busy(m.id);
          const total = p?.total ?? m.sizeMb * 1024 * 1024;
          const received = isBusy ? p?.received ?? 0 : m.partialBytes;
          const pct = total > 0 ? Math.min(100, (received / total) * 100) : 0;
          const bps = speedRef.current[m.id]?.bps ?? 0;
          const etaSec = bps > 0 && p?.total ? Math.max(0, (p.total - received) / bps) : null;
          return (
            <li key={m.id} className={`model-dl-item ${m.downloaded ? "done" : ""}`}>
              <div className="model-dl-info">
                <div className="model-dl-title">
                  {m.label}
                  {m.recommended && <span className="model-dl-badge">推荐</span>}
                  <span className="model-dl-size">{m.sizeMb >= 1 ? `${m.sizeMb} MB` : "<1 MB"}</span>
                </div>
                <div className="model-dl-desc">{m.description}</div>
                {isBusy && (
                  <div className="model-dl-progress">
                    <div className="model-dl-bar">
                      <div className="model-dl-fill" style={{ width: `${pct}%` }} />
                    </div>
                    <span className="mono">
                      {p?.phase === "probing"
                        ? "连接中…"
                        : p?.phase === "verifying"
                          ? "校验文件…"
                          : `${pct.toFixed(0)}% · ${formatBytes(received)} / ${formatBytes(total)}${bps > 0 ? ` · ${formatBytes(bps)}/s` : ""}${etaSec !== null ? ` · 剩余 ${etaSec >= 60 ? `${Math.ceil(etaSec / 60)} 分钟` : `${Math.ceil(etaSec)} 秒`}` : ""}`}
                    </span>
                  </div>
                )}
                {!isBusy && !m.downloaded && m.partialBytes > 0 && (
                  <div className="model-dl-desc">已下载 {formatBytes(m.partialBytes)}，继续下载会从断点接着下</div>
                )}
                {errors[m.id] && <div className="model-dl-error">{errors[m.id]}</div>}
              </div>
              <div className="model-dl-action">
                {m.downloaded ? (
                  <span className="model-dl-ok">✓ 已下载</span>
                ) : isBusy ? (
                  <button type="button" className="btn-xs" onClick={() => void desktopBridge.cancelAsrModelDownload(m.id)}>
                    取消
                  </button>
                ) : (
                  <button type="button" className="btn-xs" disabled={anyBusy} onClick={() => void download(m)}>
                    {m.partialBytes > 0 ? "继续下载" : "下载"}
                  </button>
                )}
              </div>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
