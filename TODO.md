# OpenCut 二期及后续演进 TODO 路线图

一期（V1 MVP）已在 `crates/core/src/ext.rs`、`crates/pal` 与 `crates/inference` 预留全部稳定 Trait 入口。以下按业务内聚度划分为 6 个可独立交付的二期 Epic：

## Epic A：更强 Agent、改完自查再汇报与多 Agent 并发剪辑
- [ ] **A1 · Agent 改完自查再汇报（`EditInspector` 实现）**
  - [ ] 时间轴规则校验器：自动检测黑帧空隙、意外重叠、音画不同步、音频削波、字幕超长/越界。
  - [ ] 视觉级自检：自动抽取关键改动帧拼图调用 VLM 审查，异常自动回炉修剪（最多 N 轮）后再输出验收汇报。
- [ ] **A2 · 多 Agent 并发剪辑（`TimelineLockManager` 实现）**
  - [ ] 逻辑时间锚点（按 Clip ID / 词级 ID 绑定关联素材，规避上游删减偏移）。
  - [ ] 按轨道/语义角色派发子 Agent（粗剪、B-Roll、字幕包装并行在隔离 Draft 分支编辑）与确定性合并求解器。
- [ ] **A3 · 双向 MCP（`McpClientRegistry` 实现）**
  - [ ] 内置 MCP Client，支持桌面端内置 Agent 挂载并调用外部 MCP 工具（素材库、文档、ComfyUI、发布工具等）。

## Epic B：本地离线模型中心、字幕翻译与云端任务引擎
- [ ] **B1 · 本地模型管理中心**：模型清单、SHA256 校验、断点续传下载、LRU 显存/统一内存自动卸载。
- [ ] **B2 · 更多离线模型包**：人像抠像（RMBG / MODNet / SAM2 输出 Alpha 蒙版入 `wgpu`）、音频降噪与人声分离（DeepFilterNet / Demucs）。
- [ ] **B3 · 字幕翻译引擎**：上下文感知多语种翻译、术语锁定、双语字幕排版与时间轴自适应重排。
- [ ] **B4 · 云端素材异步任务队列（`CloudJobProvider` 实现）**：生图/生视频/语音/配乐任务提交、轮询、断点恢复与成本账本。

## Epic C：剪辑工作流与丰富资产库
- [ ] **C1 · 剪辑工作流（`WorkflowExecutor` 实现：“剪法存一次，素材随便换”）**
  - [ ] 抽象工程为参数化 `WorkflowTemplateSpec`（Slot 占位符 + 节奏/卡点约束 + 字幕/调色预设 + 关联 Skill）。
  - [ ] 一键绑定新素材并按时长自动重剪套用。
- [ ] **C2 · 资产库扩容**：更多场景 `SKILL.md`、参数化动效卡（WGSL/离屏透明预烘焙）与动态贴纸包。

## Epic D：插件中心与四大核心插件（`PluginHost` 实现）
- [ ] **D1 · 插件规范与沙箱宿主**：`plugin.json` 能力声明、UI 挂载、启停管理与本地/云端推理桥接。
- [ ] **D2 · 声音克隆插件**（音色管理 + 文本配音直落音频轨）
- [ ] **D3 · 数字分身插件**（人物底片 + 口型同步/数字人片段生成）
- [ ] **D4 · AI 配乐插件**（情绪/BPM/时长定制配乐 + 自动闪避 Ducking）
- [ ] **D5 · 短剧画布插件**（节点式分镜工作台：剧本拆镜 → 角色/场景一致性资产 → 批量抽卡 → 一键入轴精剪）

## Epic E：编录一体（`CaptureBackend` 实现）
- [ ] **E1 · 多路同步录制**：macOS `ScreenCaptureKit` + 摄像头 + 系统音频 + 麦克风同步采集，同步记录鼠标轨迹与点击事件。
- [ ] **E2 · 录完即入轴**：自动多轨落盘入工程，可选一键触发本地转写与自动粗剪/屏幕聚焦缩放。

## Epic F：专业 GPU 调色台、Windows 完整适配与商业级分发
- [ ] **F1 · Rust GPU 专业调色台**：色轮（Lift/Gamma/Gain）、RGB/HSL 曲线、3D `.cube` LUT 管理与 GPU 实时示波器（Waveform / Vectorscope / 直方图）。
- [ ] **F2 · Windows 平台完整适配**：补齐 `crates/pal/src/windows.rs`（DX12、`h264_nvenc`/`h264_mf`、WGC/WASAPI 采集、CUDA/DirectML 推理）与 Windows CI。
- [ ] **F3 · 自动更新与双平台签名公证**：接入 Tauri Updater 差分自动更新、Apple Notarization 与 Windows Authenticode 流水线。
