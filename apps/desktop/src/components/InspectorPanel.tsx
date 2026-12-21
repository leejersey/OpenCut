import { CAPTION_PRESETS } from "../editor/captions";
import {
  KEYFRAME_EASINGS,
  ZOOM_PRESETS,
  adjacentKeyframe,
  clearPropAnimation,
  isAnimated,
  keyframeAt,
  keyframePatch,
  parseCubicBezier,
  setKeyframeEasing,
  setPropValue,
  toggleKeyframe,
  valueAt,
  evalProp,
  type KeyframeProp,
} from "../editor/keyframes";
import { hasSpeedCurve, rateAt, SPEED_CURVES } from "../editor/speedCurve";
import { TRANSITION_OPTIONS } from "../editor/transitions";
import type { CaptionStyle, TimelineItem } from "../editor/types";

interface InspectorPanelProps {
  item: TimelineItem | null;
  fps: number;
  playheadFrame: number;
  onBeginGesture: () => void;
  onEndGesture: () => void;
  onUpdateItem: (itemId: string, patch: Partial<TimelineItem>) => void;
  onSplitItem: (itemId: string) => void;
  onToggleDisabled: (itemId: string) => void;
  onDuplicateItem: (itemId: string) => void;
  /** 变速曲线：套用预设 / 清除（null） */
  onSetSpeedCurve?: (itemId: string, curve: string | null) => void;
  /** 定格帧（视频片段，播放头在片段内时可用） */
  onFreezeFrame?: (itemId: string) => void;
  onDeleteItem: (itemId: string) => void;
  /** 与同轨下一片段之间的转场（无则 null） */
  transition?: { type: string; durationInFrames: number } | null;
  /** 是否与同轨下一片段首尾相接（可加转场） */
  canAddTransition?: boolean;
  onSetTransition?: (itemId: string, kind: string | null, durationInFrames: number) => void;
  onPickLut?: () => Promise<string | null>;
  onApplyZoom?: (itemId: string, preset: string) => void;
  /** 时间轴字幕样式（选中 C1 字幕时编辑，作用于全部字幕） */
  captionStyle?: CaptionStyle;
  onSetCaptionStyle?: (preset: string | null, patch?: Partial<CaptionStyle>) => void;
  onAutoPlaceCaptions?: () => void;
  /** 关键帧 ◀ ▶ 跳转 */
  onSeekFrame?: (frame: number) => void;
}

interface KeyframeRowSpec {
  prop: KeyframeProp;
  label: string;
  min: number;
  max: number;
  step: number;
  format: (v: number) => string;
}

/** 速度曲线缩略图：纵轴对数刻度（0.1x ~ 10x，中线 = 1x） */
function SpeedCurveGraph({ values, small }: { values: number[]; small?: boolean }) {
  const w = small ? 40 : 220;
  const h = small ? 18 : 44;
  const y = (v: number) => h / 2 - (Math.log10(Math.max(0.1, Math.min(10, v))) * (h - 4)) / 2;
  const d = values.map((v, i) => `${i === 0 ? "M" : "L"}${((i / Math.max(1, values.length - 1)) * w).toFixed(1)} ${y(v).toFixed(1)}`).join(" ");
  return (
    <svg className="speed-graph" width={w} height={h} viewBox={`0 0 ${w} ${h}`} aria-hidden="true">
      <line x1="0" x2={w} y1={h / 2} y2={h / 2} stroke="rgba(148,163,184,0.3)" strokeDasharray="2 2" />
      <path d={d} fill="none" stroke="#facc15" strokeWidth="1.5" />
    </svg>
  );
}

function presetSamples(points: Array<[number, number]>): number[] {
  const keys = points.map(([u, v]) => ({ frame: Math.round(u * 100), prop: "speed", value: v, easing: "ease" }));
  return Array.from({ length: 41 }, (_, i) => evalProp(keys, "speed", i * 2.5) ?? 1);
}

function sampleCurve(item: TimelineItem): number[] {
  const base = Math.max(0.05, item.playbackRate);
  const n = 80;
  return Array.from({ length: n + 1 }, (_, i) => rateAt(item, (i / n) * (item.durationInFrames - 1)) / base);
}

