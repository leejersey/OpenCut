import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  findWordMatches,
  moveRow,
  removedKey,
  selectionToEdits,
  transcriptSignature,
  wordAtFrame,
  wordKey,
  wordRange,
  type TranscriptEditPayload,
  type TranscriptRowView,
  type TranscriptView,
} from "../editor/transcriptView";
import type { Timeline } from "../editor/types";
import type { Pacing } from "../bridge";
import { LazyRow, LazyRows } from "./LazyRows";
import { PacingSelect } from "./PacingSelect";

interface TranscriptPanelProps {
  timeline: Timeline;
  playheadFrame: number;
  loadView: () => Promise<TranscriptView>;
  onSeek: (frame: number) => void;
  onApplyEdits: (stamp: string, edits: TranscriptEditPayload) => Promise<void>;
  pacing: Pacing;
  onPacingChange: (pacing: Pacing) => void;
  /** 按松紧偏好压缩整条口播的停顿 */
  onTightenPauses: () => Promise<void>;
}

/** 还没渲染的行大约多高：面板一行约 26 个字、行高约 25px */
function estimateRowPx(row: TranscriptRowView, showRemoved: boolean): number {
  const chars = (ws: Array<{ text: string }>) => ws.reduce((n, w) => n + w.text.length, 0);
  const removed = showRemoved ? (row.removed ?? []).reduce((n, g) => n + chars(g.words), 0) : 0;
  return Math.ceil((chars(row.words) + removed + 2) / 26) * 25 + 10 + (row.pauseBeforeMs >= 800 ? 22 : 0);
}

/** 一行逐字稿：只在当前字 / 选中 / 匹配变化时重渲染 */
const TranscriptRow = memo(function TranscriptRow({
  row,
  currentIdx,
  selectedKeys,
  matchMask,
  showRemoved,
  dragOver,
  onWordClick,
  onRowDragStart,
  currentRef,
}: {
  row: TranscriptRowView;
  currentIdx: number;
  /** 本行选中的键，逗号分隔（字符串便于 memo 比较） */
  selectedKeys: string;
  matchMask: string;
  showRemoved: boolean;
  dragOver: boolean;
  onWordClick: (key: string, e: React.MouseEvent) => void;
  onRowDragStart: (sn: number, e: React.PointerEvent) => void;
  currentRef: React.RefObject<HTMLSpanElement | null>;
}) {
  const selected = useMemo(() => new Set(selectedKeys ? selectedKeys.split(",") : []), [selectedKeys]);
  const matched = useMemo(() => new Set(matchMask ? matchMask.split(",").map(Number) : []), [matchMask]);
  const gapAt = (after: number) =>
    showRemoved
      ? (row.removed ?? [])
          .filter((g) => g.afterIndex === after)
          .flatMap((g) =>
            g.words.map((w) => {
              const key = removedKey(row.sn, after, w);
              return (
                <span
                  key={key}
                  className={`tr-word tr-removed${selected.has(key) ? " selected" : ""}`}
                  title="已剪掉的原文：选中后点「恢复」放回成片"
                  onMouseDown={(e) => {
                    e.preventDefault();
                    onWordClick(key, e);
                  }}
                >
                  {w.text}
                </span>
              );
            })
          )
      : null;
  return (
    <div
      className={`tr-row${dragOver ? " drag-over" : ""}`}
      data-sn={row.sn}
    >
      {row.pauseBeforeMs >= 800 && (
        <span className="tr-pause" title="与上一段之间的停顿">
          ⏸ {(row.pauseBeforeMs / 1000).toFixed(1)}s
        </span>
      )}
      <p>
        <span className="tr-grip" onPointerDown={(e) => onRowDragStart(row.sn, e)} title="拖动调整段落顺序">
          ⋮⋮
        </span>
        {row.speaker && <span className="tr-speaker">{row.speaker}</span>}
        {gapAt(-1)}
        {row.words.map((w, i) => (
          <span key={i}>
            <span
              ref={i === currentIdx ? currentRef : undefined}
              className={`tr-word${i === currentIdx ? " current" : ""}${selected.has(wordKey(row.sn, i)) ? " selected" : ""}${
                matched.has(i) ? " matched" : ""
              }`}
              onMouseDown={(e) => {
                e.preventDefault();
                onWordClick(wordKey(row.sn, i), e);
              }}
            >
              {w.text}
            </span>
            {gapAt(i)}
          </span>
        ))}
      </p>
    </div>
  );
});

