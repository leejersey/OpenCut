import { buildTextClip, makeDraft } from "../editor/commands.ts";
import type { AtomicAction } from "../editor/reducer.ts";
import { getActiveTimeline, type ProjectDoc } from "../editor/types.ts";

export interface LlmConfig {
  baseUrl: string;
  apiKey: string;
  model: string;
}

export interface DraftProposal {
  id: string;
  title: string;
  summary: string;
  steps: string[];
  actions: AtomicAction[];
  baseRevision: number;
  resultDoc: ProjectDoc;
  /** mcp-draft：外部 / 内置 Agent 在草稿会话中的修改，应用 / 放弃走后端 */
  engine: "llm" | "local-intent" | "mcp-draft";
  /** mcp-draft：看到的是草稿的哪一版 */
  draftRevision?: number;
}

export interface AgentTurnResult {
  reply: string;
  proposal: DraftProposal | null;
}

const OPENAI_TOOL_SPECS = [
  {
    type: "function",
    function: {
      name: "add_text_clip",
      description: "在字幕/文字轨添加一条标题或字幕片段",
      parameters: {
        type: "object",
        properties: {
          text: { type: "string" },
          startFrame: { type: "integer" },
          durationInFrames: { type: "integer" },
        },
        required: ["text"],
      },
    },
  },
  {
    type: "function",
    function: {
      name: "split_clip",
      description: "在指定帧切分一个片段",
      parameters: {
        type: "object",
        properties: {
          itemId: { type: "string" },
          splitFrame: { type: "integer" },
        },
        required: ["itemId", "splitFrame"],
      },
    },
  },
  {
    type: "function",
    function: {
      name: "update_clip_style",
      description: "调整片段的亮度/对比度/饱和度、变换、音量或淡入淡出",
      parameters: {
        type: "object",
        properties: {
          itemId: { type: "string" },
          brightness: { type: "number" },
          contrast: { type: "number" },
          saturation: { type: "number" },
          fadeInFrames: { type: "integer" },
          fadeOutFrames: { type: "integer" },
          volume: { type: "number" },
          scale: { type: "number" },
        },
        required: ["itemId"],
      },
    },
  },
  {
    type: "function",
    function: {
      name: "remove_clip",
      description: "删除时间轴上指定的片段",
      parameters: {
        type: "object",
        properties: {
          itemId: { type: "string" },
        },
        required: ["itemId"],
      },
    },
  },
];

function executeToolInDraft(
  draft: ReturnType<typeof makeDraft>,
  playheadFrame: number,
  name: string,
  args: Record<string, unknown>,
  steps: string[]
) {
  const tl = getActiveTimeline(draft.doc);
  if (name === "add_text_clip") {
    const text = String(args.text ?? "OpenCut 标题").trim() || "OpenCut 标题";
    const start =
      typeof args.startFrame === "number" ? Math.max(0, Math.round(args.startFrame)) : playheadFrame;
    const dur =
      typeof args.durationInFrames === "number"
        ? Math.max(15, Math.round(args.durationInFrames))
        : tl.fps * 3;
    const clip = buildTextClip(draft.doc, text, start, dur);
    draft.dispatch({ type: "item.add", item: clip });
    steps.push(`添加文字层「${text}」（${start}..${start + dur} 帧）`);
  } else if (name === "split_clip") {
    const itemId = String(args.itemId ?? tl.selectedId ?? "");
    const splitFrame =
      typeof args.splitFrame === "number" ? Math.round(args.splitFrame) : playheadFrame;
    if (itemId) {
      draft.dispatch({ type: "item.split", itemId, splitFrame });
      steps.push(`在 ${splitFrame} 帧切分片段 ${itemId}`);
    }
  } else if (name === "update_clip_style") {
    const itemId = String(args.itemId ?? tl.selectedId ?? tl.items[0]?.id ?? "");
    const item = tl.items.find((i) => i.id === itemId);
    if (item) {
      const nextFilters = {
        ...item.filters,
        ...(typeof args.brightness === "number" ? { brightness: args.brightness } : {}),
        ...(typeof args.contrast === "number" ? { contrast: args.contrast } : {}),
        ...(typeof args.saturation === "number" ? { saturation: args.saturation } : {}),
      };
      const nextTransform = {
        ...item.transform,
        ...(typeof args.scale === "number"
          ? { scaleX: args.scale, scaleY: args.scale }
          : {}),
      };
      draft.dispatch({
        type: "item.update",
        itemId,
        patch: {
          filters: nextFilters,
          transform: nextTransform,
          ...(typeof args.fadeInFrames === "number"
            ? { fadeInFrames: Math.max(0, Math.round(args.fadeInFrames)) }
            : {}),
          ...(typeof args.fadeOutFrames === "number"
            ? { fadeOutFrames: Math.max(0, Math.round(args.fadeOutFrames)) }
            : {}),
          ...(typeof args.volume === "number" ? { volume: args.volume } : {}),
        },
      });
      steps.push(`更新片段「${item.label ?? item.id}」的视觉/音频参数`);
    }
  } else if (name === "remove_clip") {
    const itemId = String(args.itemId ?? tl.selectedId ?? "");
    if (itemId) {
      draft.dispatch({ type: "item.remove", itemIds: [itemId] });
      steps.push(`删除片段 ${itemId}`);
    }
  }
}

