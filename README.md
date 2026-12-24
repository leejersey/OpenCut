<div align="center">
  <img src="./apps/desktop/public/opencut-icon.png" alt="OpenCut Logo" width="112" height="112" />
  <h1>OpenCut</h1>
  <p><strong>本地优先、Agent 原生的多轨 AI 视频剪辑桌面软件</strong></p>
  <p>基于 Tauri 2 + Rust <code>wgpu</code> GPU 合成器 + React 19 构建（参考 <a href="https://github.com/0xsline/OpenChatCut">OpenChatCut</a>，macOS 原生 ASR 参考 <a href="https://github.com/robbietilton/Editroom">Editroom</a>）</p>

  <p>
    <img src="https://img.shields.io/badge/Tauri-2.x-FFC131?style=flat-square&logo=tauri&logoColor=111" alt="Tauri 2" />
    <img src="https://img.shields.io/badge/Rust-2024%20Edition-DEA584?style=flat-square&logo=rust&logoColor=111" alt="Rust" />
    <img src="https://img.shields.io/badge/GPU-wgpu%20%2F%20Metal-6366F1?style=flat-square" alt="wgpu Metal" />
    <img src="https://img.shields.io/badge/React-19-61DAFB?style=flat-square&logo=react&logoColor=111" alt="React 19" />
    <img src="https://img.shields.io/badge/TypeScript-5.x-3178C6?style=flat-square&logo=typescript&logoColor=fff" alt="TypeScript" />
    <img src="https://img.shields.io/badge/FFmpeg-VideoToolbox%20%2F%20x264-007808?style=flat-square&logo=ffmpeg&logoColor=fff" alt="FFmpeg" />
    <img src="https://img.shields.io/badge/SQLite-WAL%20%2B%20CAS-003B57?style=flat-square&logo=sqlite&logoColor=fff" alt="SQLite" />
    <img src="https://img.shields.io/badge/Protocol-MCP%20Streamable%20HTTP-F97316?style=flat-square" alt="MCP" />
    <img src="https://img.shields.io/badge/ASR-Apple%20SpeechAnalyzer%20%2F%20Whisper%20%2F%20Cloud-10B981?style=flat-square" alt="ASR" />
    <img src="https://img.shields.io/badge/License-AGPL--3.0-blue?style=flat-square" alt="AGPL-3.0" />
  </p>
</div>

> **平台**：macOS（Apple 芯片）为主要开发与使用平台；Windows 10 / 11 x64 已适配，自动测试在模拟环境通过，**尚未在真实 Windows 电脑上验证**，见 [TODO.md](./TODO.md) 的 F2。快捷键在 Windows 上 `⌘` 对应 `Ctrl`、`⌥` 对应 `Alt`。

---

## 技术栈

| 层级 | 核心技术 | 职责说明 |
| :--- | :--- | :--- |
| **桌面宿主** | Tauri 2 + Rust (Edition 2024) | 轻量原生桌面壳、文件零拷贝访问、异步命令调度与平台抽象 (`crates/pal`) |
| **前端界面与共享内核** | React 19 + TypeScript + Vite + Rust→WASM (`opencut-edit-wasm`) | 极简纯黑冰川冷银 Pro 工作台（左侧贯通全高 AI 剪辑 + 右侧独立素材/监视器/检查器/时间轴）、与 AI 共用的 Rust 剪辑引擎、120fps 局部 GPU 拖拽与剪映 24 组快捷键 |
| **实时预览** | Apple VideoToolbox + HTTP 206 流 + Web Audio API | 1080p/4K 60fps 硬件直出多层合成、非原生容器代理热切与多轨采样级混音 |
| **GPU 合成与导出** | Rust `wgpu` (Metal) + `cosmic-text` + FFmpeg | 多轨 2D 仿射变换、调色、`.cube` 3D LUT、双输入转场、跨平台统一黑体字重映射字幕光栅化与硬编 MP4 原子校验导出 |
| **音频混音** | `opencut-audio-engine` (48kHz / f32 / Stereo) | 多轨混音、淡入淡出包络、跳剪等功率交叉淡化、自动闪避、EBU R128 响度标准化、WSOLA 保调变速 |
| **ASR 语音识别** | macOS 原生 Apple `SpeechAnalyzer` (ANE) / Windows `whisper.cpp` / 云端 OpenAI 兼容 API | **macOS 26+** 默认走系统内置神经网络引擎离线识别（~20x 实时速、零下载零体积、经 FFmpeg 兼容 `.mkv`/`.webm` 等全格式）；**Windows** 用随附的 Whisper 与一键模型下载；全平台支持硅基流动 / Groq / OpenAI 云端转写 |
| **AI Agent & MCP** | 内置 Agent（Anthropic / OpenAI 兼容 API Key）+ 内嵌 `axum` MCP Server + Codex / Antigravity (`agy`) | Streamable HTTP (`5199` + Bearer Token)、53 个剪辑/视觉/ASR 工具、实时步骤面板、完整故事精剪工作流、草稿审批与 `⌘Z` 撤回 |
| **工程存储与安全** | `rusqlite` (SQLite bundled + WAL + CAS 乐观锁) | 多工程单一事实源、自动保存、历史版本快照、30 天工程回收站、ASR 逐字稿与配置持久化 |

