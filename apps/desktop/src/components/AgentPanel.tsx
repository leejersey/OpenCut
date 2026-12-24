import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { BuiltinAgentSettingsPanel } from "./BuiltinAgentSettings";
import { PacingSelect } from "./PacingSelect";
import { IconBookOpen, IconClose } from "./Icons";
import { runLocalIntentTurn, type DraftProposal } from "../agent/planner";
import {
  desktopBridge,
  isTauriRuntime,
  type AgentProviderInfo,
  type LoadedSkill,
  type Pacing,
  type SkillSummary,
} from "../bridge";
import type { ProjectDoc } from "../editor/types";
import { applyActivityEvent, currentActivity, formatMs, type ActivityEvent, type ActivityStep } from "../agent/activity";

interface ChatMessage {
  id: string;
  role: "user" | "assistant";
  text: string;
  meta?: string;
  /** 本轮执行过程（完成后折叠显示） */
  steps?: ActivityStep[];
  elapsedSec?: number;
}

interface AgentPanelProps {
  doc: ProjectDoc;
  /** 发送时读取当前播放头（不订阅，避免播放期间面板随播放头重渲染） */
  getPlayheadFrame: () => number;
  pendingProposal: DraftProposal | null;
  previewingDraft: boolean;
  onSetPendingProposal: (proposal: DraftProposal | null) => void;
  onTogglePreviewDraft: () => void;
  onApproveProposal: (proposal: DraftProposal) => void;
  onDiscardProposal: () => void;
  onBeforeExternalTurn?: () => Promise<ProjectDoc>;
  /** 外部 Agent 开始 / 结束执行，用于让时间轴在执行期间只读 */
  onRunningChange?: (running: boolean) => void;
  pacing: Pacing;
  onPacingChange: (pacing: Pacing) => void;
}

interface SavedAgentSelection {
  agentId: string;
  model: string;
  effort: string;
}

const AGENT_SEL_STORAGE_KEY = "opencut:agent-selection:v2";

const QUICK_PROMPTS = [
  "分析完整故事并出删减方案（保主线删冗余，确认后再剪）",
  "口播自动粗剪（去气口/去口误/同步字幕并自查）",
  "成片审片自查（检查黑缝、切点画面与字幕）",
  "同步并校对 C1 字幕",
  "通透提亮调色",
];

function loadSavedSelection(): SavedAgentSelection | null {
  try {
    const raw = localStorage.getItem(AGENT_SEL_STORAGE_KEY);
    if (raw) return JSON.parse(raw) as SavedAgentSelection;
  } catch {
    // ignore
  }
  return null;
}

function AgentBrandIcon({ id }: { id: string }) {
  if (id === "builtin") {
    // 内置 Agent：OpenCut 自身直连模型
    return (
      <svg className="agent-brand-svg" viewBox="0 0 24 24" aria-hidden="true">
        <circle cx="12" cy="12" r="9" fill="none" stroke="#a78bfa" strokeWidth="2" />
        <path d="M12 6.5l1.6 3.9 3.9 1.6-3.9 1.6L12 17.5l-1.6-3.9L6.5 12l3.9-1.6z" fill="#a78bfa" />
      </svg>
    );
  }
  if (id === "antigravity") {
    return (
      <svg className="agent-brand-svg" viewBox="0 0 24 24" aria-hidden="true">
        <defs>
          <linearGradient id="agyGrad" x1="0" y1="0" x2="1" y2="1">
            <stop offset="0%" stopColor="#60a5fa" />
            <stop offset="100%" stopColor="#f59e0b" />
          </linearGradient>
        </defs>
        <path d="M12 3L4.5 20L12 16.2L19.5 20L12 3Z" fill="url(#agyGrad)" />
      </svg>
    );
  }
  return (
    <svg
      className="agent-brand-svg"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      aria-hidden="true"
    >
      <circle cx="12" cy="12" r="8.5" />
      <path d="M12 6.5v11M6.5 12h11M8.2 8.2l7.6 7.6M15.8 8.2l-7.6 7.6" opacity="0.85" />
    </svg>
  );
}

