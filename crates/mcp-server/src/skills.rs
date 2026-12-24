//! 内置与用户自定义 `SKILL.md` 按需发现与加载器（对齐 OpenChatCut 技能体系）

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillSummary {
    pub slug: String,
    pub title: String,
    pub description: String,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedSkill {
    pub slug: String,
    pub title: String,
    pub source: String,
    pub content: String,
}

struct BuiltinSkill {
    slug: &'static str,
    title: &'static str,
    description: &'static str,
    content: &'static str,
}

const BUILTIN_SKILLS: &[BuiltinSkill] = &[
    BuiltinSkill {
        slug: "content-edit-guide",
        title: "完整故事精剪（先分析方案再删冗余）",
        description: "保留全片完整故事线（起承转合不割裂），通读从头到尾全稿，只识别并删除真正不重要的冗余/跑题/重复/冷场，先出覆盖全片的删减方案等用户确认，再以减法落刀与去气口自查。",
        content: r#"# 完整故事精剪指南（content-edit-guide）

## 第一铁律：保完整故事线做减法，严禁剪成高光碎片！
你的目标是让成片**故事完整、前因后果清晰、节奏紧凑好听**，**绝不是**从视频里只截取 2~3 段高光做成摘要切片：
- **必须保留完整叙事弧线（起 → 承 → 转 → 合）**：背景铺垫、人物/问题起因、关键提问与追问、核心展开/案例推导、转折与最终结论/收尾，**每个承上启下的环节都必须完整保留**；
- **默认保持原时间顺序**，不要擅自拆散或打乱故事顺序（除非用户明确要求前置 Hook 或调序）；
- **不设任何压缩比例目标**：该留 80% 就留 80%，该留 60% 就留 60%，**绝不为了凑「精简多少」而砍掉故事必要环节**；
- **判断标准只有一条**：观众没看过原片，只看剪完的成片，能不能从头到尾顺畅听懂整个故事，且不觉得拖沓跑题。

## 保留 vs 删除红线（只删真正不重要的部分）
- **必须保留**：
  - 交代背景、前提、人物关系与问题起因的铺垫；
  - 推动故事或连麦讨论往前走的提问、细节追问、关键回应与案例；
  - 支撑结论的推理过程、核心建议、情绪转折与自然收尾。
- **只删除以下「删掉后完全不影响故事完整与理解」的内容**：
  1. **设备/冷场/杂务**：试麦、等连麦、调音量、找页面、长时间沉默等待；
  2. **纯离题插曲**：读与主线无关的弹幕、闲聊跑题、与当前故事毫无关系的插科打诨；
  3. **重复车轱辘话**：同一个意思反复绕圈讲多遍时，**保留最清晰完整的那一遍**，删掉多余复述；
  4. **明显失败重拍/无效口误**：说一半推倒重来的废段。
- **存疑必留**：拿不准某段是不是故事必要铺垫时，**一律保留**（可在方案中标为「可选精简」请用户拍板，绝不擅自删除）。

## 第一阶段：通读全片并输出《完整故事删减方案》（本轮严禁改动时间轴！）
1. **通读从头到尾完整脚本**：调用 `read_script({ includeTimecodes: true })`（若未转写先调用 `transcribe_asset_local`）。必须通读到最后一段，**严禁只看前一部分就下结论**。
2. **用减法（`dropSegments`）干跑核对时长（只读）**：将准备删除的不重要段落整理为 `dropSegments`，调用 `apply_script({ preview: true, dropSegments: [...] })` 算出准确的原片时长与预计成片时长（**不要传 `preview: false`**，也不要用 `keepSegments` 只截几小块）。
3. **向用户输出清晰方案并暂停等待确认**（全程用自然时间段 `mm:ss–mm:ss`，**禁止暴露 `[s12]` 等内部 ID**）：
   - **一、完整故事脉络**（3~5 句话按「起因 → 发展/关键节点 → 结果」概括全片，确认故事头尾完整）；
   - **二、保留的完整主线（覆盖从 00:00 到结尾）**：按时间顺序列出保留的每一幕（`时间段｜故事环节｜核心内容`），确保无断层、无跳步；
   - **三、建议删除的不重要内容（减法清单）**：逐条列出拟删段落（`时间段｜内容摘要｜类型（冷场杂务 / 离题闲聊 / 重复车轱辘 / 失败重拍）｜删掉为何不影响故事理解`）；
   - **四、时长变化与确认**：给出「原片 `mm:ss` → 预计成片 `mm:ss`」，询问用户：「这几处不重要的内容按此删除，还是有哪段需要留下来 / 额外删掉？」——**等用户回复确认后再动手**。

## 第二阶段：用户确认后执行（减法落刀 → 清气口空白 → 自查）
1. **以减法 `dropSegments` 精准剔除已确认的不重要段落**：
   - 调用 `apply_script({ dropSegments: [...], syncCaptions: true })`（仅当用户明确要求重排顺序或前置 Hook 时才用 `keepSegments`），保证未被点名删除的故事主线 100% 完整保留并同步 C1 字幕。
2. **清理气口、真实波形死寂与固定语气词**：
   - 调用 `clean_script({ only: "fillers,silence" })`，分档压缩停顿并按真实音频波形切除片段内部死寂空白。
3. **局部口误细修（按需）**：
   - 重新 `read_script({ showSilence: true })`，如保留主线内仍有明显卡壳/口误，用 `timelineMd` 行内 `~~删词~~` + `apply_script` 做最小改动（只在停顿处下刀，不删连读词）。
4. **改完必自查（最多 3 轮）**：
   - 调用 `validate_timeline` 检查切点声音（`CUT_IN_SPEECH` → `refine_cuts`、`LONG_SILENCE_IN_CLIP` → `clean_script`）与结构问题；
   - 调用 `view_timeline_frames({ cuts: true })` 抽检切点画面；
   - 用白话汇报删除了哪些不重要段落、完整主线是否连贯、时长变化与自查结果。
"#,
    },
    BuiltinSkill {
        slug: "talking-head-guide",
        title: "口播精剪与文档式剪辑（听感自然优先）",
        description: "分档压缩停顿、只在停顿处下刀、切点吸附真实静音，改完用切点声音质检（吞字/粘连/节奏）自查再汇报。",
        content: r#"# 口播精剪指南（talking-head-guide）

## 总原则：听感自然优先于删得多
观众听到的是声音。宁可多留一个气口，也不要吞字、抢话、节奏像机器。拿不准是否伤语义或伤听感时，**宁留勿删**。

## 执行顺序
1. **确认逐字稿**：`read_script`；提示未转写时先 `transcribe_asset_local`。
2. **机械清理（有明显长停顿 / 固定口癖时）**：
   - `clean_script({ only: "fillers,silence" })`。
   - `compress:N` 是**分档压缩**：句内停顿约 0.5N~0.8N、短语间 0.8N~1.3N、句间 1.3N~1.7N（按听感计算，换气与句尾余音都算停顿），原停顿越长压缩后仍相对越长，节奏有层次。
   - 选档：一般不传 `silence`，默认按用户设置的松紧偏好；用户本次要求更紧或更松时才传（紧凑 120 / 标准 160 / 舒缓 300，还嫌松就 90）。
   - **不要用** `max:N` / `maxPauseSeconds`（统一封顶，所有停顿一样长，节奏机械），除非用户明确要求极致紧凑。
   - 只删确定无意义的口癖（呃 / 额 / um / uh），**绝不碰**「然后 / 就是 / 所以 / 但是 / 对 / 那个」等连接词。
3. **重读后语义精剪**：`clean_script` 会重排时间轴，必须重新 `read_script({ showSilence: true })` 拿最新 `timeline.md`，再按下列下刀规则编辑：
   - **只在停顿处下刀**：优先整句、整短语删除（以逗号 / 句号为界）。句中只删前后都有停顿的独立口癖或卡壳重复。
   - **不删与前后字连读的词**：句子中间删一个连读的词会吞字、语调断裂，这种词宁可保留。
   - **连读的重复用 `fix_repeats`**：「我去我去招人」中间没有停顿，`apply_script` 剪不干净。放在其他删减都做完之后：先 `fix_repeats()` 列出疑似，逐条读 `context` 判断，只把口误的 `id` 传回 `fix_repeats({ ids })`；叠词（通通、慢慢）、强调、「业务发展随着业务发展」这类正常行文不删。返回 `kept` 的是接不干净、已保留原样的，不要再用 `apply_script` 硬删，汇报时说明即可。
   - **重拍只留一遍**：保留最后一遍完整说对的，整段删掉失败尝试；**不要把两遍各取半句拼起来**（语气、音量、距离不一致）。
   - **停顿要有层次**：句内 80~130ms、短语间 130~210ms、句间 210~270ms、换话题 / 段落可到 400ms；用 `[silence=1.2s→0.5s]` 精调时遵守这个层次，不要一律压到同一个值。
   - **收口**：删完口误重拍后再跑一次同档 `clean_script`，收掉删除处留下的空档。
   - **调换语序只移动完整句子**，并确认调换后上下文衔接成立。
   - **严禁改写或编造**源口播里不存在的词。
4. **原子提交**：`apply_script({ timelineMd, syncCaptions: true })`。默认已开启 `snapToSilence`（切点吸附到真实静音，修正 ASR 时间戳偏早造成的吞字）和 `rippleLinkedTracks`（B-Roll / 音乐 / 标记跟随联动），**不要关闭**。
5. **镜头缩放、转场与调色（按需，放在最后一次 `apply_script` / `clean_script` / `refine_cuts` 之后）**：
   - 单机位口播跳剪多时，用 `apply_zoom({ preset: "punch-in", jumpCuts: true })` 在跳剪处交替推近约 12%，用景别变化掩盖跳剪；多机位或画面已有构图变化时不要用。
   - 开场 Hook、金句可对单个片段用 `push-in-fast`（快速推近后保持）；长段落可用 `slow-zoom-in` 增加画面呼吸感，幅度保持在 0.06~0.1，避免晃眼。
   - 人脸不在画面上中部时传 `anchorX` / `anchorY`，以 `view_timeline_frames` 抽帧确认没有切掉头顶 / 下巴。
   - 口播跳剪**不加转场**（硬切 + 切点吸附最自然）；只在换话题 / 段落切换处用 `set_transition`，优先 `dip-black` 或 `crossfade`，0.3~0.6s。
   - 多人对话 / 访谈在换人切点可用 `jl_cut`：`J`（下一个人的声音先进 0.3~0.8s）让接话更自然，`L`（上一个人的声音延续，画面先切到听者反应）；单人口播跳剪不要用。`jl_cut` 会自动 `detach_audio`，不满意用 `reattach_audio` 恢复。
   - 重剪会重建口播片段并清除旧转场与缩放动画，所以这些包装要在剪辑定稿后再加。
   - 需要统一色调时用 `update_clip({ itemId, lutPath, lutStrength })` 套 `.cube` LUT，强度一般 0.6~0.9。
   - 用户提供了背景音乐时用 `add_background_music({ assetId })`：自动铺满、循环、首尾淡化并开启自动闪避（人声出现时压低 12dB）；不要手动把音乐压到很小的固定音量。
   - 多人访谈需要区分说话人时先调用 `diarize_speakers({ numSpeakers })`；要做短视频切片时参考 `highlight-clips` 技能。
   - 字幕：用 `set_caption_style` 选预设（竖屏短视频常用 `big-center`，横屏口播常用 `clean` / `boxed`），再调用 `auto_place_captions()` 让字幕避开人脸（画中画 / 摄像头小窗也会被检测）。
   - **最后一步**调用 `normalize_loudness()`：人声统一到 -16 LUFS、背景音乐到 -28 LUFS，避免成片忽大忽小或人声被音乐盖住。
6. **改完必须自查（最多 3 轮修复）**：
   - `validate_timeline`，重点看 `audioCutStats` 与 `issues`：
     - `CUT_IN_SPEECH`：切点吞字，但附近有真实静音 → 调用 `refine_cuts`。
     - `CUT_IN_CONNECTED_SPEECH`：切点落在连读中，吸附修不好 → 回到 `timeline.md` 把该处删除扩展到完整短语 / 句子边界，再 `apply_script`。
     - `CUT_PAUSE_TOO_SHORT`：前后两句粘连像抢话 → 放宽该处停顿或保留换气。
     - `PAUSES_TOO_UNIFORM`：节奏机械 → 改用分档 `compress` 重做停顿。
     - 达标线：`cutsInSpeech` 为 0（或只剩向用户说明过的个别处）、`pausesTooShort` 尽量为 0、`pauseVariation` ≥ 0.2；且 `blockerCount == 0`。
   - `read_script` 重读观众实际会听到的台词，检查断句、丢主语、逻辑跳跃。
   - `view_timeline_frames({ cuts: true })` 抽检切点画面，按 `cutOffset` 翻页直到覆盖全部切点。
7. **白话汇报**：说明删改了哪些口播内容、时长变化，以及切点质检结果（例如「全部 120 个切点都落在自然停顿上，无吞字」）；**禁止**向用户输出 `[s3]`、`clip_xxx` 等内部 ID。
"#,
    },
    BuiltinSkill {
        slug: "talking-head-rough-cut",
        title: "口播粗剪与节奏收紧（兼容别名）",
        description: "去除气口、口误与重拍，分档压缩停顿，切点吸附真实静音并用声音质检自查。",
        content: r#"# 口播粗剪与节奏收紧（talking-head-rough-cut）

完整规则见 `talking-head-guide`，核心要点：
1. `read_script`（未转写先 `transcribe_asset_local`）。
2. 有长气口或 `呃/额/um/uh` 时：`clean_script({ only: "fillers,silence" })`（分档压缩，保留句内短、句间长的节奏；不要用 `max:` 统一封顶），然后重新 `read_script`。
3. 在 `timeline.md` 中用 `~~...~~` 删口误与失败重拍：只在停顿处下刀、优先整句整短语、重拍只留最后完整的一遍、保留新句前的换气；`apply_script({ timelineMd, syncCaptions: true })`。一口气说出来的连读重复用 `fix_repeats`（先列出、判断后传 ids）。
4. `validate_timeline` 自查：`CUT_IN_SPEECH` → `refine_cuts`；`CUT_IN_CONNECTED_SPEECH` → 把删除扩到完整短语再 `apply_script`；`CUT_PAUSE_TOO_SHORT` → 放宽停顿；再 `view_timeline_frames({ cuts: true })` 翻页抽检全部切点，达标后白话汇报。
"#,
    },
    BuiltinSkill {
        slug: "highlight-clips",
        title: "访谈 / 长视频高光切片",
        description: "说话人识别 + 高光候选挑选，把长口播 / 访谈切成多条独立短视频，并按口播规范精剪与自查。",
        content: r#"# 访谈 / 长视频高光切片（highlight-clips）

1. **逐字稿**：`read_transcript`；未转写先 `transcribe_asset_local`。
2. **多人访谈先做说话人识别**：`diarize_speakers({ numSpeakers })`——已知人数务必传入（两人访谈传 2）；之后 `read_transcript` 每段带 `speaker`，`read_script` 返回 `rowSpeakers`。音色很接近的同性别说话人可能被合并，结果明显不对时告知用户。
3. **挑高光**：`find_highlights({ minSec, maxSec, count })`（竖屏短视频常用 20~60s）。逐条阅读候选的 `text` 与 `reasons`，结合语义自行判断：
   - 要有完整的观点 / 故事 / 金句，开头 3 秒能抓人；不要选半截话、纯寒暄、需要上下文才看得懂的片段；
   - 访谈优先「问题 + 完整回答」，或嘉宾独立成段的观点；
   - 候选不理想时调整时长范围或从逐字稿里自己定位更好的区间。
4. **生成切片**：对每个选中的片段调用 `create_highlight_timeline({ startSec, endSec, name })`，名称用一句话概括内容（例：「为什么剪辑要先删口误」）。每次调用会切换到新时间轴。
5. **竖屏发布**：需要 9:16 短视频（抖音 / 视频号），或 `validate_timeline` 报 `CANVAS_ORIENTATION`（竖拍素材用着横屏画布）时，在每条切片时间轴上调用 `reframe_timeline({ aspect: "9:16", inPlace: true })`：口播画面自动填满并跟随主讲人脸；录屏 + 小摄像头窗这类内容会完整保留画面（结果里 `assets[].mode` 会说明）。
6. **逐条精剪**：在每条新时间轴上按 `talking-head-guide` 规范做 `clean_script` / `apply_script` 精剪、字幕样式与避脸、需要时跳剪推近，最后 `validate_timeline` 自查。
7. **汇报**：列出生成了哪几条切片（名称、时长、一句话内容），说明用户可在时间轴工具栏的下拉框切换查看。
"#,
    },
    BuiltinSkill {
        slug: "cut-review",
        title: "成片审片与改完自查（Cut Review）",
        description: "对当前成片执行结构化技术质检与切点声音质检（吞字/粘连/节奏）、切点抽帧与字幕核对，输出带证据锚点的审片结论。",
        content: r#"# 成片审片与自查（cut-review）

1. 调用 `validate_timeline` 获取确定性质检报告：
   - 画面 / 结构：主轨黑缝与开头黑场、同轨重叠、缺失素材、超长字幕、残留长停顿、跳剪切点帧列表；画面看不见（透明 / 跑出画布 / 过小 / 裁得太多）、关键帧落在片段外、极短碎片、复合片段缺失或为空、视频结束后仍有声音或叠加画面、低帧率素材慢放卡顿；
   - **声音**（`audioCutStats` + issues）：切在发音中（`CUT_IN_SPEECH` 可吸附修复 / `CUT_IN_CONNECTED_SPEECH` 需改剪辑决策）、停顿过短粘连（`CUT_PAUSE_TOO_SHORT`）、停顿过于均匀（`PAUSES_TOO_UNIFORM`）、分离原声与画面错位（`AV_OUT_OF_SYNC`）、混音爆音（`AUDIO_CLIPPING`，附 `audioPeakDb`）。
2. 调用 `read_captions` 检查 C1 字幕是否有错字、超长行（>22 字）或与口播不同步。
3. 看图：`view_timeline_frames({ cuts: true })` 按 `cutOffset` 翻页查看全部跳剪切点前后画面，确认无黑屏、无遮脸；本轮做过画面修改时再用 `view_timeline_frames({ changes: true })` 查看每处改动的开头 / 中间 / 结尾。
4. 若发现问题且用户要求修复：机械问题直接 `fix_timeline_issues`；吞字优先 `refine_cuts`；连读处与停顿问题用 `apply_script` / `clean_script` 做最小改动；爆音降音量或 `normalize_loudness`；字幕用 `edit_captions`。改完再次 `validate_timeline` 复核。
5. 汇报结论分「已通过 / 待修复 / 可选优化」，每条附具体时间码证据，绝不笼统敷衍。
"#,
    },
    BuiltinSkill {
        slug: "color-quick-grade",
        title: "快速通透调色",
        description: "基于 Rust wgpu GPU 管线微调亮度、对比度与饱和度，提升通透感。",
        content: r#"# 快速通透调色（color-quick-grade）

1. 先用 `view_timeline_frames` 查看当前画面亮度与色彩倾向。
2. 通过 `update_clip` 适度调整 `filters`：通透人像建议 `brightness: 1.06`, `contrast: 1.08`, `saturation: 1.12`。
3. 修改后再次抽帧确认高光未过曝、肤色自然。
"#,
    },
    BuiltinSkill {
        slug: "caption-packaging",
        title: "字幕校对与标题卡包装",
        description: "同步词级对齐字幕、精简超长行并添加开场标题卡。",
        content: r#"# 字幕校对与标题卡包装（caption-packaging）

1. 先调 `read_captions` 检查 C1 字幕；若刚做过口播剪辑，先调 `edit_captions({ action: "sync_from_transcript" })` 让字幕与当前画面毫秒对齐。
2. 控制单条字幕不超过 22 个中文字符，错字用 `edit_captions({ action: "update", updates: [...] })` 批量修正。
3. 完成后调用 `view_timeline_frames({ cuts: true })` 检查实际 GPU 光栅化后的排版与人脸安全区。
"#,
    },
    BuiltinSkill {
        slug: "broll-pacing",
        title: "B-Roll 画中画叠层节奏",
        description: "用 find_transcript 精确定位口播锚点，将 B-Roll 放入 V2 轨道覆盖跳剪或配合讲解。",
        content: r#"# B-Roll 画中画叠层节奏（broll-pacing）

1. 使用 `read_project` 查看素材池中的 B-Roll 素材 ID，并用 `find_transcript` 定位目标关键词在当前时间轴的 `fromFrame..toFrame`。
2. 通过 `add_clip` 将 B-Roll 放到 `V2` 轨覆盖在 `V1` 主口播之上。
3. 如需画中画，调用 `update_clip` 设置 `transform: { x: 24, y: -18, scaleX: 0.42, scaleY: 0.42 }`，并用 `view_timeline_frames` 抽帧确认不遮脸。
"#,
    },
];

/// 列出内置技能 + `~/.opencut/skills/<slug>/SKILL.md` 自定义技能
pub fn list_skills(skills_dir: &Path) -> Vec<SkillSummary> {
    let mut out: Vec<SkillSummary> = BUILTIN_SKILLS
        .iter()
        .map(|s| SkillSummary {
            slug: s.slug.to_string(),
            title: s.title.to_string(),
            description: s.description.to_string(),
            source: "builtin".to_string(),
        })
        .collect();

    if let Ok(rd) = std::fs::read_dir(skills_dir) {
        for entry in rd.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let skill_md = dir.join("SKILL.md");
            if !skill_md.is_file() {
                continue;
            }
            let Some(slug) = dir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Ok(content) = std::fs::read_to_string(&skill_md) {
                let first_line = content
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or(slug)
                    .trim_start_matches('#')
                    .trim();
                out.push(SkillSummary {
                    slug: slug.to_string(),
                    title: first_line.to_string(),
                    description: "用户自定义技能（~/.opencut/skills）".to_string(),
                    source: "custom".to_string(),
                });
            }
        }
    }

    out
}

/// 按 slug 加载完整 `SKILL.md` 正文（自定义目录优先覆盖内置）
pub fn load_skill(skills_dir: &Path, slug: &str) -> Option<LoadedSkill> {
    let safe_slug = slug.trim();
    if safe_slug.is_empty() || safe_slug.contains("..") || safe_slug.contains('/') {
        return None;
    }

    let custom_path = skills_dir.join(safe_slug).join("SKILL.md");
    if custom_path.is_file() {
        if let Ok(content) = std::fs::read_to_string(&custom_path) {
            return Some(LoadedSkill {
                slug: safe_slug.to_string(),
                title: safe_slug.to_string(),
                source: "custom".to_string(),
                content,
            });
        }
    }

    BUILTIN_SKILLS
        .iter()
        .find(|s| s.slug == safe_slug)
        .map(|s| LoadedSkill {
            slug: s.slug.to_string(),
            title: s.title.to_string(),
            source: "builtin".to_string(),
            content: s.content.to_string(),
        })
}
