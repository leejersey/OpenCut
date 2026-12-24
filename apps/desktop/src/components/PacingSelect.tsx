import { PACINGS, type Pacing } from "../bridge";

/** 停顿松紧偏好：AI 面板与逐字稿面板共用同一个设置 */
export function PacingSelect({ value, disabled, onChange }: { value: Pacing; disabled?: boolean; onChange: (p: Pacing) => void }) {
  return (
    <label className="pacing-select" title={`AI 剪辑和「收紧停顿」留多长停顿。${PACINGS.map((p) => `${p.label}：${p.hint}`).join("；")}`}>
      停顿
      <select value={value} disabled={disabled} onChange={(e) => onChange(e.target.value as Pacing)}>
        {PACINGS.map((p) => (
          <option key={p.value} value={p.value}>
            {p.label}
          </option>
        ))}
      </select>
    </label>
  );
}