---

## 核心特性

### 1. 丝滑专业多轨剪辑（极简纯黑 Pro 工作台 + Rust→WASM 共享内核 + 剪映快捷键）
- **极简纯黑 Pro 左右布局工作台**：纯碳黑 + 冰川冷银视觉体系、统一线性 SVG 图标；**最左侧贯通全高「AI 剪辑」核心区**（标题栏直达 MCP 配置，输入框右下角内嵌书本图标弹出技能选择器、支持双栏级联切换 Agent/模型）；**右侧为剪辑工作台**（上方独立「素材库」｜「视频监视器」｜「属性 / 逐字稿 / 字幕」3-Tab 检查器，下方全宽多轨时间轴），全部区域分隔条自由拖拽调宽/调高并持久化；素材库支持 **2 列封面微缩图画廊** 与 **带微缩图的紧凑列表** 双视图（后端缓存直出并自动跳过片头黑场）。
- **手动与 AI 共用同一套 Rust 剪辑引擎**：分割、删除、波纹删除、主轨磁吸、关联音频、移动/修剪/滚动切点、曲线变速、定格、倒放与复合片段全部沉淀在 `crates/core`，并编译为 `opencut-edit-wasm` 供前端直接调用，手动剪辑与 AI 工具行为 100% 一致。
- **主轨磁吸 + 其他轨道跟随**（工具栏「主轨磁吸」开关，默认开启）：
  - 主轨（最底层视频轨）片段始终首尾相接，删除 / 修剪 / 调整顺序后自动收拢空隙；
  - B-Roll、字幕、音效、标记按源内容跟随——删掉前一段，压在后一段上的画中画会跟着一起前移；铺满全片的背景音乐起点不动、随视频变短；
  - 拖到某片段的前半部分插到它前面、后半部分插到它后面，快速副本紧跟原片段之后；锁定轨道不受影响。
- **分离音频与 J/L 剪辑**（片段右键菜单）：
  - 「分离音频」把视频原声放到音频轨并与视频关联，关联片段一起选中、移动、分割、修剪、删除；`⌥` 点击 / 拖动只编辑单个片段；
  - 「J 剪辑 / L 剪辑」一键让下一段声音先进或上一段声音延续 0.5 秒（只移动画面切点）；`⌥` 拖动相邻两段之间的修剪柄即滚动切点，可自由调 J/L；「恢复原声」「取消关联」随时可逆；
  - 修剪时边缘对齐的关联音频实时跟随；AI 重剪口播后自动按新片段重建关联音频，切点两侧都保留下来时恢复原来的 J/L 错位；片段上的关键帧动画与变速曲线跟随内容保留。
