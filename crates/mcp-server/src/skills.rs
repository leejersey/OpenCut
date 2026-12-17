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
        slug: "talking-head-guide",
        title: "口播精剪与文档式剪辑（对齐 OpenChatCut）",
        description: "先机械去固定口癖与长气口，再用文档式脚本删口误/去重拍/提 Hook，改完必自查再汇报。",
        content: r#"# 口播精剪与文档式剪辑指南（talking-head-guide）

## 标准执行顺序（严禁手算秒数乱切）
1. **确认逐字稿就绪**：先调 `read_script`；若提示未转写，先调用 `transcribe_asset_local`（自动使用用户设置的本地 GGML 或云端 ASR）生成词级时间戳逐字稿。
2. **第一遍机械清理（如存在明显长停顿或固定语气词）**：
   - 调用 `clean_script`（例如 `only: "fillers,silence", silence: "compress:300"`）批量清除确定无意义语气词（`呃 / 额 / um / uh / er / ah`）并把 >0.8s 的长停顿压到约 0.3s 自然呼吸感。
   - **绝对不碰上下文连接词**（`然后 / 就是 / 所以 / 但是 / 对 / 那个`）。
3. **重读刷新后的脚本再语义精剪**：
   - `clean_script` 会重排时间轴，**必须再次调用 `read_script`** 拿到带最新 `<!-- script-stamp:... -->` 的 `timeline.md`。
   - 用编辑文档的方式做语义精剪：
     - 删口误/重复废话/重拍前失败句：整行删除或加 `~~[sN] ...~~`；
     - 删句中口误/卡壳词：行内加删除线，例如 `[s2] 大家好，~~这一句念错了~~欢迎来到分享`；
     - 重组结构/提炼开场 Hook：直接调整 `[sN]` 行顺序；
     - 精调单处气口：用 `read_script({ showSilence: true })` 后写 `[silence=1.2s→0.3s]` 或 `~~[silence=1.2s]~~`。
   - **严禁改写或编造源口播不存在的词**；保守原则：拿不准是否伤语义时宁留勿删。
4. **原子提交并自动同步字幕**：调用 `apply_script({ timelineMd, syncCaptions: true })`。
5. **改完必须自查再汇报**：
   - 调用 `read_script` 重读观众实际会听到的成片台词，检查有无断句、丢主语或逻辑跳跃；
   - 调用 `validate_timeline` 确认 `blockerCount == 0`（零黑缝、零重叠、字幕不越界）；
   - 调用 `view_timeline_frames({ cuts: true })` 抽检切点两侧画面与字幕位置。
6. **白话汇报**：用实际删改的口播内容和前后时长变化汇报结果，**禁止向用户吐出 `[s3]`、`clip_xxx` 等内部 ID**。
"#,
    },
    BuiltinSkill {
        slug: "talking-head-rough-cut",
        title: "口播粗剪与节奏收紧（兼容别名）",
        description: "去除口播气口、口误与重拍，自动同步精准字幕并自查切点。",
        content: r#"# 口播粗剪与节奏收紧（talking-head-rough-cut）

1. 先调用 `read_script`（若未转写先调 `transcribe_asset_local`）。
2. 如存在长气口或 `呃/额/um/uh`，先调用 `clean_script({ only: "fillers,silence", silence: "compress:300" })`，再重新 `read_script`。
3. 在最新 `timeline.md` 中用 `~~...~~` 删除口误与失败重拍（保留完整表达与自然衔接），调用 `apply_script({ timelineMd, syncCaptions: true })` 一步重建多段并同步 C1 字幕。
4. 改完调用 `validate_timeline` 和 `view_timeline_frames({ cuts: true })` 自查无黑缝/无重叠后再用白话向用户汇报。
"#,
    },
    BuiltinSkill {
        slug: "cut-review",
        title: "成片审片与改完自查（Cut Review）",
        description: "对当前成片执行结构化技术质检、切点抽帧与字幕核对，输出带证据锚点的审片结论。",
        content: r#"# 成片审片与自查（cut-review）

1. 调用 `validate_timeline` 获取确定性技术质检报告（意外黑缝、同轨重叠、缺失素材、超长字幕、残留长停顿、跳剪切点帧列表）。
2. 调用 `read_captions` 检查 C1 字幕是否有错字、超长行（>22 字）或与口播不同步。
3. 调用 `view_timeline_frames({ cuts: true })` 查看首尾及每个跳剪切点前后画面，确认无黑屏、无遮脸。
4. 若发现问题且用户要求修复：优先用 `apply_script` / `clean_script` / `edit_captions` 做最小改动，改完再次 `validate_timeline` 复核。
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