const COLOR_ROWS: KeyframeRowSpec[] = [
  { prop: "brightness", label: "亮度", min: 0.2, max: 2, step: 0.02, format: (v) => v.toFixed(2) },
  { prop: "contrast", label: "对比度", min: 0.2, max: 2, step: 0.02, format: (v) => v.toFixed(2) },
  { prop: "saturation", label: "饱和度", min: 0, max: 2.5, step: 0.02, format: (v) => v.toFixed(2) },
];

const VOLUME_ROWS: KeyframeRowSpec[] = [
  { prop: "volume", label: "音量", min: 0, max: 4, step: 0.02, format: (v) => `${Math.round(v * 100)}%` },
];

/** 自定义缓动曲线：4 个控制点数值 + 曲线预览 */
function BezierEditor({ value, onChange }: { value: string; onChange: (easing: string) => void }) {
  const p = parseCubicBezier(value) ?? [0.25, 0.1, 0.25, 1];
  const set = (i: number, v: number) => {
    const next = [...p] as [number, number, number, number];
    next[i] = i % 2 === 0 ? Math.max(0, Math.min(1, v)) : v;
    onChange(`cubic-bezier(${next.map((n) => Math.round(n * 100) / 100).join(",")})`);
  };
  // 预览：y 轴向上，留出回弹超出 0~1 的空间
  const sy = (y: number) => 40 - y * 28;
  const path = `M0 ${sy(0)} C${p[0] * 48} ${sy(p[1])} ${p[2] * 48} ${sy(p[3])} 48 ${sy(1)}`;
  return (
    <div className="kf-bezier">
      <svg width="48" height="48" viewBox="0 0 48 48" aria-hidden="true">
        <rect x="0" y="12" width="48" height="28" fill="none" stroke="rgba(148,163,184,0.25)" />
        <path d={path} fill="none" stroke="#facc15" strokeWidth="1.5" />
      </svg>
      {p.map((v, i) => (
        <input
          key={i}
          type="number"
          step={0.05}
          value={v}
          title={["x1", "y1", "x2", "y2"][i]}
          onChange={(e) => set(i, Number(e.target.value))}
          onKeyDown={(e) => e.stopPropagation()}
        />
      ))}
    </div>
  );
}

const TRANSFORM_ROWS: KeyframeRowSpec[] = [
  { prop: "x", label: "位置 X", min: -100, max: 100, step: 1, format: (v) => `${v.toFixed(0)}%` },
  { prop: "y", label: "位置 Y", min: -100, max: 100, step: 1, format: (v) => `${v.toFixed(0)}%` },
  { prop: "scale", label: "缩放", min: 0.1, max: 3, step: 0.02, format: (v) => `${Math.round(v * 100)}%` },
  { prop: "rotation", label: "旋转", min: -180, max: 180, step: 1, format: (v) => `${v.toFixed(0)}°` },
  { prop: "opacity", label: "不透明度", min: 0, max: 1, step: 0.01, format: (v) => `${Math.round(v * 100)}%` },
];