/**
 * 逐字稿编辑器：选中文字按 ⌫ 删除 = 剪掉对应画面与声音；已剪掉的原文以灰色显示，可选中恢复；拖动 ⋮⋮ 调整段落顺序。
 * 与 AI 剪口播走同一套流程（切点吸附真实静音、交叉淡化、字幕重建、其他轨道联动），可 ⌘Z 撤回。
 */
export const TranscriptPanel = memo(function TranscriptPanel({
  timeline,
  playheadFrame,
  loadView,
  onSeek,
  onApplyEdits,
  pacing,
  onPacingChange,
  onTightenPauses,
}: TranscriptPanelProps) {
  const [view, setView] = useState<TranscriptView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [selection, setSelection] = useState<Set<string>>(new Set());
  const [anchor, setAnchor] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [showRemoved, setShowRemoved] = useState(true);
  const [dragOverSn, setDragOverSn] = useState<number | null>(null);
  const [reloadTick, setReloadTick] = useState(0);
  const currentRef = useRef<HTMLSpanElement | null>(null);
  const loadSeq = useRef(0);
  const fps = Math.max(1, timeline.fps);

  // 只有口播轨内容（或字幕条数）变化时才重新读取逐字稿；只改画面 / 调色等不触发落盘刷新
  const signature = useMemo(() => transcriptSignature(timeline, view?.trackId ?? null), [timeline, view?.trackId]);
  useEffect(() => {
    const seq = ++loadSeq.current;
    const timer = window.setTimeout(() => {
      setLoading(true);
      loadView()
        .then((v) => {
          if (seq !== loadSeq.current) return;
          setView(v);
          setError(null);
          setSelection(new Set());
        })
        .catch((e) => {
          if (seq !== loadSeq.current) return;
          setView(null);
          setError(String(e));
        })
        .finally(() => {
          if (seq === loadSeq.current) setLoading(false);
        });
    }, 300);
    return () => window.clearTimeout(timer);
    // loadView 随文档变化，刷新时机只看签名
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [signature, reloadTick]);

  const currentKey = useMemo(() => wordAtFrame(view, playheadFrame), [view, playheadFrame]);
  useEffect(() => {
    currentRef.current?.scrollIntoView({ block: "nearest" });
  }, [currentKey]);

  const matches = useMemo(() => findWordMatches(view, query), [view, query]);
  const matchedKeys = useMemo(() => new Set(matches.flat()), [matches]);
  const matchedBySn = useMemo(() => {
    const m = new Map<number, number[]>();
    for (const k of matchedKeys) {
      const [sn, i] = k.split(":").map(Number);
      m.set(sn, [...(m.get(sn) ?? []), i]);
    }
    return m;
  }, [matchedKeys]);
  const selectedBySn = useMemo(() => {
    const m = new Map<number, string[]>();
    for (const k of selection) {
      const sn = k.startsWith("r|") ? Number(k.split("|")[1]) : Number(k.split(":")[0]);
      m.set(sn, [...(m.get(sn) ?? []), k]);
    }
    return m;
  }, [selection]);

  const onWordClick = useCallback(
    (key: string, e: React.MouseEvent) => {
      if (!view) return;
      const isRemoved = key.startsWith("r|");
      if (e.shiftKey && anchor && !isRemoved && !anchor.startsWith("r|")) {
        setSelection(new Set(wordRange(view, anchor, key)));
      } else if (e.metaKey || e.ctrlKey || isRemoved) {
        // 被剪掉的字点一下就加入 / 移出选择（方便挑几个词恢复）
        setSelection((prev) => {
          const next = new Set(isRemoved && !(e.metaKey || e.ctrlKey) ? Array.from(prev).filter((k) => k.startsWith("r|")) : prev);
          if (next.has(key)) next.delete(key);
          else next.add(key);
          return next;
        });
        setAnchor(key);
      } else {
        setSelection(new Set([key]));
        setAnchor(key);
        const [sn, i] = key.split(":").map(Number);
        const w = view.rows.find((r) => r.sn === sn)?.words[i];
        if (w) onSeek(w.startFrame);
      }
    },
    [anchor, onSeek, view]
  );

  const apply = useCallback(
    async (edits: TranscriptEditPayload) => {
      if (!view || busy) return;
      setBusy(true);
      try {
        await onApplyEdits(view.stamp, edits);
        setSelection(new Set());
      } catch (e) {
        setError(String(e));
      } finally {
        setBusy(false);
      }
    },
    [busy, onApplyEdits, view]
  );

  const tighten = useCallback(async () => {
    if (busy) return;
    setBusy(true);
    try {
      await onTightenPauses();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }, [busy, onTightenPauses]);

  const counts = useMemo(() => {
    let kept = 0;
    let removed = 0;
    let frames = 0;
    for (const k of selection) {
      if (k.startsWith("r|")) {
        removed += 1;
        continue;
      }
      kept += 1;
      const [sn, i] = k.split(":").map(Number);
      const w = view?.rows.find((r) => r.sn === sn)?.words[i];
      if (w) frames += w.endFrame - w.startFrame;
    }
    return { kept, removed, sec: frames / fps };
  }, [fps, selection, view]);

  // 拖动段落：不用网页自带的拖放，Windows 上它会被「拖文件进窗口导入」占用
  const startRowDrag = useCallback(
    (sn: number, e: React.PointerEvent) => {
      if (e.button !== 0 || !view) return;
      e.preventDefault();
      const list = e.currentTarget.closest<HTMLElement>(".tr-body");
      let { clientX: x, clientY: y } = e;
      let target: number | null = null;
      let raf = 0;
      const tick = () => {
        const box = list?.getBoundingClientRect();
        // 靠近上下边缘时自动滚动
        if (list && box) list.scrollTop += y < box.top + 32 ? -8 : y > box.bottom - 32 ? 8 : 0;
        const over = document.elementFromPoint(x, y)?.closest<HTMLElement>(".tr-row")?.dataset.sn;
        target = over === undefined || Number(over) === sn ? null : Number(over);
        setDragOverSn(target);
        raf = requestAnimationFrame(tick);
      };
      const stop = new AbortController();
      const finish = (drop: boolean) => {
        stop.abort();
        cancelAnimationFrame(raf);
        document.body.style.cursor = "";
        setDragOverSn(null);
        if (drop && target !== null) void apply({ deletions: [], restores: [], order: moveRow(view.rows.map((r) => r.sn), sn, target) });
      };
      const on = { signal: stop.signal };
      window.addEventListener("pointermove", (m) => ({ clientX: x, clientY: y } = m), on);
      window.addEventListener("pointerup", () => finish(true), on);
      window.addEventListener("pointercancel", () => finish(false), on);
      window.addEventListener("blur", () => finish(false), on);
      document.body.style.cursor = "grabbing";
      raf = requestAnimationFrame(tick);
    },
    [apply, view]
  );

  return (
    <div
      className="transcript-panel"
      tabIndex={0}
      onKeyDown={(e) => {
        if ((e.key === "Backspace" || e.key === "Delete") && counts.kept > 0) {
          e.preventDefault();
          e.stopPropagation();
          void apply(selectionToEdits(Array.from(selection).filter((k) => !k.startsWith("r|"))));
        } else if (e.key === "Escape") {
          setSelection(new Set());
        }
      }}
    >
      <div className="tr-toolbar">
        <input
          className="tr-search"
          placeholder="搜索逐字稿（如「嗯」「然后」）"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => e.stopPropagation()}
        />
        {query && <span className="tr-count">{matches.length} 处</span>}
        {matches.length > 0 && (
          <button className="btn-xs" onClick={() => setSelection(new Set(matchedKeys))} title="选中全部匹配，再按 ⌫ 一起删">
            全选匹配
          </button>
        )}
        <button
          className="btn-xs danger"
          disabled={counts.kept === 0 || busy}
          onClick={() => void apply(selectionToEdits(Array.from(selection).filter((k) => !k.startsWith("r|"))))}
          title="剪掉选中文字对应的画面与声音（⌫），可 ⌘Z 撤回"
        >
          {busy ? "剪辑中…" : `删除${counts.kept ? `（${counts.kept} 词 · ${counts.sec.toFixed(1)}s）` : ""}`}
        </button>
        <button
          className="btn-xs primary"
          disabled={counts.removed === 0 || busy}
          onClick={() => void apply(selectionToEdits(Array.from(selection).filter((k) => k.startsWith("r|"))))}
          title="把选中的已剪掉原文放回成片"
        >
          恢复{counts.removed ? `（${counts.removed} 词）` : ""}
        </button>
        <PacingSelect value={pacing} disabled={busy} onChange={onPacingChange} />
        <button
          className="btn-xs"
          disabled={!view || view.rows.length === 0 || busy}
          onClick={() => void tighten()}
          title="按左边的松紧压缩整条口播的停顿、换气与空白，不删任何台词；字幕和其他轨道跟着对齐，可 ⌘Z 撤回"
        >
          收紧停顿
        </button>
        <label className="tr-toggle" title="显示已剪掉的原文（灰色），可选中后恢复">
          <input type="checkbox" checked={showRemoved} onChange={(e) => setShowRemoved(e.target.checked)} />
          已剪内容
        </label>
        <button className="btn-xs" onClick={() => setReloadTick((t) => t + 1)} title="重新读取逐字稿（转写完成后）">
          刷新
        </button>
      </div>

      <LazyRows className="tr-body">
        {error && <div className="tr-empty">{error.includes("转写") || error.includes("口播") ? error : `读取逐字稿失败：${error}`}</div>}
        {!error && !view && <div className="tr-empty">{loading ? "读取逐字稿…" : "暂无逐字稿"}</div>}
        {view && view.rows.length === 0 && (
          <div className="tr-empty">主轨素材还没有逐字稿：在素材池点「转写字幕」后，这里可以按文字剪辑。</div>
        )}
        {view?.rows.map((row) => {
          const [csn, ci] = currentKey ? currentKey.split(":").map(Number) : [-1, -1];
          return (
            <LazyRow key={row.sn} estimatePx={estimateRowPx(row, showRemoved)} force={csn === row.sn}>
              <TranscriptRow
                row={row}
                currentIdx={csn === row.sn ? ci : -1}
                selectedKeys={(selectedBySn.get(row.sn) ?? []).join(",")}
                matchMask={(matchedBySn.get(row.sn) ?? []).join(",")}
                showRemoved={showRemoved}
                dragOver={dragOverSn === row.sn}
                onWordClick={onWordClick}
                onRowDragStart={startRowDrag}
                currentRef={currentRef}
              />
            </LazyRow>
          );
        })}
      </LazyRows>
      <div className="tr-hint">点字跳转 · ⇧ 连选 · ⌘ 多选 · ⌫ 删除 · 点灰色原文选中后「恢复」· 拖 ⋮⋮ 调整段落顺序</div>
    </div>
  );
});
