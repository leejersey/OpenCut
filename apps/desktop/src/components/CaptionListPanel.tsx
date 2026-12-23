import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  buildFindPattern,
  captionAtFrame,
  captionItems,
  captionMatches,
  clampCaptionTiming,
  joinCaptionText,
  parseTimeInput,
  replaceInCaptions,
  splitCaptionText,
} from "../editor/transcriptView";
import { LazyRow, LazyRows } from "./LazyRows";
import { formatTimecode, type Timeline, type TimelineItem } from "../editor/types";

interface CaptionListPanelProps {
  timeline: Timeline;
  playheadFrame: number;
  onSeek: (frame: number) => void;
  onUpdateText: (itemId: string, text: string) => void;
  onDelete: (itemId: string) => void;
  /** 批量修改（合并为一步撤销） */
  onReplaceAll: (patches: Array<{ itemId: string; text: string }>) => void;
  onSetTiming: (itemId: string, startFrame: number, durationInFrames: number) => void;
  /** 在 frame 处拆成两条，左右文字分别为 left / right（一步撤销） */
  onSplit: (itemId: string, frame: number, left: string, right: string) => void;
  /** 与下一条合并（一步撤销） */
  onMergeNext: (itemId: string, nextId: string, text: string, endFrame: number) => void;
}

const secText = (frame: number, fps: number) => (frame / Math.max(1, fps)).toFixed(2);

const CaptionRow = memo(function CaptionRow({
  item,
  next,
  fps,
  current,
  getPlayhead,
  timingError,
  onSeek,
  onUpdateText,
  onDelete,
  onTiming,
  onSplit,
  onMergeNext,
}: {
  item: TimelineItem;
  next: TimelineItem | null;
  fps: number;
  current: boolean;
  /** 读取当前播放头（稳定函数，避免每帧重渲染所有行） */
  getPlayhead: () => number;
  timingError: string | null;
  onSeek: (frame: number) => void;
  onUpdateText: (itemId: string, text: string) => void;
  onDelete: (itemId: string) => void;
  onTiming: (itemId: string, start: number, end: number) => void;
  onSplit: (item: TimelineItem, frame: number) => void;
  onMergeNext: (item: TimelineItem, next: TimelineItem) => void;
}) {
  const [draft, setDraft] = useState(item.text ?? "");
  const [editing, setEditing] = useState(false);
  const [showTiming, setShowTiming] = useState(false);
  const end = item.startFrame + item.durationInFrames;
  const [startDraft, setStartDraft] = useState(secText(item.startFrame, fps));
  const [endDraft, setEndDraft] = useState(secText(end, fps));
  const rowRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    if (!editing) setDraft(item.text ?? "");
  }, [editing, item.text]);
  useEffect(() => {
    setStartDraft(secText(item.startFrame, fps));
    setEndDraft(secText(end, fps));
  }, [end, fps, item.startFrame]);
  useEffect(() => {
    if (current && !editing) rowRef.current?.scrollIntoView({ block: "nearest" });
  }, [current, editing]);
  const commit = () => {
    setEditing(false);
    const text = draft.trim();
    if (text && text !== (item.text ?? "")) onUpdateText(item.id, text);
    else setDraft(item.text ?? "");
  };
  const commitTiming = (startStr: string, endStr: string) => {
    const s = parseTimeInput(startStr, fps);
    const e = parseTimeInput(endStr, fps);
    if (s === null || e === null) {
      setStartDraft(secText(item.startFrame, fps));
      setEndDraft(secText(end, fps));
      return;
    }
    if (s !== item.startFrame || e !== end) onTiming(item.id, s, e);
  };
  // 当前行 = 播放头在这条字幕内
  const playheadInside = current;
  return (
    <div ref={rowRef} className={`cap-row-wrap${current ? " current" : ""}`}>
      <div className="cap-row">
        <button className="cap-time mono" onClick={() => onSeek(item.startFrame)} title="跳到这条字幕">
          {formatTimecode(item.startFrame, fps)}
        </button>
        <textarea
          className="cap-text"
          rows={1}
          value={draft}
          onFocus={() => setEditing(true)}
          onChange={(e) => setDraft(e.target.value)}
          onBlur={commit}
          onKeyDown={(e) => {
            e.stopPropagation();
            if (e.key === "Enter" && !e.shiftKey) {
              e.preventDefault();
              (e.target as HTMLTextAreaElement).blur();
            } else if (e.key === "Escape") {
              setDraft(item.text ?? "");
              setEditing(false);
              (e.target as HTMLTextAreaElement).blur();
            }
          }}
        />
        <div className="cap-actions">
          <button
            className={`btn-xs${showTiming ? " active" : ""}`}
            onClick={() => setShowTiming((v) => !v)}
            title="修改起止时间"
          >
            ⏱
          </button>
          <button
            className="btn-xs"
            onClick={() => {
              const ph = getPlayhead();
              onSplit(item, ph > item.startFrame && ph < end ? ph : item.startFrame + Math.floor(item.durationInFrames / 2));
            }}
            title={playheadInside ? "在播放头处拆成两条" : "从中间拆成两条（播放头移到字幕内可指定位置）"}
          >
            ✂
          </button>
          <button className="btn-xs" disabled={!next} onClick={() => next && onMergeNext(item, next)} title="与下一条合并">
            ⤵
          </button>
          <button className="btn-xs danger" onClick={() => onDelete(item.id)} title="删除这条字幕（不影响画面）">
            ✕
          </button>
        </div>
      </div>
      {showTiming && (
        <div className="cap-timing">
          <label>
            开始
            <input
              className="cap-time-input mono"
              value={startDraft}
              onChange={(e) => setStartDraft(e.target.value)}
              onBlur={() => commitTiming(startDraft, endDraft)}
              onKeyDown={(e) => {
                e.stopPropagation();
                if (e.key === "Enter") (e.target as HTMLInputElement).blur();
              }}
            />
          </label>
          <button className="btn-xs" onClick={() => onTiming(item.id, getPlayhead(), end)} title="开始时间设为播放头">
            ⇤ 播放头
          </button>
          <label>
            结束
            <input
              className="cap-time-input mono"
              value={endDraft}
              onChange={(e) => setEndDraft(e.target.value)}
              onBlur={() => commitTiming(startDraft, endDraft)}
              onKeyDown={(e) => {
                e.stopPropagation();
                if (e.key === "Enter") (e.target as HTMLInputElement).blur();
              }}
            />
          </label>
          <button className="btn-xs" onClick={() => onTiming(item.id, item.startFrame, getPlayhead())} title="结束时间设为播放头">
            播放头 ⇥
          </button>
          <span className="cap-dur">{secText(item.durationInFrames, fps)}s</span>
          {timingError && <span className="cap-error">{timingError}</span>}
        </div>
      )}
    </div>
  );
});