/** 卡片内容刚变化时先锁一会儿：正要点的时候草稿更新了，不会批准还没看到的内容（按提案 id 作 key，内容一变就重新计时） */
const APPROVE_SETTLE_MS = 1500;

function ApproveButton({ onApprove }: { onApprove: () => void }) {
  const [ready, setReady] = useState(false);
  useEffect(() => {
    const t = setTimeout(() => setReady(true), APPROVE_SETTLE_MS);
    return () => clearTimeout(t);
  }, []);
  return (
    <button className="btn-xs primary" disabled={!ready} title={ready ? undefined : "内容刚更新，请先看一下"} onClick={onApprove}>
      ✓ 批准应用
    </button>
  );
}

export function AgentPanel({
  doc,
  getPlayheadFrame,
  pendingProposal,
  previewingDraft,
  onSetPendingProposal,
  onTogglePreviewDraft,
  onApproveProposal,
  onDiscardProposal,
  onBeforeExternalTurn,
  onRunningChange,
  pacing,
  onPacingChange,
}: AgentPanelProps) {
  const [messages, setMessages] = useState<ChatMessage[]>([
    {
      id: "welcome",
      role: "assistant",
      text: "已自动探测本机 Codex 与 Antigravity，选择后会自动链接 OpenCut 本地 MCP Server，直接在这里发指令就能操作时间轴。",
    },
  ]);
  const [input, setInput] = useState("");
  const [running, setRunning] = useState(false);
  const [elapsedSec, setElapsedSec] = useState(0);
  const [cancelling, setCancelling] = useState(false);
  const [builtinSettingsOpen, setBuiltinSettingsOpen] = useState(false);
  const [skillPopoverOpen, setSkillPopoverOpen] = useState(false);
  const [approvalMode, setApprovalMode] = useState<"auto" | "manual">("auto");
  useEffect(() => {
    desktopBridge.getAgentApprovalMode().then(setApprovalMode).catch(() => {});
  }, []);
  /** 内置 Agent 当前步骤（如「调用工具 apply_script」） */
  const [progressStep, setProgressStep] = useState<string | null>(null);
  useEffect(() => {
    if (!running || !isTauriRuntime()) {
      setProgressStep(null);
      return;
    }
    let unlisten: (() => void) | null = null;
    listen<string>("agent-progress", (e) => setProgressStep(e.payload))
      .then((fn) => {
        unlisten = fn;
      })
      .catch(() => {});
    return () => unlisten?.();
  }, [running]);
  /** 本轮执行过程：工具调用（开始 / 结束）与 Agent 的阶段说明，来自后端 agent-activity 事件 */
  const [steps, setSteps] = useState<ActivityStep[]>([]);
  const stepsRef = useRef<ActivityStep[]>([]);
  const [nowMs, setNowMs] = useState(() => Date.now());
  useEffect(() => {
    if (!running || !isTauriRuntime()) return;
    let unlisten: (() => void) | null = null;
    listen<ActivityEvent>("agent-activity", (e) => {
      stepsRef.current = applyActivityEvent(stepsRef.current, e.payload, Date.now());
      setSteps(stepsRef.current);
    })
      .then((fn) => {
        unlisten = fn;
      })
      .catch(() => {});
    const timer = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => {
      unlisten?.();
      window.clearInterval(timer);
    };
  }, [running]);
  const stepsEndRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    stepsEndRef.current?.scrollIntoView({ block: "nearest" });
  }, [steps.length]);
  const activityNow = useMemo(() => currentActivity(steps, nowMs), [steps, nowMs]);

  useEffect(() => {
    onRunningChange?.(running);
  }, [onRunningChange, running]);

  const [agents, setAgents] = useState<AgentProviderInfo[]>([]);
  const [scanning, setScanning] = useState(false);
  const [selectedAgentId, setSelectedAgentId] = useState<string>("antigravity");
  const [selectedModel, setSelectedModel] = useState<string>("Gemini 4 Neon");
  const [selectedEffort, setSelectedEffort] = useState<string>("High");
  const [connectNotice, setConnectNotice] = useState<string | null>(null);

  const [popoverOpen, setPopoverOpen] = useState(false);
  const [activeSubmenu, setActiveSubmenu] = useState<"model" | "effort" | null>("model");

  const [skills, setSkills] = useState<SkillSummary[]>([]);
  const [activeSkill, setActiveSkill] = useState<LoadedSkill | null>(null);

  const pickerAnchorRef = useRef<HTMLDivElement | null>(null);

  const activeProvider = useMemo(
    () => agents.find((a) => a.id === selectedAgentId) ?? agents[0] ?? null,
    [agents, selectedAgentId]
  );

  const activeModelOption = useMemo(() => {
    if (!activeProvider) return null;
    return (
      activeProvider.models.find((m) => m.id === selectedModel) ??
      activeProvider.models[0] ??
      null
    );
  }, [activeProvider, selectedModel]);

  const availableEfforts = useMemo(() => {
    if (activeModelOption?.efforts && activeModelOption.efforts.length > 0) {
      return activeModelOption.efforts;
    }
    return activeProvider?.efforts ?? ["Low", "Medium", "High"];
  }, [activeModelOption, activeProvider]);

  const persistSelection = useCallback((agentId: string, model: string, effort: string) => {
    try {
      localStorage.setItem(
        AGENT_SEL_STORAGE_KEY,
        JSON.stringify({ agentId, model, effort } satisfies SavedAgentSelection)
      );
    } catch {
      // ignore
    }
  }, []);

  const refreshAgents = useCallback(async (autoConnectDetected = false, forceRefresh = false) => {
    setScanning(true);
    try {
      const list = await desktopBridge.discoverAgents(forceRefresh);
      setAgents(list);

      const saved = loadSavedSelection();
      const preferred =
        (saved && list.find((a) => a.id === saved.agentId && a.detected)) ||
        list.find((a) => a.id === "antigravity" && a.detected) ||
        list.find((a) => a.id === "codex" && a.detected) ||
        list[0];

      if (preferred) {
        const nextModel =
          saved &&
          saved.agentId === preferred.id &&
          preferred.models.some((m) => m.id === saved.model)
            ? saved.model
            : preferred.defaultModel;
        const nextEffort =
          saved && saved.agentId === preferred.id && preferred.efforts.includes(saved.effort)
            ? saved.effort
            : preferred.defaultEffort;

        setSelectedAgentId(preferred.id);
        setSelectedModel(nextModel);
        setSelectedEffort(nextEffort);

        // 启动时对本机已探测到的 Codex / Antigravity 自动链接本地 MCP
        if (autoConnectDetected && isTauriRuntime()) {
          const toConnect = list.filter((a) => a.detected && !a.mcpConnected);
          for (const target of toConnect) {
            desktopBridge
              .autoConnectAgent(target.id)
              .then((res) => {
                if (res.connected) {
                  setConnectNotice(res.message);
                  setAgents((prev) =>
                    prev.map((a) => (a.id === target.id ? { ...a, mcpConnected: true } : a))
                  );
                }
              })
              .catch(() => {});
          }
        }
      }
    } finally {
      setScanning(false);
    }
  }, []);

  useEffect(() => {
    refreshAgents(true);
    desktopBridge
      .listSkills()
      .then(setSkills)
      .catch(() => {});
  }, [refreshAgents]);

  useEffect(() => {
    if (!running) {
      setElapsedSec(0);
      setCancelling(false);
      return;
    }
    setElapsedSec(0);
    const timer = window.setInterval(() => {
      setElapsedSec((s) => s + 1);
    }, 1000);
    return () => window.clearInterval(timer);
  }, [running]);

  useEffect(() => {
    if (!popoverOpen && !skillPopoverOpen) return;
    const onPointerDown = (e: PointerEvent) => {
      if (pickerAnchorRef.current && !pickerAnchorRef.current.contains(e.target as Node)) {
        setPopoverOpen(false);
        setSkillPopoverOpen(false);
      }
    };
    window.addEventListener("pointerdown", onPointerDown);
    return () => window.removeEventListener("pointerdown", onPointerDown);
  }, [popoverOpen, skillPopoverOpen]);

  const handleSelectAgent = async (provider: AgentProviderInfo) => {
    // 内置 Agent 未设置 API Key 时打开设置
    if (provider.id === "builtin" && !provider.detected) {
      setBuiltinSettingsOpen(true);
      setPopoverOpen(false);
      return;
    }
    if (!provider.detected) return;
    const nextModel = provider.defaultModel;
    const nextEffort = provider.defaultEffort;
    setSelectedAgentId(provider.id);
    setSelectedModel(nextModel);
    setSelectedEffort(nextEffort);
    setActiveSubmenu("model");
    persistSelection(provider.id, nextModel, nextEffort);
    if (provider.id === "builtin") {
      setConnectNotice(`已切换到 ${provider.name}（OpenCut 直接调用模型，无需外部 CLI）`);
      return;
    }

    try {
      const res = await desktopBridge.autoConnectAgent(provider.id);
      setConnectNotice(res.message);
      setAgents((prev) =>
        prev.map((a) => (a.id === provider.id ? { ...a, mcpConnected: res.connected } : a))
      );
    } catch (err) {
      setConnectNotice(`自动链接失败: ${String(err)}`);
    }
  };

  const handleSelectModel = (modelId: string) => {
    setSelectedModel(modelId);
    const modelOpt = activeProvider?.models.find((m) => m.id === modelId);
    const nextEfforts = modelOpt?.efforts ?? activeProvider?.efforts ?? [];
    const nextEffort =
      nextEfforts.length > 0 && !nextEfforts.includes(selectedEffort)
        ? modelOpt?.defaultEffort || nextEfforts[0]
        : selectedEffort;
    setSelectedEffort(nextEffort);
    persistSelection(selectedAgentId, modelId, nextEffort);
  };

  const handleSelectEffort = (effort: string) => {
    setSelectedEffort(effort);
    persistSelection(selectedAgentId, selectedModel, effort);
  };

  const handleLoadSkill = async (slug: string) => {
    if (!slug) {
      setActiveSkill(null);
      return;
    }
    const loaded = await desktopBridge.loadSkill(slug);
    if (loaded) setActiveSkill(loaded);
  };

  const handleCancelRunning = async () => {
    if (!running || cancelling) return;
    setCancelling(true);
    try {
      await desktopBridge.cancelExternalAgentTurn();
    } catch {
      // ignore
    }
  };

  const handleSubmit = async (rawPrompt?: string) => {
    const prompt = (rawPrompt ?? input).trim();
    if (!prompt || running) return;
    setInput("");
    setPopoverOpen(false);
    setMessages((prev) => [...prev, { id: `u_${Date.now()}`, role: "user", text: prompt }]);
    stepsRef.current = [];
    setSteps([]);
    const turnStarted = Date.now();
    setRunning(true);

    try {
      if (isTauriRuntime() && activeProvider?.detected) {
        const latestDoc = onBeforeExternalTurn ? await onBeforeExternalTurn() : doc;
        const res = await desktopBridge.runExternalAgentTurn({
          agentId: selectedAgentId,
          model: selectedModel,
          effort: selectedEffort,
          prompt,
          projectId: latestDoc.id,
          playheadFrame: getPlayheadFrame(),
          skillContent: activeSkill?.content ?? null,
        });
        setMessages((prev) => [
          ...prev,
          {
            id: `a_${Date.now()}`,
            role: "assistant",
            text: res.reply || "已完成。",
            meta: `${activeProvider.name} · ${activeModelOption?.label ?? selectedModel} · ${selectedEffort}`,
            steps: stepsRef.current,
            elapsedSec: Math.round((Date.now() - turnStarted) / 1000),
          },
        ]);
      } else {
        // 浏览器预览模式或本机未安装 CLI 时自动平滑回退本地 Draft 意图引擎
        const res = runLocalIntentTurn(doc, prompt, getPlayheadFrame());
        setMessages((prev) => [
          ...prev,
          { id: `a_${Date.now()}`, role: "assistant", text: res.reply, meta: "本地 Draft 兜底" },
        ]);
        if (res.proposal) onSetPendingProposal(res.proposal);
      }
    } catch (err) {
      setMessages((prev) => [
        ...prev,
        {
          id: `e_${Date.now()}`,
          role: "assistant",
          text: `执行失败：${String(err)}`,
          steps: stepsRef.current,
          elapsedSec: Math.round((Date.now() - turnStarted) / 1000),
        },
      ]);
    } finally {
      setRunning(false);
    }
  };

  return (
    <div className="agent-panel">
      {connectNotice && (
        <div className="agent-connect-toast" onClick={() => setConnectNotice(null)}>
          <span className="status-dot green" />
          <span>{connectNotice}</span>
        </div>
      )}

      <div className="agent-messages">
        {messages.map((m) => (
          <div key={m.id} className={`chat-bubble ${m.role}`}>
            {m.meta && <div className="chat-meta">{m.meta}</div>}
            {m.steps && m.steps.length > 0 && (
              <details className="agent-steps-done">
                <summary>
                  执行过程（{m.steps.filter((x) => x.kind === "tool").length} 步
                  {m.elapsedSec !== undefined ? `，用时 ${m.elapsedSec}s` : ""}
                  {m.steps.some((x) => x.status === "error") ? `，${m.steps.filter((x) => x.status === "error").length} 步出错` : ""}）
                </summary>
                <ActivityList steps={m.steps} />
              </details>
            )}
            {m.text}
          </div>
        ))}

        {running && steps.length > 0 && (
          <div className="agent-steps-live">
            <ActivityList steps={steps} nowMs={nowMs} />
            <div ref={stepsEndRef} />
          </div>
        )}

        {pendingProposal && (
          <div className="draft-card">
            <div className="draft-card-head">
              <strong>{pendingProposal.engine === "mcp-draft" ? "AI 草稿（尚未改动工程）" : "待审阅 Draft 提案"}</strong>
              <span className="kind-tag video">
                {pendingProposal.engine === "mcp-draft"
                  ? `${pendingProposal.steps.length} 项变更`
                  : `${pendingProposal.actions.length} 步改动`}
              </span>
            </div>
            <ul className="draft-steps">
              {pendingProposal.steps.map((s, idx) => (
                <li key={idx}>{s}</li>
              ))}
            </ul>
            <div className="draft-actions">
              <button
                className={`btn-xs ${previewingDraft ? "active" : ""}`}
                onClick={onTogglePreviewDraft}
              >
                {previewingDraft ? "退出草稿预览" : "👁 预览草稿"}
              </button>
              <ApproveButton key={pendingProposal.id} onApprove={() => onApproveProposal(pendingProposal)} />
              <button className="btn-xs danger" onClick={onDiscardProposal}>
                丢弃
              </button>
            </div>
          </div>
        )}
      </div>

      <div className="quick-chips">
        <PacingSelect value={pacing} disabled={running} onChange={onPacingChange} />
        {QUICK_PROMPTS.map((q) => (
          <button key={q} className="chip-btn" disabled={running} onClick={() => handleSubmit(q)}>
            {q}
          </button>
        ))}
      </div>

      {builtinSettingsOpen && (
        <BuiltinAgentSettingsPanel
          onClose={() => setBuiltinSettingsOpen(false)}
          onSaved={async (view) => {
            const list = await desktopBridge.discoverAgents(false);
            setAgents(list);
            const builtin = list.find((a) => a.id === "builtin");
            if (builtin && view.hasApiKey) {
              setSelectedAgentId("builtin");
              setSelectedModel(builtin.defaultModel);
              setSelectedEffort(builtin.defaultEffort);
              persistSelection("builtin", builtin.defaultModel, builtin.defaultEffort);
              setConnectNotice(`已保存并切换到 ${builtin.name}`);
              setBuiltinSettingsOpen(false);
            }
          }}
        />
      )}

      {running && (
        <div className="agent-running-bar">
          <span className="running-pulse-dot" />
          <span className="running-label">
            {activeProvider?.name ?? "Agent"} · {activeModelOption?.label ?? selectedModel}{" "}
            {activityNow.text ?? (selectedAgentId === "builtin" && progressStep ? progressStep : "思考中…")}
            {activityNow.idleSec >= 5 ? `（${activityNow.idleSec}s）` : ""} · 第 {activityNow.toolCount} 步 · 已耗时 {elapsedSec}s
          </span>
          <button
            type="button"
            className="agent-stop-btn"
            disabled={cancelling}
            onClick={handleCancelRunning}
            title="终止当前正在执行的外部 Agent 进程"
          >
            {cancelling ? "正在停止…" : "■ 停止"}
          </button>
        </div>
      )}

      {/* 复刻参考图：底部输入框 + 胶囊触发器 + 向上双栏级联选择器（Codex / Antigravity） */}
      <div className="agent-composer" ref={pickerAnchorRef}>
        {popoverOpen && (
          <div className="agent-popover-stack">
            {activeSubmenu === "model" && activeProvider && (
              <div className="agent-submenu-card">
                {activeProvider.models.map((m) => {
                  const isSelected = m.id === (activeModelOption?.id ?? selectedModel);
                  return (
                    <button
                      key={m.id}
                      type="button"
                      className={`agent-menu-row ${isSelected ? "selected" : ""}`}
                      onClick={() => handleSelectModel(m.id)}
                    >
                      <span className="menu-row-label">{m.label}</span>
                      <span className="menu-row-right">
                        {m.isNew && <span className="new-pill">New</span>}
                        {isSelected && <span className="amber-dot" />}
                      </span>
                    </button>
                  );
                })}
              </div>
            )}

            {activeSubmenu === "effort" && activeProvider && (
              <div className="agent-submenu-card effort-menu">
                {availableEfforts.map((eff) => {
                  const isSelected = eff === selectedEffort;
                  return (
                    <button
                      key={eff}
                      type="button"
                      className={`agent-menu-row ${isSelected ? "selected" : ""}`}
                      onClick={() => handleSelectEffort(eff)}
                    >
                      <span className="menu-row-label">{eff}</span>
                      <span className="menu-row-right">
                        {isSelected && <span className="amber-dot" />}
                      </span>
                    </button>
                  );
                })}
              </div>
            )}

            <div className="agent-main-card">
              <div className="agent-card-header">
                <span>Agent 选择</span>
                <button
                  type="button"
                  className={`icon-refresh-btn ${scanning ? "spinning" : ""}`}
                  onClick={() => refreshAgents(true, true)}
                  title="重新拉取本机 Codex / Antigravity 最新模型列表并同步 MCP"
                >
                  ↻
                </button>
              </div>

              <div className="agent-provider-list">
                {agents.map((provider) => {
                  const isSelected = provider.id === selectedAgentId;
                  return (
                    <button
                      key={provider.id}
                      type="button"
                      disabled={!provider.detected && provider.id !== "builtin"}
                      className={`agent-menu-row ${isSelected ? "selected" : ""}`}
                      onClick={() => handleSelectAgent(provider)}
                      title={
                        provider.detected
                          ? `${provider.binaryPath ?? provider.name} · ${
                              provider.mcpConnected ? "MCP 已自动链接" : "点击自动链接 MCP"
                            }`
                          : `未在本机检测到 ${provider.name} CLI`
                      }
                    >
                      <span className="menu-row-left">
                        <AgentBrandIcon id={provider.id} />
                        <span className="menu-row-label">{provider.name}</span>
                      </span>
                      <span className="menu-row-right">
                        {!provider.detected ? (
                          <span className="not-found-tag">{provider.id === "builtin" ? "设置 Key" : "未安装"}</span>
                        ) : isSelected ? (
                          <span className="amber-dot" />
                        ) : provider.mcpConnected ? (
                          <span className="linked-dot" title="MCP 已自动链接" />
                        ) : null}
                      </span>
                    </button>
                  );
                })}
              </div>

              <button
                type="button"
                className="agent-setting-row"
                onClick={() => {
                  setBuiltinSettingsOpen(true);
                  setPopoverOpen(false);
                }}
              >
                <span>内置 Agent（API Key）设置</span>
                <span className="setting-value">
                  <span className="chevron">›</span>
                </span>
              </button>

              <label className="agent-setting-row approval-row" title="开启后 AI 的修改先放进草稿，你预览确认后才写入工程">
                <span>AI 修改需我确认（草稿审批）</span>
                <input
                  type="checkbox"
                  checked={approvalMode === "manual"}
                  onChange={(e) => {
                    const mode = e.target.checked ? "manual" : "auto";
                    setApprovalMode(mode);
                    void desktopBridge.setAgentApprovalMode(mode);
                  }}
                />
              </label>

              <div className="agent-menu-divider" />

              <div className="agent-section-label">设置</div>

              <button
                type="button"
                className={`agent-setting-row ${activeSubmenu === "model" ? "active" : ""}`}
                onMouseEnter={() => setActiveSubmenu("model")}
                onClick={() => setActiveSubmenu((s) => (s === "model" ? null : "model"))}
              >
                <span>模型</span>
                <span className="setting-value">
                  <span>{activeModelOption?.label ?? selectedModel}</span>
                  <span className="chevron">›</span>
                </span>
              </button>

              <button
                type="button"
                className={`agent-setting-row ${activeSubmenu === "effort" ? "active" : ""}`}
                onMouseEnter={() => setActiveSubmenu("effort")}
                onClick={() => setActiveSubmenu((s) => (s === "effort" ? null : "effort"))}
              >
                <span>推理强度</span>
                <span className="setting-value">
                  <span>{selectedEffort}</span>
                  <span className="chevron">›</span>
                </span>
              </button>

              {activeProvider && (
                <div className="agent-mcp-footer">
                  <span className="mcp-link-indicator">
                    <span
                      className={`status-dot ${activeProvider.mcpConnected ? "green" : "amber"}`}
                    />
                    {activeProvider.mcpConnected ? "MCP 已自动链接" : "点击自动链接 MCP"}
                  </span>
                  <button
                    type="button"
                    className="relink-btn"
                    onClick={() => handleSelectAgent(activeProvider)}
                  >
                    重新链接
                  </button>
                </div>
              )}
            </div>
          </div>
        )}

        {skillPopoverOpen && (
          <div className="skill-popover-card" role="menu" aria-label="选择剪辑技能">
            <div className="agent-card-header">
              <span>剪辑技能</span>
              <span className="skill-popover-count">{skills.length} 个可用</span>
            </div>
            <div className="skill-popover-list">
              <button
                type="button"
                className={`skill-menu-row ${!activeSkill ? "selected" : ""}`}
                onClick={() => {
                  void handleLoadSkill("");
                  setSkillPopoverOpen(false);
                }}
              >
                <div className="skill-menu-main">
                  <span className="skill-menu-title">默认通用（自动匹配）</span>
                  <span className="skill-menu-desc">由 Agent 按你的指令自动选用最合适的剪辑技能</span>
                </div>
                {!activeSkill && <span className="amber-dot" />}
              </button>
              {skills.map((s) => {
                const isSelected = activeSkill?.slug === s.slug;
                return (
                  <button
                    key={s.slug}
                    type="button"
                    className={`skill-menu-row ${isSelected ? "selected" : ""}`}
                    onClick={() => {
                      void handleLoadSkill(s.slug);
                      setSkillPopoverOpen(false);
                    }}
                  >
                    <div className="skill-menu-main">
                      <span className="skill-menu-title">
                        {s.title}
                        {s.source === "custom" && <span className="skill-source-tag">自定义</span>}
                      </span>
                      {s.description && <span className="skill-menu-desc">{s.description}</span>}
                    </div>
                    {isSelected && <span className="amber-dot" />}
                  </button>
                );
              })}
            </div>
          </div>
        )}

        <form
          className="composer-box"
          onSubmit={(e) => {
            e.preventDefault();
            handleSubmit();
          }}
        >
          {activeSkill && (
            <div className="composer-active-skill">
              <IconBookOpen size={12} />
              <span className="composer-active-skill-name">{activeSkill.title}</span>
              <button
                type="button"
                className="composer-active-skill-clear"
                onClick={() => void handleLoadSkill("")}
                title="取消锁定技能，恢复默认通用"
                aria-label="取消技能"
              >
                <IconClose size={11} />
              </button>
            </div>
          )}
          <textarea
            className="composer-textarea"
            rows={2}
            placeholder="告诉 Agent 你想怎么剪辑（Enter 发送，Shift+Enter 换行）…"
            value={input}
            disabled={running}
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.shiftKey) {
                e.preventDefault();
                handleSubmit();
              }
            }}
          />
          <div className="composer-footer">
            <button
              type="button"
              className={`agent-pill-trigger ${popoverOpen ? "open" : ""}`}
              onClick={() => {
                setSkillPopoverOpen(false);
                setPopoverOpen((v) => !v);
                setActiveSubmenu("model");
              }}
              title="切换 Codex / Antigravity、模型与推理强度"
            >
              <AgentBrandIcon id={selectedAgentId} />
              <span className="pill-model-name">
                {activeModelOption?.label ?? selectedModel}
              </span>
              <span className="pill-effort">{selectedEffort}</span>
              <span className="pill-caret">{popoverOpen ? "⌄" : "⌃"}</span>
            </button>

            <div className="composer-right-actions">
              <button
                type="button"
                className={`composer-icon-btn ${skillPopoverOpen ? "open" : ""} ${activeSkill ? "active" : ""}`}
                onClick={() => {
                  setPopoverOpen(false);
                  setSkillPopoverOpen((v) => !v);
                }}
                title={activeSkill ? `当前技能：${activeSkill.title}（点击切换）` : "选择剪辑技能（默认通用）"}
                aria-label="选择剪辑技能"
                aria-expanded={skillPopoverOpen}
              >
                <IconBookOpen size={16} />
                {activeSkill && <span className="composer-icon-dot" aria-hidden="true" />}
              </button>

              {running ? (
                <button
                  className="composer-send-btn stop"
                  type="button"
                  disabled={cancelling}
                  onClick={handleCancelRunning}
                  title="停止当前 AI 剪辑任务"
                >
                  ■
                </button>
              ) : (
                <button
                  className="composer-send-btn"
                  type="submit"
                  disabled={!input.trim()}
                  title="发送给当前选中的 Agent"
                >
                  ↑
                </button>
              )}
            </div>
          </div>
        </form>
      </div>
    </div>
  );
}

function ActivityList({ steps, nowMs }: { steps: ActivityStep[]; nowMs?: number }) {
  return (
    <ol className="agent-steps">
      {steps.map((st) =>
        st.kind === "tool" ? (
          <li key={st.id} className={`agent-step tool ${st.status}`}>
            <span className="agent-step-icon">{st.status === "running" ? <span className="agent-step-spinner" /> : st.status === "ok" ? "✓" : "✗"}</span>
            <span className="agent-step-label">
              {st.label}
              {st.detail ? <span className="agent-step-detail"> · {st.detail}</span> : null}
              {st.summary ? <span className={`agent-step-summary ${st.status}`}> — {st.summary}</span> : null}
            </span>
            <span className="agent-step-time">
              {st.status === "running" && nowMs ? formatMs(nowMs - st.startedAt) : st.ms !== undefined ? formatMs(st.ms) : ""}
            </span>
          </li>
        ) : (
          <li key={st.id} className={`agent-step ${st.kind}`}>
            <span className="agent-step-icon">{st.kind === "thinking" ? "💭" : "💬"}</span>
            <span className="agent-step-label">{st.label}</span>
          </li>
        )
      )}
    </ol>
  );
}
