import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  findWordMatches,
  selectionToDeletions,
  wordAtFrame,
  wordKey,
  wordRange,
  type TranscriptRowView,
  type TranscriptView,
} from "../editor/transcriptView";

interface TranscriptPanelProps {
  /** 工程文档（引用变化即重新读取逐字稿） */
  docKey: unknown;
  playheadFrame: number;
  fps: number;
  loadView: () => Promise<TranscriptView>;
  onSeek: (frame: number) => void;
  onDeleteWords: (stamp: string, deletions: Array<{ sn: number; words: number[] }>) => Promise<void>;
}

/** 一行逐字稿：只在当前字 / 选中 / 匹配变化时重渲染 */
const TranscriptRow = memo(function TranscriptRow({
  row,
  currentIdx,
  selectedMask,
  matchMask,
  onWordClick,
  currentRef,
}: {
  row: TranscriptRowView;
  currentIdx: number;
  /** 选中字下标，逗号分隔（字符串便于 memo 比较） */
  selectedMask: string;
  matchMask: string;
  onWordClick: (key: string, e: React.MouseEvent) => void;
  currentRef: React.RefObject<HTMLSpanElement | null>;
}) {
  const selected = useMemo(() => new Set(selectedMask ? selectedMask.split(",").map(Number) : []), [selectedMask]);
  const matched = useMemo(() => new Set(matchMask ? matchMask.split(",").map(Number) : []), [matchMask]);
  return (
    <div className="tr-row">
      {row.pauseBeforeMs >= 800 && (
        <span className="tr-pause" title="与上一段之间的停顿">
          ⏸ {(row.pauseBeforeMs / 1000).toFixed(1)}s
        </span>
      )}
      <p>
        {row.speaker && <span className="tr-speaker">{row.speaker}</span>}
        {row.words.map((w, i) => (
          <span
            key={i}
            ref={i === currentIdx ? currentRef : undefined}
            className={`tr-word${i === currentIdx ? " current" : ""}${selected.has(i) ? " selected" : ""}${
              matched.has(i) ? " matched" : ""
            }`}
            onMouseDown={(e) => {
              e.preventDefault();
              onWordClick(wordKey(row.sn, i), e);
            }}
          >
            {w.text}
          </span>
        ))}
      </p>
    </div>
  );
});

/**
 * 逐字稿编辑器：选中文字按 ⌫ 删除 = 剪掉对应画面与声音。
 * 与 AI 剪口播走同一套流程（切点吸附真实静音、交叉淡化、字幕重建、其他轨道联动），可 ⌘Z 撤回。
 */
export const TranscriptPanel = memo(function TranscriptPanel({
  docKey,
  playheadFrame,
  fps,
  loadView,
  onSeek,
  onDeleteWords,
}: TranscriptPanelProps) {
  const [view, setView] = useState<TranscriptView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [selection, setSelection] = useState<Set<string>>(new Set());
  const [anchor, setAnchor] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const currentRef = useRef<HTMLSpanElement | null>(null);
  const loadSeq = useRef(0);

  // 工程变化后（防抖）重新读取逐字稿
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
    }, 400);
    return () => window.clearTimeout(timer);
  }, [docKey, loadView]);

  const currentKey = useMemo(() => wordAtFrame(view, playheadFrame), [view, playheadFrame]);
  useEffect(() => {
    currentRef.current?.scrollIntoView({ block: "nearest" });
  }, [currentKey]);

  const matches = useMemo(() => findWordMatches(view, query), [view, query]);
  const matchedKeys = useMemo(() => new Set(matches.flat()), [matches]);

  const masksBySn = useCallback((keys: Set<string>) => {
    const m = new Map<number, number[]>();
    for (const k of keys) {
      const [sn, i] = k.split(":").map(Number);
      const list = m.get(sn) ?? [];
      list.push(i);
      m.set(sn, list);
    }
    return m;
  }, []);
  const selectedBySn = useMemo(() => masksBySn(selection), [masksBySn, selection]);
  const matchedBySn = useMemo(() => masksBySn(matchedKeys), [masksBySn, matchedKeys]);

  const onWordClick = useCallback(
    (key: string, e: React.MouseEvent) => {
      if (!view) return;
      if (e.shiftKey && anchor) {
        setSelection(new Set(wordRange(view, anchor, key)));
      } else if (e.metaKey || e.ctrlKey) {
        setSelection((prev) => {
          const next = new Set(prev);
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

  const deleteSelection = useCallback(async () => {
    if (!view || selection.size === 0 || busy) return;
    setBusy(true);
    try {
      await onDeleteWords(view.stamp, selectionToDeletions(selection));
      setSelection(new Set());
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }, [busy, onDeleteWords, selection, view]);

  const selectedSec = useMemo(() => {
    if (!view) return 0;
    let frames = 0;
    for (const row of view.rows) {
      row.words.forEach((w, i) => {
        if (selection.has(wordKey(row.sn, i))) frames += w.endFrame - w.startFrame;
      });
    }
    return frames / Math.max(1, fps);
  }, [fps, selection, view]);

  return (
    <div
      className="transcript-panel"
      tabIndex={0}
      onKeyDown={(e) => {
        if ((e.key === "Backspace" || e.key === "Delete") && selection.size > 0) {
          e.preventDefault();
          e.stopPropagation();
          void deleteSelection();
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
          disabled={selection.size === 0 || busy}
          onClick={() => void deleteSelection()}
          title="剪掉选中文字对应的画面与声音（⌫），可 ⌘Z 撤回"
        >
          {busy ? "剪辑中…" : `删除选中${selection.size ? `（${selection.size} 词 · ${selectedSec.toFixed(1)}s）` : ""}`}
        </button>
      </div>

      <div className="tr-body">
        {error && <div className="tr-empty">{error.includes("转写") || error.includes("口播") ? error : `读取逐字稿失败：${error}`}</div>}
        {!error && !view && <div className="tr-empty">{loading ? "读取逐字稿…" : "暂无逐字稿"}</div>}
        {view && view.rows.length === 0 && (
          <div className="tr-empty">主轨素材还没有逐字稿：在素材池点「转写字幕」后，这里可以按文字剪辑。</div>
        )}
        {view?.rows.map((row) => {
          const [csn, ci] = currentKey ? currentKey.split(":").map(Number) : [-1, -1];
          return (
            <TranscriptRow
              key={row.sn}
              row={row}
              currentIdx={csn === row.sn ? ci : -1}
              selectedMask={(selectedBySn.get(row.sn) ?? []).join(",")}
              matchMask={(matchedBySn.get(row.sn) ?? []).join(",")}
              onWordClick={onWordClick}
              currentRef={currentRef}
            />
          );
        })}
      </div>
      <div className="tr-hint">点字跳转 · ⇧ 点击连选 · ⌘ 点击多选 · ⌫ 删除（与 AI 剪辑同样吸附静音、同步字幕）</div>
    </div>
  );
});
