import { memo, useEffect, useMemo, useRef, useState } from "react";
import { captionAtFrame, captionItems, replaceInCaptions } from "../editor/transcriptView";
import { formatTimecode, type Timeline, type TimelineItem } from "../editor/types";

interface CaptionListPanelProps {
  timeline: Timeline;
  playheadFrame: number;
  onSeek: (frame: number) => void;
  onUpdateText: (itemId: string, text: string) => void;
  onDelete: (itemId: string) => void;
  /** 批量修改（合并为一步撤销） */
  onReplaceAll: (patches: Array<{ itemId: string; text: string }>) => void;
}

const CaptionRow = memo(function CaptionRow({
  item,
  fps,
  current,
  onSeek,
  onUpdateText,
  onDelete,
}: {
  item: TimelineItem;
  fps: number;
  current: boolean;
  onSeek: (frame: number) => void;
  onUpdateText: (itemId: string, text: string) => void;
  onDelete: (itemId: string) => void;
}) {
  const [draft, setDraft] = useState(item.text ?? "");
  const [editing, setEditing] = useState(false);
  const rowRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    if (!editing) setDraft(item.text ?? "");
  }, [editing, item.text]);
  useEffect(() => {
    if (current && !editing) rowRef.current?.scrollIntoView({ block: "nearest" });
  }, [current, editing]);
  const commit = () => {
    setEditing(false);
    const text = draft.trim();
    if (text && text !== (item.text ?? "")) onUpdateText(item.id, text);
    else setDraft(item.text ?? "");
  };
  return (
    <div ref={rowRef} className={`cap-row${current ? " current" : ""}`}>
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
      <button className="btn-xs danger cap-del" onClick={() => onDelete(item.id)} title="删除这条字幕（不影响画面）">
        ✕
      </button>
    </div>
  );
});

/** 字幕列表校对：逐条改字、跳转、删除、查找替换（只改字幕文字，不剪画面） */
export const CaptionListPanel = memo(function CaptionListPanel({
  timeline,
  playheadFrame,
  onSeek,
  onUpdateText,
  onDelete,
  onReplaceAll,
}: CaptionListPanelProps) {
  const [find, setFind] = useState("");
  const [replace, setReplace] = useState("");
  const items = useMemo(() => captionItems(timeline), [timeline]);
  const currentId = useMemo(() => captionAtFrame(items, playheadFrame), [items, playheadFrame]);
  const shown = useMemo(() => (find ? items.filter((i) => (i.text ?? "").includes(find)) : items), [find, items]);
  const patches = useMemo(() => replaceInCaptions(items, find, replace), [find, items, replace]);

  return (
    <div className="caption-list-panel">
      <div className="tr-toolbar">
        <input
          className="tr-search"
          placeholder="查找"
          value={find}
          onChange={(e) => setFind(e.target.value)}
          onKeyDown={(e) => e.stopPropagation()}
        />
        <input
          className="tr-search"
          placeholder="替换为"
          value={replace}
          onChange={(e) => setReplace(e.target.value)}
          onKeyDown={(e) => e.stopPropagation()}
        />
        <button
          className="btn-xs"
          disabled={patches.length === 0}
          onClick={() => onReplaceAll(patches)}
          title="替换全部字幕中的匹配文字（一步可 ⌘Z 撤回）"
        >
          全部替换{patches.length ? `（${patches.length} 条）` : ""}
        </button>
      </div>
      <div className="tr-body">
        {items.length === 0 && <div className="tr-empty">字幕轨还没有字幕：转写素材或导入 SRT 后在这里逐条校对。</div>}
        {shown.map((item) => (
          <CaptionRow
            key={item.id}
            item={item}
            fps={timeline.fps}
            current={item.id === currentId}
            onSeek={onSeek}
            onUpdateText={onUpdateText}
            onDelete={onDelete}
          />
        ))}
      </div>
      <div className="tr-hint">
        共 {items.length} 条{find ? ` · 匹配 ${shown.length} 条` : ""} · Enter 保存 · Esc 取消 · ⇧Enter 换行
      </div>
    </div>
  );
});
