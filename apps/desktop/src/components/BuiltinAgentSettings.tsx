import { useEffect, useState } from "react";
import { desktopBridge, type BuiltinAgentSettings, type BuiltinAgentSettingsView } from "../bridge";

interface Props {
  onClose: () => void;
  onSaved: (view: BuiltinAgentSettingsView) => void;
}

const ANTHROPIC_MODELS = ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"];

/** 内置 Agent 设置：服务商、模型、接口地址与 API Key（Key 保存在 macOS 钥匙串，不写入工程或配置文件） */
export function BuiltinAgentSettingsPanel({ onClose, onSaved }: Props) {
  const [form, setForm] = useState<BuiltinAgentSettings | null>(null);
  const [hasKey, setHasKey] = useState(false);
  const [apiKey, setApiKey] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    desktopBridge
      .getBuiltinAgentSettings()
      .then((v) => {
        if (!v) return;
        const { hasApiKey, ...settings } = v;
        setForm(settings);
        setHasKey(hasApiKey);
      })
      .catch((e) => setError(String(e)));
  }, []);

  if (!form) {
    return <div className="builtin-settings">{error ?? "加载设置中…"}</div>;
  }
  const patch = (p: Partial<BuiltinAgentSettings>) => setForm({ ...form, ...p });
  const isAnthropic = form.provider === "anthropic";

  const save = async () => {
    setSaving(true);
    setError(null);
    try {
      const view = await desktopBridge.saveBuiltinAgentSettings(form, apiKey.trim() ? apiKey.trim() : null);
      setHasKey(view.hasApiKey);
      setApiKey("");
      onSaved(view);
    } catch (e) {
      setError(String(e));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="builtin-settings">
      <div className="builtin-settings-head">
        <strong>内置 Agent 设置</strong>
        <button type="button" className="btn-xs" onClick={onClose}>
          关闭
        </button>
      </div>
      <label>
        服务商
        <select
          value={form.provider}
          onChange={(e) =>
            patch(
              e.target.value === "anthropic"
                ? { provider: "anthropic", model: "claude-opus-5-5", baseUrl: "" }
                : { provider: "openai", model: "deepseek-chat", baseUrl: "https://api.deepseek.com/v1" }
            )
          }
        >
          <option value="anthropic">Anthropic（Claude）</option>
          <option value="openai">OpenAI 兼容（DeepSeek / Kimi / 通义 / OpenRouter…）</option>
        </select>
      </label>
      <label>
        模型
        {isAnthropic ? (
          <select value={form.model} onChange={(e) => patch({ model: e.target.value })}>
            {[...new Set([form.model, ...ANTHROPIC_MODELS])].map((m) => (
              <option key={m} value={m}>
                {m}
              </option>
            ))}
          </select>
        ) : (
          <input value={form.model} onChange={(e) => patch({ model: e.target.value })} placeholder="如 deepseek-chat" />
        )}
      </label>
      {!isAnthropic && (
        <label>
          接口地址
          <input
            value={form.baseUrl}
            onChange={(e) => patch({ baseUrl: e.target.value })}
            placeholder="https://api.deepseek.com/v1"
          />
        </label>
      )}
      <label>
        API Key
        <input
          type="password"
          value={apiKey}
          onChange={(e) => setApiKey(e.target.value)}
          placeholder={hasKey ? "已保存在钥匙串（留空不修改）" : "粘贴 API Key"}
          autoComplete="off"
        />
      </label>
      {isAnthropic ? (
        <label className="builtin-check">
          <input type="checkbox" checked={form.fallbacks} onChange={(e) => patch({ fallbacks: e.target.checked })} />
          安全分类拒答时由服务端自动换推荐模型重试
        </label>
      ) : (
        <label className="builtin-check">
          <input type="checkbox" checked={form.vision} onChange={(e) => patch({ vision: e.target.checked })} />
          模型支持看图（开启后可查看抽检截图）
        </label>
      )}
      {error && <div className="builtin-error">{error}</div>}
      <div className="builtin-actions">
        {hasKey && (
          <button
            type="button"
            className="btn-xs"
            onClick={async () => {
              const view = await desktopBridge.saveBuiltinAgentSettings(form, "");
              setHasKey(view.hasApiKey);
              onSaved(view);
            }}
          >
            删除已保存的 Key
          </button>
        )}
        <button type="button" className="btn-xs primary" disabled={saving} onClick={save}>
          {saving ? "保存中…" : "保存"}
        </button>
      </div>
    </div>
  );
}