- **剪辑代理**：4K / HEVC / ProRes / 高帧率素材导入后自动在后台生成 720p 短 GOP 代理（VideoToolbox 硬编），拖动播放头与倒放流畅；HDR（PQ / HLG）素材自动色调映射为 SDR，代理预览色彩正常；素材池可手动生成 / 删除，预览栏可开关代理并选择生成规则（自动 / 所有视频 / 仅手动），导出始终使用原片。
- **按文字剪辑（逐字稿编辑器）**：右侧「逐字稿」点字跳转、播放高亮当前字，选中文字按 `⌫` 即剪掉对应画面与声音（与 AI 剪口播同样吸附静音、同步字幕），可搜索「嗯」「然后」后一键全选删除；已剪掉的原文以灰色显示在原位，选中即可恢复；拖动 ⋮⋮ 调整段落顺序。
- **字幕列表校对**：右侧「字幕」页逐条改字、改起止时间（可设为播放头）、拆分 / 合并，查找替换支持区分大小写与正则。
- **手动关键帧**：位置 / 缩放 / 旋转 / 不透明度、亮度 / 对比度 / 饱和度、音量都可逐属性打点 / 跳转；缓动含缓入缓出、回弹与自定义贝塞尔曲线；属性有动画后拖滑杆或在画面上拖拽自动打点；时间轴片段上显示关键帧，可点击跳转、拖动调时，⇧ / ⌘ 多选后一起拖动。
- **素材重新链接**：素材文件被移动 / 改名后在素材池标红提示，可单个重新链接，或选择文件夹按内容指纹 / 文件名 + 时长批量找回（旧工程素材在线时自动补算指纹）；导出前自动检查离线素材。换成内容不同的文件时，旧逐字稿不再使用，需要重新转写。
- **变速**：
  - 曲线变速：蒙太奇 / 英雄时刻 / 子弹时间 / 跳接 / 闪进 / 闪出 / 先缓后急 / 先急后缓 8 个预设，源内容不变、自动重算片段时长（磁吸顺延后续内容）；
  - 变速保持音调（WSOLA，曲线变速同样生效），可在属性面板勾选「声音变调」；
  - 预览、导出、分割、修剪统一按速度积分映射源时间，切点两侧画面不重不漏。
- **画面与片段操作**：四边画面裁剪（预览 / 导出一致）、定格帧（截原片原分辨率静帧，插入 3 秒并顺延）、片段倒放（画面与声音，可取消倒放）。
- **复合片段**：多个片段打包成一个整体移动、加效果（右键打包 / 解包），双击进入内部编辑、面包屑返回；外层的位置缩放、关键帧动画、调色、音量与倍速作用于整个复合片段，最多嵌套 4 层；解包一次只拆最外面一层，里面的复合片段保持完整；打包 / 解包后各轨道的隐藏、静音、闪避和字幕样式不变。
- **复制粘贴可跨工程**：片段连同素材、复合片段内容、关联音频和转场一起带过去；锁定的轨道不受影响。
- **同轨不重叠**：粘贴、快速副本、拖入素材、拖动片段以及 AI 添加 / 挪动片段时，压住同轨已有内容就放到空着的同类轨道，没有则在上方新建一条（主轨开着磁吸时仍是插入）。
- **音频电平表**：预览栏显示时间轴混音的左右声道电平、峰值保持与削波提示（不受预览音量影响）。
- **历史版本与工程回收站**：每 5 分钟、AI / 工具修改工程前、恢复旧版本前自动存版本，也可手动存并命名，顶栏「历史版本」一键恢复且可 `⌘Z` 撤回；删除工程进入 **30 天软删除回收站**，随时可恢复或彻底清空，杜绝误删。
- **导出预设与可靠性保障**：高清 1080p / 4K / 原始尺寸 / 720p 快速 / 仅音频 M4A·WAV，可自定义帧率、码率并存为我的预设；分辨率按长边保持工程画面比例（竖屏工程导出竖屏）；导出前自动检查离线素材，解码异常精确定位片段，采用临时文件原子落盘并做导出后校验。
- **长时间轴也流畅**：时间轴只渲染可见范围，播放头在独立合成层上移动，播放时不重绘时间轴；波形按片段入点 / 出点精确显示（每秒 25 个峰值，流式计算不占内存）；最小缩放 0.5 px/s，数小时的时间轴也能整屏查看。
- **自由拖拽与高性能交互**：
  - 素材池零拷贝探针入池（支持系统拖放 / 文件弹窗），直接按住拖入时间轴任意轨道与帧位（实时虚线落点预览、磁性吸附、越界自动新建轨道）；
  - 片段单选/多选（框选 Marquee + `⌘/⇧` 加选）跨轨拖动、左右边缘修剪、淡入淡出圆点拖拽、右键专业菜单、`⌘+滚轮` 以鼠标所在帧为锚点缩放；
  - 拖拽全程走局部 GPU `translate3d` 与 `rAF` 合帧（松手一次性提交状态，零全局重渲染），波形采用单节点 `<svg><path/></svg>` 渲染，支持手势合并 100 步 Undo/Redo；
  - 监视器画布支持**所见即拖**（直接拖拽画面定位、四角手柄等比缩放）。