/** 字幕列表校对：逐条改字 / 改时间、拆分合并、跳转、删除、查找替换（只改字幕，不剪画面） */
export const CaptionListPanel = memo(function CaptionListPanel({
  timeline,
  playheadFrame,
  onSeek,
  onUpdateText,
  onDelete,
  onReplaceAll,
  onSetTiming,
  onSplit,
  onMergeNext,
}: CaptionListPanelProps) {
  const [find, setFind] = useState("");
  const [replace, setReplace] = useState("");
  const [caseSensitive, setCaseSensitive] = useState(false);
  const [regex, setRegex] = useState(false);
  const [timingError, setTimingError] = useState<{ id: string; msg: string } | null>(null);
  const items = useMemo(() => captionItems(timeline), [timeline]);
  const currentId = useMemo(() => captionAtFrame(items, playheadFrame), [items, playheadFrame]);
  const opts = useMemo(() => ({ caseSensitive, regex }), [caseSensitive, regex]);
  const pattern = useMemo(() => (find ? buildFindPattern(find, opts) : null), [find, opts]);
  const shown = useMemo(
    () => (pattern instanceof RegExp ? items.filter((i) => captionMatches(i.text ?? "", pattern)) : items),
    [items, pattern]
  );
  const patches = useMemo(() => replaceInCaptions(items, find, replace, opts), [find, items, opts, replace]);
  const fps = timeline.fps;
  const playheadRef = useRef(playheadFrame);
  playheadRef.current = playheadFrame;
  const getPlayhead = useCallback(() => playheadRef.current, []);

  // 传给每一行的回调保持不变，播放时只有当前行重新渲染
  const latest = useRef({ items, onSetTiming, onSplit, onMergeNext, onSeek, onUpdateText, onDelete });
  latest.current = { items, onSetTiming, onSplit, onMergeNext, onSeek, onUpdateText, onDelete };
  const handleSeek = useCallback((frame: number) => latest.current.onSeek(frame), []);
  const handleText = useCallback((itemId: string, text: string) => latest.current.onUpdateText(itemId, text), []);
  const handleDelete = useCallback((itemId: string) => latest.current.onDelete(itemId), []);
  const handleSplit = useCallback((it: TimelineItem, frame: number) => {
    const ratio = (frame - it.startFrame) / Math.max(1, it.durationInFrames);
    const [left, right] = splitCaptionText(it.text ?? "", ratio);
    latest.current.onSplit(it.id, frame, left, right || left);
  }, []);
  const handleMerge = useCallback((it: TimelineItem, next: TimelineItem) => {
    const text = joinCaptionText(it.text ?? "", next.text ?? "");
    latest.current.onMergeNext(it.id, next.id, text, next.startFrame + next.durationInFrames);
  }, []);
  const nextOf = useMemo(() => new Map(items.map((it, i) => [it.id, items[i + 1] ?? null])), [items]);

  const handleTiming = useCallback((itemId: string, start: number, end: number) => {
    const { items, onSetTiming } = latest.current;
    const t = clampCaptionTiming(items, itemId, start, end);
    if (!t) {
      setTimingError({ id: itemId, msg: "时间无效：结束要晚于开始，且不能与相邻字幕重叠" });
      return;
    }
    setTimingError(null);
    onSetTiming(itemId, t.startFrame, t.durationInFrames);
  }, []);

  return (
    <div className="caption-list-panel">
      <div className="tr-toolbar">
        <input
          className="tr-search"
          placeholder={regex ? "查找（正则）" : "查找"}
          value={find}
          onChange={(e) => setFind(e.target.value)}
          onKeyDown={(e) => e.stopPropagation()}
        />
        <input
          className="tr-search"
          placeholder={regex ? "替换为（可用 $1）" : "替换为"}
          value={replace}
          onChange={(e) => setReplace(e.target.value)}
          onKeyDown={(e) => e.stopPropagation()}
        />
        <label className="tr-toggle" title="区分大小写">
          <input type="checkbox" checked={caseSensitive} onChange={(e) => setCaseSensitive(e.target.checked)} />
          Aa
        </label>
        <label className="tr-toggle" title="使用正则表达式">
          <input type="checkbox" checked={regex} onChange={(e) => setRegex(e.target.checked)} />
          .*
        </label>
        <button
          className="btn-xs"
          disabled={patches.length === 0}
          onClick={() => onReplaceAll(patches)}
          title="替换全部字幕中的匹配文字（一步可 ⌘Z 撤回）"
        >
          全部替换{patches.length ? `（${patches.length} 条）` : ""}
        </button>
      </div>
      {typeof pattern === "string" && <div className="cap-error cap-error-bar">{pattern}</div>}
      <LazyRows className="tr-body">
        {items.length === 0 && <div className="tr-empty">字幕轨还没有字幕：转写素材或导入 SRT 后在这里逐条校对。</div>}
        {shown.map((item) => {
          return (
            <LazyRow key={item.id} estimatePx={36} force={item.id === currentId}>
              <CaptionRow
                item={item}
                next={nextOf.get(item.id) ?? null}
                fps={fps}
                current={item.id === currentId}
                getPlayhead={getPlayhead}
                timingError={timingError?.id === item.id ? timingError.msg : null}
                onSeek={handleSeek}
                onUpdateText={handleText}
                onDelete={handleDelete}
                onTiming={handleTiming}
                onSplit={handleSplit}
                onMergeNext={handleMerge}
              />
            </LazyRow>
          );
        })}
      </LazyRows>
      <div className="tr-hint">
        共 {items.length} 条{find ? ` · 匹配 ${shown.length} 条` : ""} · Enter 保存 · Esc 取消 · ⏱ 改时间 · ✂ 拆分 · ⤵ 合并
      </div>
    </div>
  );
});