export function InspectorPanel({
  item,
  fps,
  playheadFrame,
  onBeginGesture,
  onEndGesture,
  onUpdateItem,
  onSplitItem,
  onToggleDisabled,
  onDuplicateItem,
  onFreezeFrame,
  onSetSpeedCurve,
  onDeleteItem,
  transition = null,
  canAddTransition = false,
  onSetTransition,
  onPickLut,
  onApplyZoom,
  captionStyle,
  onSetCaptionStyle,
  onAutoPlaceCaptions,
  onSeekFrame,
}: InspectorPanelProps) {
  if (!item) {
    return (
      <aside className="panel inspector-panel">
        <div className="panel-header">
          <span>属性检查器</span>
        </div>
        <div className="panel-body empty-inspector">
          <p>在时间轴中选中一个片段以编辑属性</p>
          <div className="shortcut-guide">
            <div><kbd>A</kbd> / <kbd>B</kbd> 选择模式 / 剃刀分割模式</div>
            <div><kbd>⌘B</kbd> / <kbd>⇧⌘B</kbd> 分割选中 / 批量分割全轨</div>
            <div><kbd>Q</kbd> / <kbd>W</kbd> 向左快裁 / 向右快裁</div>
            <div><kbd>V</kbd> / <kbd>N</kbd> / <kbd>M</kbd> 停用片段 / 吸附 / 标记</div>
            <div><kbd>J</kbd> / <kbd>K</kbd> / <kbd>L</kbd> 倒放 / 暂停 / 倍速快进</div>
            <div><kbd>↑</kbd> / <kbd>↓</kbd> 跳转上一个 / 下一个剪辑点</div>
            <div><kbd>⇧Z</kbd> 一键适配时间轴 · <kbd>⌘E</kbd> 导出</div>
          </div>
        </div>
      </aside>
    );
  }

  const canSplit =
    playheadFrame > item.startFrame && playheadFrame < item.startFrame + item.durationInFrames;

  const renderKeyframeRows = (rows: KeyframeRowSpec[]) => {
                // 播放头在片段内的帧号：关键帧打在这里
                const local = playheadFrame - item.startFrame;
                const inClip = local >= 0 && local < item.durationInFrames;
                const at = Math.max(0, Math.min(item.durationInFrames - 1, local));
                const seekLocal = (f: number | null) => {
                  if (f !== null && onSeekFrame) onSeekFrame(item.startFrame + f);
                };
                return rows.map((row) => {
                  const animated = isAnimated(item, row.prop);
                  const keyHere = keyframeAt(item, row.prop, at);
                  const value = valueAt(item, row.prop, at);
                  const prev = adjacentKeyframe(item, at, -1, row.prop);
                  const next = adjacentKeyframe(item, at, 1, row.prop);
                  return (
                    <div key={row.prop} className={`kf-row${animated ? " animated" : ""}`}>
                      <label className="slider-row">
                        <span>
                          {row.label} ({row.format(value)})
                        </span>
                        <input
                          type="range"
                          min={row.min}
                          max={row.max}
                          step={row.step}
                          value={value}
                          disabled={animated && !inClip}
                          title={animated ? "该属性有动画：拖动会在播放头位置打关键帧" : undefined}
                          onPointerDown={onBeginGesture}
                          onPointerUp={onEndGesture}
                          onChange={(e) =>
                            onUpdateItem(item.id, keyframePatch(setPropValue(item, row.prop, Number(e.target.value), at)))
                          }
                        />
                      </label>
                      <div className="kf-controls">
                        <button
                          className="kf-nav"
                          disabled={prev === null}
                          onClick={() => seekLocal(prev)}
                          title="上一个关键帧"
                        >
                          ◀
                        </button>
                        <button
                          className={`kf-diamond${keyHere ? " on" : animated ? " partial" : ""}`}
                          disabled={!inClip}
                          onClick={() => onUpdateItem(item.id, keyframePatch(toggleKeyframe(item, row.prop, at)))}
                          title={
                            !inClip
                              ? "播放头不在片段内"
                              : keyHere
                                ? "删除此处关键帧"
                                : "在播放头处添加关键帧"
                          }
                        >
                          {keyHere ? "◆" : "◇"}
                        </button>
                        <button
                          className="kf-nav"
                          disabled={next === null}
                          onClick={() => seekLocal(next)}
                          title="下一个关键帧"
                        >
                          ▶
                        </button>
                        {keyHere && (
                          <select
                            className="kf-easing"
                            value={
                              KEYFRAME_EASINGS.some((o) => o.value === (keyHere.easing ?? "ease"))
                                ? keyHere.easing ?? "ease"
                                : "custom"
                            }
                            onChange={(e) =>
                              onUpdateItem(
                                item.id,
                                keyframePatch(
                                  setKeyframeEasing(
                                    item,
                                    row.prop,
                                    at,
                                    e.target.value === "custom" ? "cubic-bezier(0.25,0.1,0.25,1)" : e.target.value
                                  )
                                )
                              )
                            }
                            title="从这个关键帧到下一个关键帧的过渡方式"
                          >
                            {KEYFRAME_EASINGS.map((o) => (
                              <option key={o.value} value={o.value}>
                                {o.label}
                              </option>
                            ))}
                            <option value="custom">自定义曲线…</option>
                          </select>
                        )}
                        {animated && (
                          <button
                            className="kf-clear"
                            onClick={() => onUpdateItem(item.id, keyframePatch(clearPropAnimation(item, row.prop, at)))}
                            title="清除该属性的全部关键帧（保留当前值）"
                          >
                            ✕
                          </button>
                        )}
                      </div>
                      {keyHere && !KEYFRAME_EASINGS.some((o) => o.value === (keyHere.easing ?? "ease")) && (
                        <BezierEditor
                          value={keyHere.easing ?? ""}
                          onChange={(easing) =>
                            onUpdateItem(item.id, keyframePatch(setKeyframeEasing(item, row.prop, at, easing)))
                          }
                        />
                      )}
                    </div>
                  );
                });
              };

  const updateFilters = (patch: Partial<TimelineItem["filters"]>) => {
    onUpdateItem(item.id, { filters: { ...item.filters, ...patch } });
  };

  return (
    <aside className="panel inspector-panel">
      <div className="panel-header">
        <span>属性 · {item.kind.toUpperCase()}</span>
        <div className="header-actions">
          <button
            className="btn-xs"
            disabled={!canSplit}
            onClick={() => onSplitItem(item.id)}
            title="在播放头位置切分 (⌘B)"
          >
            分割
          </button>
          <button
            className={`btn-xs ${item.disabled ? "active" : ""}`}
            onClick={() => onToggleDisabled(item.id)}
            title="启用 / 停用片段 (V)"
          >
            {item.disabled ? "恢复" : "停用"}
          </button>
          {onFreezeFrame && item.kind === "video" && (
            <button
              className="btn-xs"
              disabled={!canSplit && playheadFrame !== item.startFrame}
              onClick={() => onFreezeFrame(item.id)}
              title="在播放头处插入 3 秒静帧，后面的内容顺延"
            >
              定格
            </button>
          )}
          <button className="btn-xs" onClick={() => onDuplicateItem(item.id)}>
            复制
          </button>
          <button className="btn-xs danger" onClick={() => onDeleteItem(item.id)}>
            删除
          </button>
        </div>
      </div>

      <div className="panel-body inspector-body">
        <div className="field-group">
          <label>名称</label>
          <input
            type="text"
            value={item.label ?? ""}
            onChange={(e) => onUpdateItem(item.id, { label: e.target.value })}
          />
        </div>

        {item.kind === "text" && (
          <div className="field-group">
            <label>文字内容</label>
            <textarea
              rows={3}
              value={item.text ?? ""}
              onChange={(e) =>
                onUpdateItem(item.id, {
                  text: e.target.value,
                  label: e.target.value.slice(0, 20) || "字幕文本",
                })
              }
            />
          </div>
        )}

        <div className="field-section">
          <h3>时间与速度</h3>
          <div className="field-row">
            <span>起始帧</span>
            <strong className="mono">
              {item.startFrame} ({(item.startFrame / fps).toFixed(2)}s)
            </strong>
          </div>
          <div className="field-row">
            <span>时长</span>
            <strong className="mono">
              {item.durationInFrames} 帧 ({(item.durationInFrames / fps).toFixed(2)}s)
            </strong>
          </div>
          <div className="field-row">
            <span>源入点</span>
            <strong className="mono">{item.srcInFrame} 帧</strong>
          </div>
          <label className="slider-row">
            <span>倍速 ({item.playbackRate.toFixed(2)}x)</span>
            <input
              type="range"
              min={0.25}
              max={4}
              step={0.05}
              value={item.playbackRate}
              onPointerDown={onBeginGesture}
              onPointerUp={onEndGesture}
              onChange={(e) =>
                onUpdateItem(item.id, { playbackRate: Number(e.target.value) })
              }
            />
          </label>
          {onSetSpeedCurve && (item.kind === "video" || item.kind === "audio") && (
            <div className="speed-curve-block">
              <div className="speed-curve-head">
                <span>曲线变速</span>
                {hasSpeedCurve(item) && (
                  <span className="muted small-hint">
                    {(() => {
                      const base = Math.max(0.05, item.playbackRate);
                      let lo = Infinity;
                      let hi = 0;
                      for (let f = 0; f < item.durationInFrames; f += Math.max(1, Math.floor(item.durationInFrames / 60))) {
                        const r = rateAt(item, f) / base;
                        lo = Math.min(lo, r);
                        hi = Math.max(hi, r);
                      }
                      return `${lo.toFixed(2)}x ~ ${hi.toFixed(2)}x`;
                    })()}
                  </span>
                )}
              </div>
              {hasSpeedCurve(item) && <SpeedCurveGraph values={sampleCurve(item)} />}
              <div className="speed-curve-presets">
                <button className={`speed-preset${hasSpeedCurve(item) ? "" : " active"}`} onClick={() => onSetSpeedCurve(item.id, null)}>
                  <SpeedCurveGraph values={[1, 1]} small />
                  <span>匀速</span>
                </button>
                {SPEED_CURVES.map((c) => (
                  <button
                    key={c.id}
                    className="speed-preset"
                    onClick={() => onSetSpeedCurve(item.id, c.id)}
                    title="源内容不变，按曲线重新计算片段时长（慢放变长、快放变短），⌘Z 可撤回"
                  >
                    <SpeedCurveGraph values={presetSamples(c.points)} small />
                    <span>{c.label}</span>
                  </button>
                ))}
              </div>
            </div>
          )}
          {(item.kind === "video" || item.kind === "audio") && (
            <label className="check-row" title="默认变速时保持原音调；勾选后声音随倍速变调（2 倍速变尖、慢放变粗）">
              <input
                type="checkbox"
                checked={item.preservePitch === false}
                onChange={(e) => onUpdateItem(item.id, { preservePitch: !e.target.checked })}
              />
              <span>声音变调</span>
            </label>
          )}
        </div>

        {item.kind !== "audio" && (
          <>
            <div className="field-section">
              <h3>画面变换</h3>
              {renderKeyframeRows(TRANSFORM_ROWS)}
              <p className="muted small-hint">
                点 ◇ 在播放头处打关键帧；属性有动画后，拖滑杆或在画面上拖拽会自动在播放头处打点。
              </p>
            </div>

            {(item.kind === "video" || item.kind === "image") && (
              <div className="field-section">
                <h3>
                  裁剪
                  {(item.transform.cropLeft || item.transform.cropTop || item.transform.cropRight || item.transform.cropBottom) ? (
                    <button
                      className="btn-xs crop-reset"
                      onClick={() =>
                        onUpdateItem(item.id, {
                          transform: { ...item.transform, cropLeft: 0, cropTop: 0, cropRight: 0, cropBottom: 0 },
                        })
                      }
                    >
                      重置
                    </button>
                  ) : null}
                </h3>
                {(
                  [
                    ["cropTop", "上"],
                    ["cropBottom", "下"],
                    ["cropLeft", "左"],
                    ["cropRight", "右"],
                  ] as const
                ).map(([key, label]) => (
                  <label key={key} className="slider-row">
                    <span>
                      {label} ({Math.round((item.transform[key] ?? 0) * 100)}%)
                    </span>
                    <input
                      type="range"
                      min={0}
                      max={0.45}
                      step={0.005}
                      value={item.transform[key] ?? 0}
                      onPointerDown={onBeginGesture}
                      onPointerUp={onEndGesture}
                      onChange={(e) =>
                        onUpdateItem(item.id, { transform: { ...item.transform, [key]: Number(e.target.value) } })
                      }
                    />
                  </label>
                ))}
                <p className="muted small-hint">从素材画面四边裁掉，裁掉的部分透明，画面位置与缩放不变（导出一致）。</p>
              </div>
            )}

            <div className="field-section">
              <h3>基础调色</h3>
              {renderKeyframeRows(COLOR_ROWS)}
            </div>

            {onApplyZoom && (item.kind === "video" || item.kind === "image") && (
              <div className="field-section">
                <h3>镜头缩放</h3>
                <div className="zoom-preset-row">
                  {ZOOM_PRESETS.map((p) => (
                    <button key={p.value} className="btn-xs" onClick={() => onApplyZoom(item.id, p.value)}>
                      {p.label}
                    </button>
                  ))}
                </div>
                <p className="muted small-hint">
                  {item.transform.keyframes?.length
                    ? `含 ${item.transform.keyframes.length} 个关键帧动画（围绕画面上中部缩放）`
                    : "推近 / 缓推 / 缓拉围绕画面上中部（人脸处）缩放；跳剪交替推近可用时间轴工具栏一键完成"}
                </p>
              </div>
            )}

            {onPickLut && (
              <div className="field-section">
                <h3>LUT 调色</h3>
                <div className="lut-row">
                  <span className="lut-name" title={item.filters.lutPath ?? ""}>
                    {item.filters.lutPath ? item.filters.lutPath.split(/[\\/]/).pop() : "未使用 LUT"}
                  </span>
                  <button
                    className="btn-xs"
                    onClick={async () => {
                      const path = await onPickLut();
                      if (path) updateFilters({ lutPath: path, lutStrength: item.filters.lutStrength ?? 1 });
                    }}
                  >
                    选择 .cube
                  </button>
                  {item.filters.lutPath && (
                    <button className="btn-xs" onClick={() => updateFilters({ lutPath: null })}>
                      移除
                    </button>
                  )}
                </div>
                {item.filters.lutPath && (
                  <label className="slider-row">
                    <span>强度 ({Math.round((item.filters.lutStrength ?? 1) * 100)}%)</span>
                    <input
                      type="range"
                      min={0}
                      max={1}
                      step={0.01}
                      value={item.filters.lutStrength ?? 1}
                      onPointerDown={onBeginGesture}
                      onPointerUp={onEndGesture}
                      onChange={(e) => updateFilters({ lutStrength: Number(e.target.value) })}
                    />
                  </label>
                )}
              </div>
            )}

            {onSetTransition && (item.kind === "video" || item.kind === "image") && (
              <div className="field-section">
                <h3>转场到下一片段</h3>
                {canAddTransition ? (
                  <>
                    <label className="slider-row">
                      <span>类型</span>
                      <select
                        className="quality-select"
                        value={transition?.type ?? ""}
                        onChange={(e) =>
                          onSetTransition(
                            item.id,
                            e.target.value || null,
                            transition?.durationInFrames ?? Math.round(fps * 0.5)
                          )
                        }
                      >
                        <option value="">无（硬切）</option>
                        {TRANSITION_OPTIONS.map((o) => (
                          <option key={o.value} value={o.value}>
                            {o.label}
                          </option>
                        ))}
                      </select>
                    </label>
                    {transition && (
                      <label className="slider-row">
                        <span>时长 ({(transition.durationInFrames / fps).toFixed(2)}s，以切点为中心)</span>
                        <input
                          type="range"
                          min={Math.max(2, Math.round(fps * 0.1))}
                          max={Math.round(fps * 2)}
                          step={1}
                          value={transition.durationInFrames}
                          onPointerDown={onBeginGesture}
                          onPointerUp={onEndGesture}
                          onChange={(e) => onSetTransition(item.id, transition.type, Number(e.target.value))}
                        />
                      </label>
                    )}
                  </>
                ) : (
                  <p className="muted small-hint">与同轨下一片段首尾相接时才能添加转场</p>
                )}
              </div>
            )}
          </>
        )}

        {item.kind === "text" && item.trackId === "C1" && captionStyle && onSetCaptionStyle && (
          <div className="field-section">
            <h3>字幕样式（作用于全部字幕）</h3>
            <label className="slider-row">
              <span>预设</span>
              <select
                className="quality-select"
                value={captionStyle.preset}
                onChange={(e) => onSetCaptionStyle(e.target.value)}
              >
                {CAPTION_PRESETS.map((p) => (
                  <option key={p.value} value={p.value}>
                    {p.label}
                  </option>
                ))}
              </select>
            </label>
            <label className="slider-row">
              <span>字号 ({(captionStyle.fontScale * 100).toFixed(1)}% 画面高)</span>
              <input
                type="range"
                min={0.03}
                max={0.1}
                step={0.002}
                value={captionStyle.fontScale}
                onPointerDown={onBeginGesture}
                onPointerUp={onEndGesture}
                onChange={(e) => onSetCaptionStyle(null, { fontScale: Number(e.target.value) })}
              />
            </label>
            <label className="slider-row">
              <span>垂直位置 ({Math.round(captionStyle.positionY * 100)}%)</span>
              <input
                type="range"
                min={0.1}
                max={0.95}
                step={0.01}
                value={captionStyle.positionY}
                onPointerDown={onBeginGesture}
                onPointerUp={onEndGesture}
                onChange={(e) => onSetCaptionStyle(null, { positionY: Number(e.target.value) })}
              />
            </label>
            <label className="slider-row">
              <span>描边 ({Math.round(captionStyle.strokeWidth * 100)}%)</span>
              <input
                type="range"
                min={0}
                max={0.25}
                step={0.01}
                value={captionStyle.strokeWidth}
                onPointerDown={onBeginGesture}
                onPointerUp={onEndGesture}
                onChange={(e) => onSetCaptionStyle(null, { strokeWidth: Number(e.target.value) })}
              />
            </label>
            <div className="caption-color-row">
              <label>
                文字
                <input
                  type="color"
                  value={captionStyle.color.slice(0, 7)}
                  onChange={(e) => onSetCaptionStyle(null, { color: e.target.value.toUpperCase() })}
                />
              </label>
              <label>
                描边
                <input
                  type="color"
                  value={captionStyle.strokeColor.slice(0, 7)}
                  onChange={(e) => onSetCaptionStyle(null, { strokeColor: e.target.value.toUpperCase() })}
                />
              </label>
              <label>
                <input
                  type="checkbox"
                  checked={Boolean(captionStyle.background)}
                  onChange={(e) =>
                    onSetCaptionStyle(null, { background: e.target.checked ? "#080A10B2" : null })
                  }
                />
                底框
              </label>
              <label>
                <input
                  type="checkbox"
                  checked={captionStyle.bold}
                  onChange={(e) => onSetCaptionStyle(null, { bold: e.target.checked })}
                />
                加粗
              </label>
            </div>
            {onAutoPlaceCaptions && (
              <button
                className="btn-xs caption-face-btn"
                onClick={onAutoPlaceCaptions}
                title="抽样渲染最终画面并用 macOS Vision 检测人脸，把字幕移到不压脸的统一高度（可 ⌘Z 撤回）"
              >
                🙂 自动避开人脸
              </button>
            )}
          </div>
        )}

        {(item.kind === "video" || item.kind === "audio") && (
          <div className="field-section">
            <h3>音频与淡入淡出</h3>
            {renderKeyframeRows(VOLUME_ROWS)}
            <label className="slider-row">
              <span>淡入 ({item.fadeInFrames} 帧)</span>
              <input
                type="range"
                min={0}
                max={Math.min(120, item.durationInFrames)}
                step={1}
                value={item.fadeInFrames}
                onPointerDown={onBeginGesture}
                onPointerUp={onEndGesture}
                onChange={(e) => onUpdateItem(item.id, { fadeInFrames: Number(e.target.value) })}
              />
            </label>
            <label className="slider-row">
              <span>淡出 ({item.fadeOutFrames} 帧)</span>
              <input
                type="range"
                min={0}
                max={Math.min(120, item.durationInFrames)}
                step={1}
                value={item.fadeOutFrames}
                onPointerDown={onBeginGesture}
                onPointerUp={onEndGesture}
                onChange={(e) =>
                  onUpdateItem(item.id, { fadeOutFrames: Number(e.target.value) })
                }
              />
            </label>
          </div>
        )}
      </div>
    </aside>
  );
}