/** 零配置本地意图规划器：未填 API Key 时也能端到端跑通 Agent → Draft 审阅 → 批准应用 */
export function runLocalIntentTurn(
  baseDoc: ProjectDoc,
  prompt: string,
  playheadFrame: number
): AgentTurnResult {
  const tl = getActiveTimeline(baseDoc);
  const draft = makeDraft(baseDoc);
  const steps: string[] = [];
  const lower = prompt.toLowerCase();

  const targetItem =
    tl.items.find((i) => i.id === tl.selectedId) ??
    tl.items.find((i) => playheadFrame >= i.startFrame && playheadFrame < i.startFrame + i.durationInFrames) ??
    tl.items[0] ??
    null;

  // 1. 添加标题 / 字幕
  if (/标题|字幕|文字|title|caption/.test(prompt)) {
    const quoted =
      prompt.match(/[「“"']([^」”"']+)[」”"']/)?.[1] ??
      prompt.replace(/.*(?:标题|字幕|文字|title|caption)\s*/i, "").trim();
    const text = quoted && quoted.length <= 40 ? quoted : "OpenCut AI 剪辑标题";
    executeToolInDraft(
      draft,
      playheadFrame,
      "add_text_clip",
      { text, startFrame: playheadFrame, durationInFrames: tl.fps * 3 },
      steps
    );
  }

  // 2. 分割 / 切分
  if (/分割|切分|剪开|split/.test(lower) && targetItem) {
    const cutFrame =
      playheadFrame > targetItem.startFrame &&
      playheadFrame < targetItem.startFrame + targetItem.durationInFrames
        ? playheadFrame
        : targetItem.startFrame + Math.floor(targetItem.durationInFrames / 2);
    executeToolInDraft(
      draft,
      playheadFrame,
      "split_clip",
      { itemId: targetItem.id, splitFrame: cutFrame },
      steps
    );
  }

  // 3. 调色（通透/提亮/电影/饱和）
  if (/调色|提亮|通透|饱和|对比|电影|grade|bright/.test(lower) && targetItem) {
    const bright = /暗|低调/.test(prompt) ? 0.88 : 1.08;
    const contrast = /电影|对比/.test(prompt) ? 1.14 : 1.06;
    const sat = /黑白/.test(prompt) ? 0.0 : /鲜艳|饱和|通透/.test(prompt) ? 1.18 : 1.1;
    executeToolInDraft(
      draft,
      playheadFrame,
      "update_clip_style",
      {
        itemId: targetItem.id,
        brightness: bright,
        contrast,
        saturation: sat,
      },
      steps
    );
  }

  // 4. 淡入淡出 / 柔和过渡
  if (/淡入|淡出|柔和|fade/.test(lower) && targetItem) {
    executeToolInDraft(
      draft,
      playheadFrame,
      "update_clip_style",
      { itemId: targetItem.id, fadeInFrames: 12, fadeOutFrames: 12 },
      steps
    );
  }

  // 5. 删除选中片段
  if (/删除|去掉|删掉|remove|delete/.test(lower) && targetItem) {
    executeToolInDraft(
      draft,
      playheadFrame,
      "remove_clip",
      { itemId: targetItem.id },
      steps
    );
  }

  const committed = draft.commit();
  if (committed.actions.length === 0) {
    return {
      reply:
        "当前未配置在线 LLM API Key，本地意图引擎可响应「添加标题/字幕」「分割」「通透调色」「淡入淡出」「删除」等指令；也可以在上方填写 OpenAI 兼容 API Key 启用完整大模型工具调用。",
      proposal: null,
    };
  }

  return {
    reply: `已生成剪辑草稿（共 ${committed.actions.length} 步操作）。你可以先点击「预览草稿」在 Rust wgpu 监视器中查看效果，确认无误后再批准应用。`,
    proposal: {
      id: `prop_${crypto.randomUUID().replace(/-/g, "")}`,
      title: prompt.slice(0, 28),
      summary: steps.join("；"),
      steps,
      actions: committed.actions,
      baseRevision: baseDoc.revision,
      resultDoc: committed.resultDoc,
      engine: "local-intent",
    },
  };
}