- **完整剪映专业版快捷键（24 组，顶栏内置 `⌨ 快捷键` 速查表）**：
  - `A` / `B`（选择指针 / 真实剃刀点击切分）、`⌘B` / `⇧⌘B`（分割选中 / 批量全轨分割）；
  - `Q` / `W`（向左 / 向右波纹快裁）、`V`（启用/停用片段）、`M`（时间轴标记）、`N`（磁性吸附开关）；
  - `Space` / `J` / `K` / `L`（播放暂停 / 倒放 / 多档倍速）、`←/→` / `↑/↓`（逐帧与剪辑点导航）、`⇧Z`（一键适配整屏）、`⌘C/X/V/D/A/Z/I/E`、`Del` / `⇧Del`（普通/波纹删除）。

### 2. 原画 1080p 60fps 硬件直出 + Rust `wgpu` 精绘与导出
- **混合双通道预览**：
  - 默认 **⚡ 硬件直出（Apple VideoToolbox 原画 60fps）**：通过内嵌 `axum` 本地 HTTP 206 流式服务（`256KB` 零内存分块）直驱原生硬件解码，零 FFmpeg 子进程与 PNG 编码开销，支持多轨画中画、图片、文字字幕叠加、2D 变换与调色；对 `.mkv` / `hev1` / VP9 等非原生封装后台秒级无损重封装/硬编代理并自动热切回硬件直出；
  - 支持随时在顶栏切换 **24 / 25 / 30 / 50 / 60 fps** 工程帧率（首支视频入轨自动匹配原生帧率，切换时自动等比例换算片段帧数保持物理时长不变）；
  - 可一键切换 **🎨 Rust `wgpu` 精绘**（1080p / 720p / 540p）进行像素级校验。
- **跳剪播放不卡顿**：每条轨道 3 个常驻 `<video>` 槽位，接下来的片段在切点前 1 秒静音预跑并按声音时钟对齐，切点只切换显示（系统播放器起播要 0.2~0.3 秒，临时起播会让每个切点停一下）；同素材原地切分直接续播不换槽。
- **播放诊断**：按 `⇧⌘D` 开启后，每次播放暂停时写出报告 `~/.opencut/diagnostics/playback-latest.json`，逐秒记录视频 seek / 倍速调整、视频与声音的偏差、切点偏差、缓冲等待、主线程长帧、渲染 / 混音 / GPU 耗时，用于定位卡顿根因；前端未捕获异常同时写入应用日志。
- **Rust 混音 + Web Audio 预览主时钟**：
  - 预览声音由 Rust 混音器按时间轴窗口实时混出（与导出同一套混音逻辑），Web Audio 播放并作为画面同步的主时钟，跳剪点声音无缝、无爆音；
  - 支持视频原声 + 多音频轨叠加、淡入淡出包络、轨道静音、片段停用、分离音频、倍速播放与主音量控制。
- **硬件编码导出闭环（`crates/export` + `crates/gpu-engine` + `crates/audio-engine`）**：
  - Rust `wgpu`（Metal）逐帧多轨合成（2D 变换、调色、`.cube` 3D LUT、双输入转场、`cosmic-text` 锁定简体无衬线黑体并按实际安装字重映射，杜绝 macOS 粗体回退导致的宋体/黑体混拼，与 DOM 预览像素级统一）+ 48kHz/f32/Stereo 多轨混音 + 硬件编码（macOS `h264_videotoolbox`；Windows 按显卡依次试 NVENC / AMF / QSV / Media Foundation），失败或超 4K 自动回退软件编码，输出 MP4。

### 3. 跨平台原生 ASR 与逐字稿驱动 AI 剪辑
- **按平台最优的本地 + 云端 ASR 架构（顶栏 `⚙ 设置 → ASR 语音转写` 一键配置，持久化在 SQLite）**：
  - **macOS 默认（Apple `SpeechAnalyzer` + `SpeechTranscriber`，macOS 26+，参考 Editroom）**：构建期自动编译极简原生 Swift 助手（约 `180 KB`，随 `.app` 一起打包），直驱 Apple 神经网络引擎（ANE）离线转写（约 **20x 实时速**，不抢 GPU）、系统 `AssetInventory` 自动按语种共享离线模型（零手动下载、零额外安装包体积）；音频先经 FFmpeg 解码为 16kHz WAV，**完整兼容 `.mkv` / `.webm` / `.mp4` / `.mov` 等所有容器**，并叠加 16kHz PCM 能量包络收紧词边界；
  - **Windows / 非 macOS**：`whisper-cli` 随安装包附带（CPU，需支持 AVX2），设置页一键下载 GGML 模型后离线转写（官方 / 国内镜像、断点续传、SHA256 校验）；
  - **云端 ASR 模式（全平台可用，macOS <26 推荐）**：兼容所有 OpenAI `/v1/audio/transcriptions` 接口，内置一键预设（**硅基流动 SenseVoiceSmall 国内直连** / **Groq `whisper-large-v3-turbo`** / **OpenAI Whisper** / 自定义 Base URL），超长视频自动按 15 分钟分块转写并合并时间戳偏移；
  - 支持标准 `.srt` 字幕双向导入/导出，重新转写自动替换既有 `C1` 字幕不重叠。
- **逐字稿持久化 + 真实波形静音双保险**：
  - 转写结果自动按素材缓存在本地 SQLite，转写一次永久复用；
  - `clean_script` 不仅压缩 ASR 词间停顿，还会直接扫描源音频 16kHz PCM 能量包络（`EnergyEnvelope`），精准切掉被 ASR 时间戳吞噬的片段内部死寂空白，彻底告别「剪完仍残留大段静音」。
  - 停顿按听感计算：换气、句尾余音都算停顿，最后再逐个切点量一遍，超出目标的部分裁掉；s / sh / x / q 这类高频声母算说话，不会被切。
  - 停顿松紧可选「紧凑 / 标准 / 舒缓」（AI 面板与逐字稿面板共用，句间约 0.2 / 0.3 / 0.5 秒），AI 每次剪辑都按它来；逐字稿面板的「收紧停顿」不经过 AI，一键收紧整条口播。

### 4. AI 导演式剪辑、质量自查与包装
- **双模式口播剪辑（技能按场景分工）**：
  - **完整故事精剪（`content-edit-guide`，适合直播连麦 / 访谈 / 长口播）**：AI 先通过 `read_script({ includeTimecodes: true })` 从头到尾通读全文，**坚持保完整故事线（起承转合不割裂、绝不剪成局部高光碎片）的减法原则**，先输出覆盖 `00:00` 到结尾的《完整故事脉络 + 冗余删减方案》并算出预计时长，**等你确认或微调后再动手**；确认后用 `apply_script` 轻量段落级大剪（`dropSegments` 减法剔除冗余 / `keepSegments` 顺序保留或金句前置，无需全文回写 `timelineMd`），再接 `clean_script` 清气口与真实波形空白；
  - **保真去气口粗剪（`talking-head-guide`，适合有稿精录口播）**：分档压缩停顿（句内短、句间长，整体紧凑）、切点吸附真实静音不吞字、跳剪等功率交叉淡化、删词不回流、字幕跟随重建；`refine_cuts` 一次修好切在发音里的切点（干净的切点不动）；找不到真实静音的停顿不硬切；一口气说出来的重复（“我去我去招人”）用 `fix_repeats` 删：由 AI 判断是不是口误，逐处试接并用本机语音识别听写核对，接不干净就保留原样。剪错了 AI 用 `undo_edit` 退回再改；定稿后通读字幕改正同音错字，拿不准的列出来请你确认。