/** 统一 Agent 回合入口：有 API Key 时走 OpenAI 兼容 Function Calling，否则自动降级本地意图引擎 */
export async function runAgentTurn(
  baseDoc: ProjectDoc,
  prompt: string,
  playheadFrame: number,
  activeSkillContent: string | null,
  llmConfig?: LlmConfig | null
): Promise<AgentTurnResult> {
  if (!llmConfig || !llmConfig.apiKey.trim() || !llmConfig.baseUrl.trim()) {
    return runLocalIntentTurn(baseDoc, prompt, playheadFrame);
  }

  const tl = getActiveTimeline(baseDoc);
  const timelineBrief = {
    fps: tl.fps,
    playheadFrame,
    selectedId: tl.selectedId,
    items: tl.items.map((i) => ({
      id: i.id,
      kind: i.kind,
      trackId: i.trackId,
      startFrame: i.startFrame,
      durationInFrames: i.durationInFrames,
      label: i.label,
      text: i.text,
    })),
  };

  const systemPrompt = [
    "你是 OpenCut 专业 AI 剪辑 Agent。请根据用户需求调用工具修改时间轴，所有改动都会先进入 Draft 沙箱由用户审阅。",
    `当前时间轴状态：${JSON.stringify(timelineBrief)}`,
    activeSkillContent ? `当前已加载剪辑技能：\n${activeSkillContent}` : "",
  ]
    .filter(Boolean)
    .join("\n\n");

  const endpoint = `${llmConfig.baseUrl.replace(/\/$/, "")}/chat/completions`;
  const resp = await fetch(endpoint, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      authorization: `Bearer ${llmConfig.apiKey.trim()}`,
    },
    body: JSON.stringify({
      model: llmConfig.model.trim() || "gpt-4o-mini",
      messages: [
        { role: "system", content: systemPrompt },
        { role: "user", content: prompt },
      ],
      tools: OPENAI_TOOL_SPECS,
      tool_choice: "auto",
    }),
  });

  if (!resp.ok) {
    const errText = await resp.text();
    throw new Error(`LLM 请求失败 (${resp.status}): ${errText.slice(0, 200)}`);
  }

  const data = (await resp.json()) as {
    choices?: Array<{
      message?: {
        content?: string | null;
        tool_calls?: Array<{
          function?: { name?: string; arguments?: string };
        }>;
      };
    }>;
  };
  const msg = data.choices?.[0]?.message;
  const toolCalls = msg?.tool_calls ?? [];

  if (toolCalls.length === 0) {
    return {
      reply: msg?.content || "模型未返回时间轴修改动作。",
      proposal: null,
    };
  }

  const draft = makeDraft(baseDoc);
  const steps: string[] = [];
  for (const tc of toolCalls) {
    const name = tc.function?.name;
    if (!name) continue;
    let parsedArgs: Record<string, unknown> = {};
    try {
      parsedArgs = JSON.parse(tc.function?.arguments || "{}") as Record<string, unknown>;
    } catch {
      parsedArgs = {};
    }
    executeToolInDraft(draft, playheadFrame, name, parsedArgs, steps);
  }

  const committed = draft.commit();
  if (committed.actions.length === 0) {
    return {
      reply: msg?.content || "工具调用未产生有效时间轴改动。",
      proposal: null,
    };
  }

  return {
    reply: msg?.content || `已完成 ${committed.actions.length} 项剪辑提案，请预览草稿后决定是否应用。`,
    proposal: {
      id: `prop_${crypto.randomUUID().replace(/-/g, "")}`,
      title: prompt.slice(0, 28),
      summary: steps.join("；"),
      steps,
      actions: committed.actions,
      baseRevision: baseDoc.revision,
      resultDoc: committed.resultDoc,
      engine: "llm",
    },
  };
}