- **改完必自查（确定性规则 + 视觉抽检）**：`validate_timeline` 扫描结构/画面/声音（吞字 `CUT_IN_SPEECH`、连读 `CUT_IN_CONNECTED_SPEECH`、粘连、片段内真实死寂空白 `LONG_SILENCE_IN_CLIP`、混音爆音），机械问题由 `fix_timeline_issues` 一键修平，切点与改动处经 `view_timeline_frames` 拼图验收。
- **包装**：5 种转场 + 逐片段 `.cube` LUT；关键帧 + 推拉缩放预设 + 跳剪自动推近；字幕样式预设 + 自动避开人脸；自动闪避 / EBU R128 响度标准化 / 背景音乐铺设；画幅随时可换（9:16 抖音 / 3:4 小红书 / 4:5 / 1:1 / 16:9），竖屏字幕默认避开平台底部文案区；横屏转竖屏（裁切窗口跟随人脸）。
- **说话人识别与高光**：本地 MFCC 聚类区分说话人；按强调词、问句、信息密度、语气能量等可解释打分挑选高光片段，一键生成高光时间轴。
- **草稿与审批**：Agent 的修改可先进入草稿会话，预览对比后再批准写入或丢弃。开启「AI 修改需我确认」后，整轮的修改（包括 AI 换到其他工程）都只进草稿：中途批准后的新修改进入下一份草稿，中途丢弃后这个工程不再接受本轮的修改。批准只应用你看到的那一版，之后 AI 又改过会要求重新确认；点「停止」后，执行到一半的工具也不会再写入。

### 5. 内置 Agent + 原生对接 Codex & Antigravity（安全沙箱 + 实时执行过程）
- **内置 Agent**：在设置中填入 Anthropic 或任意 OpenAI 兼容服务的 API Key（存入 macOS 钥匙串 / Windows 凭据管理器）即可直接对话剪辑，不依赖外部 CLI；
- **双栏级联 Agent 选择器**：自动探测本机 **Codex (`codex`)** 与 **Antigravity (`agy`)**，动态读取本机最新可用模型与各模型推理强度（如 Codex `GPT-6.2-Sol`、Antigravity `Gemini 4 Neon` 等），支持一键自动注入并校验本地 MCP 配置；
- **安全隔离与实时过程可视化**：
  - Codex 运行在只读沙箱中且**仅自动放行 OpenCut 本地 MCP 工具**，隔离用户全局无关 MCP 与代码仓扫描；
  - **工程安全护栏**：Agent 执行轮次绑定发起时的目标工程（切换工程不串写）、全链路锁定轨道保护、切工程与退出前自动刷盘；
  - 面板实时展示工具调用步骤、阶段思考摘要与单步耗时（完成后自动折叠），执行中可随时 **■ 停止**；外部 AI 改动通过 `project-updated` 实时同步并**自动压入 `⌘Z` 撤销栈**。
- **内嵌 `axum` MCP Server（53 个工具）**：
  - 端口亲和 `5199` + `0600` Bearer Token 鉴权，同步提供 `occ mcp` stdio ↔ HTTP 桥接。

| 分类 | MCP 工具 |
| :--- | :--- |
| 工程与状态 | `opencut_status`、`list_projects`、`create_project`、`target_project`、`read_project`、`read_timeline` |
| 媒体与剪辑 | `import_local_media`、`add_clip`、`split_clip`、`update_clip`、`remove_clip`、`ripple_delete_clip`、`add_marker` |
| ASR 与逐字稿剪辑 | `transcribe_asset_local`、`read_transcript`、`apply_transcript_cuts`、`read_script`、`apply_script`、`clean_script`、`find_transcript`、`refine_cuts`、`fix_repeats`、`undo_edit` |
| 字幕 | `read_captions`、`edit_captions`、`set_caption_style`、`auto_place_captions` |
| 包装与声音 | `set_transition`、`apply_zoom`、`reframe_timeline`、`normalize_loudness`、`add_background_music`、`set_track_ducking` |
| 画面创意 | `set_speed`（匀速 / 8 种曲线变速 / 自定义曲线，自动顺延）、`set_keyframes`（位移 / 缩放 / 旋转 / 透明度 / 调色 / 音量动画）、`freeze_frame`、`reverse_clip`、`pack_compound` / `unpack_compound`；`update_clip` 支持四边裁剪 |
| 分离音频与 J/L | `detach_audio`、`reattach_audio`、`jl_cut`（可按秒数定位切点） |
| 说话人与高光 | `diarize_speakers`、`find_highlights`、`create_highlight_timeline` |
| 草稿会话 | `begin_edit_session`、`review_edit_session`、`commit_edit_session`、`discard_edit_session` |
| 改完自查 | `validate_timeline`（结构 / 声音 / 画面规则质检 + 混音爆音扫描）、`fix_timeline_issues`（机械问题一键修复）、`view_timeline_frames`（Rust `wgpu` 渲染：指定帧 / 全部切点 / 本轮改动处拼图，供多模态看图验收） |
| 技能 | `load_skill` |

---

## 仓库结构

```text
OpenCut/
├── apps/
│   ├── desktop/              # React 19 + Vite 前端与 Tauri 2 原生宿主 (src-tauri/)
│   └── cli/                  # occ CLI（occ mcp / occ mcp-config / occ doctor）
├── crates/
│   ├── pal/                  # 平台抽象层（macOS / Windows：路径、子进程、机密保存、编码器选择）
│   ├── core/                 # ProjectDoc V3 数据模型、共享剪辑/磁吸/复合片段核心、SRT 编解码
│   ├── edit-wasm/            # crates/core 剪辑内核的 WebAssembly 绑定（供前端与 AI 共享规则）
│   ├── storage/              # rusqlite (bundled + WAL + CAS 乐观锁) 工程、历史版本、回收站与 KV 存储
│   ├── media-io/             # FFmpeg 探针、帧解码、波形/缩略图/音视频代理 LRU 缓存
│   ├── audio-engine/         # 48kHz / f32 / Stereo 帧级多轨混音、WSOLA 保调变速与 KeptSegment 切片
│   ├── gpu-engine/           # Rust wgpu (Metal) 多轨合成、调色、3D LUT 与字幕光栅化
│   ├── inference/            # macOS 原生 Apple SpeechAnalyzer (Swift/ANE) + Windows whisper.cpp + 云端 ASR
│   ├── mcp-server/           # 内嵌 axum MCP + HTTP 206 流式媒体服务 + 内置/外部 Agent 调度桥与技能库
│   └── export/               # 离线 GPU 逐帧渲染 + VideoToolbox / libx264 MP4 原子校验导出
├── scripts/
│   ├── build-tools-windows.sh # 交叉编译 Windows 版随附的 ffmpeg / ffprobe / whisper-cli
│   ├── release-windows.ps1   # Windows 打包（NSIS 安装程序）
│   ├── check-windows.sh      # 在 macOS / Linux 上检查 Windows 版代码能否编译
│   ├── build-ffmpeg-macos.sh # 编译随应用打包的精简版 ffmpeg / ffprobe
│   └── release-macos.sh      # macOS .app 打包脚本
└── TODO.md                   # 二期演进路线图与待办
```

---

## 快速开始

### 环境要求（macOS Apple Silicon）
- macOS `26+` + Xcode Command Line Tools（`swiftc`，用于构建期自动编译 Apple `SpeechAnalyzer` 语音助手与 Vision 人脸检测助手，仅构建时需要；macOS <26 可在设置中切换云端 ASR）
- Rust `1.85+`（Edition 2024）
- Node.js `20+`
- `ffmpeg` / `ffprobe`（推荐 `brew install ffmpeg`，仅开发与测试需要；`release-macos.sh` 打出的应用自带精简版，首次打包会编译约 5 分钟）
- （可选）Anthropic / OpenAI 兼容服务的 API Key（内置 Agent），或本地已登录的 `codex` / `agy` CLI

### 开发与测试命令

```bash
# 1. 安装前端依赖
npm install

# 2. 启动 Tauri 2 原生桌面开发窗口
#    开发模式下第三方依赖按 release 优化、混音 / 解码 / 合成 3 个热路径 crate 中度优化（Cargo.toml [profile.dev]），
#    其余经常改动的 crate 不优化（opt-level>0 时增量编译偶发链接缺失 anon.*.llvm 符号）；首次编译依赖较慢，之后增量编译很快
npm run tauri:dev

# 3. 运行全量前后端自动化测试与构建检查
npm test && npm run build && cargo test --workspace --offline

# 音画同步 + 预览与导出画面逐处比对（仅 macOS，约 1.5 分钟；打包脚本会自动运行）
npm run test:preview

# 3b. 修改了剪辑规则（crates/core 的 edit / magnetic）后重新构建剪辑引擎 WebAssembly
#     手动剪辑（前端）与 AI 工具共用这份实现；首次需 `rustup target add wasm32-unknown-unknown`
npm run build:engine
#     手动 / AI 一致性用例：前端生成 tests/conformance/golden.json，cargo test 用 MCP 工具逐项比对；
#     有意修改前端规则后用 `UPDATE_GOLDEN=1 npm test` 更新

# 4. 查看本机硬件画像 / 打印外部 MCP 配置 / 启动 stdio MCP 桥接
cargo run -p opencut-cli -- doctor
cargo run -p opencut-cli -- mcp-config
cargo run -p opencut-cli -- mcp

# 5. 改了 Rust 代码后，在 Mac 上检查 Windows 版能否编译（不需要 Windows SDK）；
#    Windows 界面用 Chromium 内核，加 --chromium 用本机 Chrome 比对预览画面
./scripts/check-windows.sh
npm run test:preview -- --chromium

# 6. 打包 macOS 桌面应用 (OpenCut.app)
bash scripts/release-macos.sh

# 6b. 打包 Windows 安装程序（在 Windows 10 / 11 x64 上运行；或在 GitHub Actions 手动触发「Windows」）
pwsh scripts/release-windows.ps1

# 6c. 释放硬盘空间：删除测试用的编译产物（target/debug，可重新生成），不动已打包的应用；
#     不要用不带参数的 cargo clean，它会连 target/release/bundle 里的 OpenCut.app 一起删掉
#     （打包脚本发现它超过 15 GB 时会自动清理）
cargo clean --profile dev

# 7. 播放诊断：启动后自动打开最近的工程，从头播放 30 秒、写报告并退出（窗口需保持在前台，被遮挡时系统会暂停画面更新）
OPENCUT_PLAYBACK_DIAG=30 OPENCUT_DIAG_EXIT=1 ./target/release/opencut-desktop
#    可选 OPENCUT_DIAG_START=<帧号> 指定起播位置；报告见 ~/.opencut/diagnostics/playback-latest.json
```

---

## 路线图与开源协议

- 当前主线：先把剪辑器基本功做扎实。已完成核心剪辑清单、已知遗留、常用功能（变速 / 裁剪 / 定格 / 倒放 / 电平表）、历史版本、导出预设、曲线变速与复合片段（打包 / 解包、双击进入编辑、外层动画 / 调色 / 倍速）；Agent 已掌握变速 / 关键帧 / 定格 / 倒放 / 裁剪 / 复合片段，并能改完自查（规则质检 + 机械问题自动修复 + 改动处看图验收）再汇报。进度见 [TODO.md](./TODO.md) 的「当前主线」。
- 二期演进规划（多 Agent 并发、双向 MCP Client、更多本地视觉/音频模型、剪辑工作流模板、插件中心、编录一体等）见 [TODO.md](./TODO.md)。
- 本项目采用 [AGPL-3.0-or-later](https://www.gnu.org/licenses/agpl-3.0.html) 开源协议。
