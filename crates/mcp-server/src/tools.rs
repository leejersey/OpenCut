//! MCP JSON-RPC 2.0 协议分发与 12 个一期核心剪辑/视觉工具实现

use crate::caption_sync::{save_fresh_transcript, sync_captions, AutoCaptions, CaptionSeg};
use crate::clip_ops::{
    change_speed, freeze_frame, main_track_id, reverse_item, ripple_after, set_prop_keyframes, src_length, unreverse_item, SpeedChange,
    SPEED_CURVES,
};
use crate::cut_snap::{frames_covering, snap_span, EnergyEnvelope, WordBounds};
use crate::ripple::{clear_captions_in_span, is_caption_item, ripple_linked_items, RippleMap, RippleSeg};
use crate::script_editor::{
    apply_segment_plan, apply_timeline_script, build_timeline_script, clean_timeline_script,
    edit_captions_on_timeline, find_in_transcript, load_transcript_words, read_captions_summary,
    rebuild_synced_captions, refine_timeline_cuts, render_timed_script_markdown,
    resolve_speech_track, validate_active_timeline, list_repeats, local_listener, remove_repeats,
};
use crate::skills::{list_skills, load_skill};
use crate::McpServerState;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use opencut_core::{
    ClipFilters, ClipKind, ClipTransform, MarkerItem, MediaKind, ProjectDoc, TimelineItem, TransitionItem,
};
use opencut_gpu_engine::GpuCompositor;
use opencut_inference::{
    transcribe_with_settings, AsrSettings, LocalTranscribeRequest, LocalTranscribeResponse,
};
use opencut_media_io::{encode_rgba_to_png, register_import};
use serde_json::{json, Value};
use std::path::PathBuf;

pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "opencut_status",
            "description": "获取 OpenCut MCP 服务状态、当前绑定的工程 ID 与本地监听端口。",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
        },
        {
            "name": "list_projects",
            "description": "列出本地 SQLite 中的全部 OpenCut 剪辑工程。",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
        },
        {
            "name": "create_project",
            "description": "创建一个新剪辑工程并设为当前 MCP 目标工程。",
            "inputSchema": {
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": ["name"]
            }
        },
        {
            "name": "target_project",
            "description": "切换当前 MCP 会话操作的目标工程 ID。",
            "inputSchema": {
                "type": "object",
                "properties": { "projectId": { "type": "string" } },
                "required": ["projectId"]
            }
        },
        {
            "name": "read_project",
            "description": "读取当前目标工程概况：素材池（ID、名称、时长、尺寸）与时间轴列表（画布、帧率、时长、各轨片段数）。片段明细用 read_timeline，台词用 read_script，字幕用 read_captions。",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
        },
        {
            "name": "read_timeline",
            "description": "读取当前目标工程主时间轴的轨道、转场与片段明细（按开始帧排序，取默认值的字段省略）。片段分页返回：有 nextOffset 时用它继续读；长工程优先用 fromFrame/toFrame、trackId 只读需要的部分。C1 字幕默认不列出（只给条数），用 read_captions 读，或传 includeCaptions / trackId=C1。kind=sequence 的片段是复合片段，compounds 字段列出其内部内容摘要。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "offset": { "type": "integer", "description": "从第几个片段开始，默认 0" },
                    "limit": { "type": "integer", "description": "最多返回几个片段，默认 100，上限 300" },
                    "fromFrame": { "type": "integer", "description": "只返回与 [fromFrame, toFrame) 重叠的片段" },
                    "toFrame": { "type": "integer" },
                    "trackId": { "type": "string", "description": "只返回该轨道的片段，如 V1 / A1 / C1" },
                    "includeCaptions": { "type": "boolean", "description": "同时列出 C1 字幕，默认 false" }
                }
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
        },
        {
            "name": "import_local_media",
            "description": "零拷贝探针注册本地视频/音频/图片文件到当前工程素材池。",
            "inputSchema": {
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }
        },
        {
            "name": "add_clip",
            "description": "在当前时间轴添加媒体片段或文字/字幕片段。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["video", "audio", "image", "text", "solid"] },
                    "trackId": { "type": "string" },
                    "startFrame": { "type": "integer" },
                    "durationInFrames": { "type": "integer", "description": "时长（帧）。不传时音视频放整段素材，图片 5 秒，文字 3 秒" },
                    "sourceAssetId": { "type": "string" },
                    "text": { "type": "string" },
                    "label": { "type": "string" }
                },
                "required": ["kind", "startFrame"]
            }
        },
        {
            "name": "split_clip",
            "description": "在指定帧切分时间轴片段（自动维护源入点 srcInFrame 与倍速）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "itemId": { "type": "string" },
                    "splitFrame": { "type": "integer" }
                },
                "required": ["itemId", "splitFrame"]
            }
        },
        {
            "name": "update_clip",
            "description": "更新指定片段的位置、时长、文字、变换（位置 / 缩放 / 旋转 / 透明度）、四边裁剪、调色（filters）、音量或淡入淡出（静态值；做动画用 set_keyframes，变速用 set_speed）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "itemId": { "type": "string" },
                    "startFrame": { "type": "integer" },
                    "durationInFrames": { "type": "integer" },
                    "text": { "type": "string" },
                    "label": { "type": "string" },
                    "volume": { "type": "number" },
                    "fadeInFrames": { "type": "integer" },
                    "fadeOutFrames": { "type": "integer" },
                    "brightness": { "type": "number" },
                    "contrast": { "type": "number" },
                    "saturation": { "type": "number" },
                    "blur": { "type": "number", "description": "模糊半径（时间轴分辨率像素）" },
                    "lutPath": { "type": ["string", "null"], "description": "3D LUT（.cube）本地路径；空字符串或 null 移除 LUT" },
                    "lutStrength": { "type": "number", "description": "LUT 混合强度 0~1，默认 1" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "scale": { "type": "number" },
                    "rotation": { "type": "number" },
                    "opacity": { "type": "number" },
                    "cropLeft": { "type": "number", "description": "裁掉画面左边的比例 0~0.49（裁掉部分透明，位置与缩放不变）" },
                    "cropTop": { "type": "number", "description": "裁掉上边比例 0~0.49" },
                    "cropRight": { "type": "number", "description": "裁掉右边比例 0~0.49" },
                    "cropBottom": { "type": "number", "description": "裁掉下边比例 0~0.49" },
                    "preservePitch": { "type": "boolean", "description": "变速时保持原音调（默认 true；false 则随倍速变调）" },
                    "disabled": { "type": "boolean" }
                },
                "required": ["itemId"]
            }
        },
        {
            "name": "remove_clip",
            "description": "从当前时间轴删除指定片段（保留原空隙）。",
            "inputSchema": {
                "type": "object",
                "properties": { "itemId": { "type": "string" } },
                "required": ["itemId"]
            }
        },
        {
            "name": "ripple_delete_clip",
            "description": "波纹删除指定片段，并自动将同轨右侧后续片段向左前移填补空隙。",
            "inputSchema": {
                "type": "object",
                "properties": { "itemId": { "type": "string" } },
                "required": ["itemId"]
            }
        },
        {
            "name": "add_marker",
            "description": "在指定帧添加时间轴标记（Marker），用于节奏卡点或剪辑注释。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "frame": { "type": "integer" },
                    "label": { "type": "string" }
                },
                "required": ["frame"]
            }
        },
        {
            "name": "transcribe_asset_local",
            "description": "使用用户配置的本地 GGML 模型或云端 ASR API 对工程音视频进行语音转写，逐字稿持久化缓存，并按该素材在时间轴上的位置（入点、倍速、剪辑后的顺序）写入 C1 字幕轨；人工校对过或手动添加的字幕会保留。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "assetId": { "type": "string", "description": "素材 ID；不传则自动取主时间轴第一个音视频素材" },
                    "language": { "type": "string", "description": "语言代码（如 zh / en / auto），默认遵循 ASR 设置" },
                    "force": { "type": "boolean", "description": "是否忽略缓存强制重新转写，默认 false" },
                    "writeCaptions": { "type": "boolean", "description": "是否同步写入 C1 字幕轨，默认 true" }
                }
            }
        },
        {
            "name": "read_transcript",
            "description": "读取素材已缓存的 ASR 逐字稿（包含每句编号、起止秒、段间停顿 gapBeforeSec 与词级时间戳），供 AI 分析主流程、口误、重拍与气口。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "assetId": { "type": "string", "description": "素材 ID；不传则自动取主时间轴第一个音视频素材" }
                }
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
        },
        {
            "name": "apply_transcript_cuts",
            "description": "基于 ASR 逐字稿语义分析结果执行批量精准粗剪：传入要删除的区间 removeRangesSec 或要保留的区间 keepRangesSec（单位：源素材秒），一步完成波纹切分拼接并同步重排 C1 字幕轨（支持 ⌘Z 一键撤回）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "itemId": { "type": "string", "description": "要粗剪的主片段 ID；不传则自动取主时间轴第一个音视频片段" },
                    "keepRangesSec": {
                        "type": "array",
                        "description": "要保留的源素材时间区间列表（与 removeRangesSec 二选一）",
                        "items": {
                            "type": "object",
                            "properties": {
                                "startSec": { "type": "number" },
                                "endSec": { "type": "number" },
                                "label": { "type": "string" }
                            },
                            "required": ["startSec", "endSec"]
                        }
                    },
                    "removeRangesSec": {
                        "type": "array",
                        "description": "要删掉的废话/口误/重拍/停顿时间区间列表（与 keepRangesSec 二选一）",
                        "items": {
                            "type": "object",
                            "properties": {
                                "startSec": { "type": "number" },
                                "endSec": { "type": "number" }
                            },
                            "required": ["startSec", "endSec"]
                        }
                    },
                    "padSec": { "type": "number", "description": "保留段前后缓冲余量（秒），默认 0.05" },
                    "syncCaptions": { "type": "boolean", "description": "是否按缓存 ASR 逐字稿同步重生成与新画面严丝合缝的 C1 字幕（只替换被剪片段范围内的自动字幕，人工校对过的保留并跟随移动），默认 true" },
                    "rippleLinkedTracks": { "type": "boolean", "description": "是否让其他轨道（B-Roll、贴纸、音乐、音效、标记）跟随口播剪辑联动移动，默认 true" },
                    "snapToSilence": { "type": "boolean", "description": "是否按源音频能量把切点吸附到真实静音（修正 ASR 时间戳偏早导致的吞字/切音卡顿），默认 true" }
                }
            }
        },
        {
            "name": "read_script",
            "description": "【推荐口播剪辑入口】将当前时间轴的活跃口播内容序列化为带段落编号（[s1]/[s2]...）和校验戳（<!-- script-stamp:... -->）的 timeline.md 脚本。做长视频内容分析、挑干货砍废话时建议传 includeTimecodes=true，每段附 [sN mm:ss-mm:ss] 时间码；大段删留可直接传 keepSegments/dropSegments 给 apply_script，局部删字改口误则编辑 timelineMd 回传。不要手算秒数切视频。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "track": { "type": "string", "description": "可选轨道 ID（如 V1/V2/A1）；省略则自动选择含已转写口播的主轨道" },
                    "showSilence": { "type": "boolean", "description": "是否显示可编辑的 [silence=Ns] 停顿标记，默认 false" },
                    "includeTimecodes": { "type": "boolean", "description": "是否在每段前缀附上 [sN mm:ss-mm:ss] 起止时间码，便于做内容章节划分与时长估算，默认 false" }
                }
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
        },
        {
            "name": "apply_script",
            "description": "将剪辑决策原子写回时间轴并自动同步精准 C1 字幕（支持两种模式，二选一）：①【长视频大段删留 / 内容重剪 / 金句前置推荐】传 keepSegments 和/或 dropSegments（支持区间如 [\"s88..s92\", \"s12..s35\"]，按 keepSegments 顺序保留并自动重排，无需全文回写 timelineMd，极快且零抄错）；②【局部词级精修】传修改后的完整 timelineMd（行内 ~~删词~~、删整行、调换 [sN] 顺序、[silence=1.2s→0.3s] 压气口）。preview=true 可干跑返回精确预计时长与删留统计，不修改工程。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "timelineMd": { "type": "string", "description": "【词级精修模式】基于 read_script 输出修改后的完整 timeline.md 文本（保留顶部 <!-- script-stamp:... --> 注释）；与 keepSegments/dropSegments 二选一" },
                    "keepSegments": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "【段落大剪模式】按顺序只保留这些段落编号或区间（如 [\"s88..s92\", \"s12..s35\", \"s60\"]），天然支持砍掉其余废话并将高光段落前置做 Hook"
                    },
                    "dropSegments": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "【段落大剪模式】批量剔除这些段落编号或区间（如 [\"s1..s11\", \"s29..s44\"]）；若同时提供 keepSegments，会在保留结果中再剔除这些段"
                    },
                    "stamp": { "type": "string", "description": "【段落大剪模式可选】read_script 返回的 stamp，用于防止并发改动" },
                    "track": { "type": "string", "description": "可选轨道 ID，与 read_script 保持一致" },
                    "preview": { "type": "boolean", "description": "true = 仅干跑校验并返回精确预计时长与删留统计，不修改工程，默认 false" },
                    "syncCaptions": { "type": "boolean", "description": "是否同步重生成精准对齐的 C1 字幕，默认 true" },
                    "cutPadMs": { "type": "integer", "description": "切口呼吸余量（毫秒，0~200），默认 60" },
                    "rippleLinkedTracks": { "type": "boolean", "description": "是否让其他轨道（B-Roll、贴纸、音乐、音效、标记）跟随口播剪辑联动移动，默认 true" },
                    "snapToSilence": { "type": "boolean", "description": "是否按源音频能量把切点吸附到真实静音（修正 ASR 时间戳偏早导致的吞字/切音卡顿），默认 true" }
                }
            }
        },
        {
            "name": "clean_script",
            "description": "机械第一遍口播清理（对齐 OpenChatCut clean_script）：批量删除确定无意义语气词（呃/额/um/uh/er/ah，绝不误删「然后/所以/但是」等语义连接词）并分档压缩长停顿气口（默认按用户的松紧偏好：句内短、短语间中、句间长，保留自然节奏层次），单步原子生效并同步 C1 字幕。复杂口误与重拍请在清理后重新 read_script 再用 apply_script 处理。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "track": { "type": "string", "description": "可选轨道 ID，默认自动选择主口播轨" },
                    "only": { "type": "string", "description": "可选 \"fillers\" | \"silence\" | \"fillers,silence\"，默认 \"fillers,silence\"" },
                    "silence": { "type": "string", "description": "停顿压缩规则。**一般不传**：默认按用户设置的松紧偏好（紧凑 compress:120 / 标准 compress:160 / 舒缓 compress:300；按听感计算，换气与余音都算停顿）。只有用户本次明确要求更紧或更松时才传 \"compress:N\"（句间约 1.3N~1.7N 毫秒，N 越小越紧）；\"max:400\" 为统一封顶（所有停顿一样长，节奏机械，仅在用户要求极致紧凑时使用）" },
                    "maxPauseSeconds": { "type": "number", "description": "统一封顶的最大停顿秒数（所有停顿压成一样长，节奏机械；一般优先用 silence 分档规则）" },
                    "removeFillers": { "type": "boolean", "description": "是否删除固定无意义口癖词，默认随 only 决定" },
                    "cutPadMs": { "type": "integer", "description": "切口呼吸余量（毫秒，0~200），默认 60" },
                    "syncCaptions": { "type": "boolean", "description": "是否同步重生成 C1 字幕，默认 true" },
                    "rippleLinkedTracks": { "type": "boolean", "description": "是否让其他轨道（B-Roll、贴纸、音乐、音效、标记）跟随口播剪辑联动移动，默认 true" },
                    "snapToSilence": { "type": "boolean", "description": "是否按源音频能量把切点吸附到真实静音（修正 ASR 时间戳偏早导致的吞字/切音卡顿），默认 true" }
                }
            }
        },
        {
            "name": "diarize_speakers",
            "description": "说话人识别：按 ASR 分段提取声纹特征聚类，为每段标注 S1 / S2 …（结果缓存，之后 read_transcript / read_script 会带上说话人）。已知人数（如两人访谈）务必传 numSpeakers，自动估计在真人录音上可能误判；音色非常接近的同性别说话人可能被合并。需先完成转写。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "assetId": { "type": "string", "description": "可选素材 ID，默认口播主轨素材" },
                    "numSpeakers": { "type": "integer", "description": "说话人数（1~6），已知时务必传入" }
                }
            }
        },
        {
            "name": "find_highlights",
            "description": "从素材逐字稿中挑选高光片段候选（按强调词、问句 / 感叹、具体数字、语气强度、语速、句子完整度打分，返回理由与原文）。用于做切片 / 短视频高光：先看候选，再用 create_highlight_timeline 生成。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "assetId": { "type": "string", "description": "可选素材 ID，默认口播主轨素材" },
                    "minSec": { "type": "number", "description": "最短时长，默认 20" },
                    "maxSec": { "type": "number", "description": "最长时长，默认 60" },
                    "count": { "type": "integer", "description": "候选数量，默认 5" }
                }
            }
        },
        {
            "name": "create_highlight_timeline",
            "description": "把素材的一段源时间区间生成为新的时间轴（切点吸附到真实静音，按词级时间戳重建字幕），并切换到该时间轴。适合把 find_highlights 选出的片段做成独立短视频；之后可在新时间轴上继续 read_script / apply_script 精剪。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "startSec": { "type": "number" },
                    "endSec": { "type": "number" },
                    "assetId": { "type": "string", "description": "可选素材 ID，默认口播主轨素材" },
                    "name": { "type": "string", "description": "时间轴名称，默认「高光 N」" }
                },
                "required": ["startSec", "endSec"]
            }
        },
        {
            "name": "reframe_timeline",
            "description": "横屏转竖屏（或 1:1 / 4:5）智能重构图：复制当前时间轴为新画布，口播主轨视频按「填满画面 + 裁切窗口水平跟随主讲人脸」重构（死区防抖、限速平移、不露黑边）；人脸很小或常不在画面时（录屏 + 角落摄像头、远景）自动改为完整保留原画面。素材本来就是目标画幅（竖拍素材放在横屏画布里）时只换画布，配合 inPlace=true 直接改好当前时间轴。原时间轴不变，并切换到新时间轴。人脸轨迹每个素材只计算一次。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "aspect": { "type": "string", "description": "9:16（默认，抖音 / 视频号）| 3:4（小红书）| 4:5 | 1:1 | 16:9" },
                    "mode": { "type": "string", "description": "auto（默认，按人脸大小自动选择）| follow（强制跟随）| fit（完整保留）" },
                    "inPlace": { "type": "boolean", "description": "true = 直接转换当前时间轴（如高光切片时间轴），不另建新时间轴；默认 false" },
                    "name": { "type": "string", "description": "新时间轴名称" }
                }
            }
        },
        {
            "name": "begin_edit_session",
            "description": "开启草稿编辑会话：之后的所有修改只写入草稿副本、不改动真实工程，直到提交或放弃。mode=manual 时只能由用户在 OpenCut 中确认提交；mode=auto 时你可在自查通过后调用 commit_edit_session。生成 / 导出 / 删除工程不在会话范围内。",
            "inputSchema": {
                "type": "object",
                "properties": { "mode": { "type": "string", "description": "manual | auto，默认 manual" } }
            }
        },
        {
            "name": "review_edit_session",
            "description": "查看当前草稿相对真实工程的变更摘要（时长变化、增删改片段、转场 / 字幕样式 / 轨道变化）。",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "commit_edit_session",
            "description": "提交草稿（仅 auto 模式允许；manual 模式需用户在界面确认）。若草稿期间工程被他人修改会拒绝覆盖。",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "undo_edit",
            "description": "撤销自己最近的修改，时间轴回到改之前的样子（剪错、效果变差时用它，不要逐个删片段再重剪）。只能撤销自己的修改；期间工程被用户或别处改过会拒绝。撤销后片段编号以重新读取的为准。",
            "inputSchema": {
                "type": "object",
                "properties": { "steps": { "type": "integer", "description": "撤销几步（每次成功的修改算一步），默认 1，最多 20" } }
            }
        },
        {
            "name": "discard_edit_session",
            "description": "放弃当前草稿，真实工程保持不变。",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "set_caption_style",
            "description": "设置 C1 字幕轨的字幕样式（作用于全部字幕，预览与导出一致）。preset: clean(简洁描边) | boxed(底框) | bold-yellow(醒目黄字) | minimal(极简) | big-center(短视频大字，位置偏上避开平台按钮区)；可在预设基础上微调其余字段。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "preset": { "type": "string" },
                    "fontScale": { "type": "number", "description": "字号占画面高度比例，0.03~0.1；默认横屏 0.058、竖屏 0.041" },
                    "positionY": { "type": "number", "description": "字幕块垂直中心 0(顶)~1(底)，默认 0.86" },
                    "color": { "type": "string", "description": "文字颜色 #RRGGBB" },
                    "strokeColor": { "type": "string", "description": "描边颜色 #RRGGBB" },
                    "strokeWidth": { "type": "number", "description": "描边粗细占字号比例，0~0.25" },
                    "background": { "type": ["string", "null"], "description": "背景框颜色 #RRGGBBAA，null 为无底框" },
                    "bold": { "type": "boolean" }
                }
            }
        },
        {
            "name": "auto_place_captions",
            "description": "字幕自动避开人脸：在时间轴上按字幕位置抽样渲染最终画面（含画中画 / 缩放），用 macOS Vision 检测人脸，为 C1 字幕选一个绝大多数时刻都不压脸的统一高度（优先靠下，必要时移到画面上方）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "samples": { "type": "integer", "description": "抽样字幕数，默认 24（越多越准、越慢）" }
                }
            }
        },
        {
            "name": "normalize_loudness",
            "description": "响度标准化（EBU R128）：测量每个素材的整体响度并自动设置片段音量——人声轨到 speechLufs（默认 -16 LUFS，短视频平台常用），开启闪避的背景音乐轨到 musicLufs（默认 -28 LUFS）。每个素材只测一次并缓存。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "speechLufs": { "type": "number", "description": "人声 / 普通轨目标响度，默认 -16" },
                    "musicLufs": { "type": "number", "description": "闪避轨（背景音乐）目标响度，默认 -28" }
                }
            }
        },
        {
            "name": "add_background_music",
            "description": "添加背景音乐：自动选择空闲音频轨（或新建），从 startSec 铺到 endSec（默认铺满口播内容），素材不够长时循环；首尾自动淡入淡出；开启自动闪避（人声出现时压低）并按 -28 LUFS 设置音量。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "assetId": { "type": "string", "description": "音乐素材 ID（先用 import_local_media 导入）" },
                    "trackId": { "type": "string", "description": "可选目标音频轨" },
                    "startSec": { "type": "number", "description": "开始时间（秒），默认 0" },
                    "endSec": { "type": "number", "description": "结束时间（秒），默认为时间轴上音视频内容的结尾" },
                    "fadeInSec": { "type": "number", "description": "淡入时长，默认 1" },
                    "fadeOutSec": { "type": "number", "description": "淡出时长，默认 2" },
                    "duckingDb": { "type": "number", "description": "闪避深度（dB），默认 -12" }
                },
                "required": ["assetId"]
            }
        },
        {
            "name": "set_track_ducking",
            "description": "开启 / 关闭某音频轨的自动闪避（其他轨道有人声时压低本轨，常用于背景音乐轨）并设置深度。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "trackId": { "type": "string" },
                    "enabled": { "type": "boolean" },
                    "duckingDb": { "type": "number", "description": "闪避深度（dB，负数），默认 -12" }
                },
                "required": ["trackId", "enabled"]
            }
        },
        {
            "name": "apply_zoom",
            "description": "镜头推拉缩放预设（围绕锚点缩放，默认锚点在画面上中部人脸处）。preset: punch-in(静态推近，掩盖跳剪) | slow-zoom-in(整段缓推) | slow-zoom-out(整段缓拉) | push-in-fast(开头快速推近后保持，强调关键句) | reset(复位)。jumpCuts=true 时自动处理口播轨：每遇到一个跳剪就在「推近 / 原尺寸」之间交替（经典口播剪法），源连续的原地切分沿用前一段状态。请在剪辑定稿后再调用（重剪会清除动画）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "preset": { "type": "string", "description": "punch-in | slow-zoom-in | slow-zoom-out | push-in-fast | reset" },
                    "itemIds": { "type": "array", "items": { "type": "string" }, "description": "要套用的片段 ID 列表（与 jumpCuts 二选一）" },
                    "jumpCuts": { "type": "boolean", "description": "true = 口播轨跳剪处自动交替推近" },
                    "track": { "type": "string", "description": "jumpCuts 模式下的口播轨道 ID，默认自动选择" },
                    "amount": { "type": "number", "description": "放大比例，punch-in 默认 0.12，缓推默认 0.08，强调推近默认 0.15" },
                    "anchorX": { "type": "number", "description": "锚点 X（0~1），默认 0.5" },
                    "anchorY": { "type": "number", "description": "锚点 Y（0~1），默认 0.42（人脸常在画面上中部）" }
                },
                "required": ["preset"]
            }
        },
        {
            "name": "set_transition",
            "description": "在某片段与其同轨首尾相接的下一片段之间设置 / 修改 / 移除转场（以切点为中心，画面与音频同步交叉过渡）。type: crossfade(叠化) | dip-black(闪黑) | wipe-left(左擦除) | slide-left(左滑动) | zoom-in(推近)；type 为 none 表示移除。口播跳剪一般不加转场，换话题 / 段落切换时用短叠化或闪黑。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "outgoingItemId": { "type": "string", "description": "前一片段 ID（转场加在它与下一片段之间）" },
                    "type": { "type": "string", "description": "crossfade | dip-black | wipe-left | slide-left | zoom-in | none" },
                    "durationSec": { "type": "number", "description": "转场时长（秒），默认 0.5，最长受两侧片段时长限制" }
                },
                "required": ["outgoingItemId", "type"]
            }
        },
        {
            "name": "detach_audio",
            "description": "分离音频：把视频片段的原声放到音频轨上一条对齐的音频片段，二者关联（一起移动 / 分割 / 删除），视频自身静音。做 J/L 剪辑、单独调整原声音量或位置前使用。省略 itemIds 时分离口播主轨上的全部视频片段。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "itemIds": { "type": "array", "items": { "type": "string" }, "description": "要分离原声的视频片段 ID；省略则为主轨全部视频片段" }
                }
            }
        },
        {
            "name": "reattach_audio",
            "description": "恢复原声：删除视频片段分离出的关联音频，视频重新出声。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "itemIds": { "type": "array", "items": { "type": "string" }, "description": "视频片段 ID" }
                },
                "required": ["itemIds"]
            }
        },
        {
            "name": "jl_cut",
            "description": "J/L 剪辑：只移动两段相邻视频之间的画面切点，声音切点不动（两段会自动分离原声）。J = 下一段的声音先进来（画面切点后移，适合对话接话、提前引出下一段）；L = 上一段的声音延续到下一段画面（画面切点前移，适合先给反应镜头 / B-Roll）。用 itemId 指定切点右侧的视频片段，或用 atSec 指定切点所在时间（秒）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": { "type": "string", "description": "J | L" },
                    "itemId": { "type": "string", "description": "切点右侧的视频片段 ID" },
                    "atSec": { "type": "number", "description": "切点时间（秒），取主轨上离它最近的切点；与 itemId 二选一" },
                    "seconds": { "type": "number", "description": "错开的秒数，默认 0.5（建议 0.3~1.5）" }
                },
                "required": ["mode"]
            }
        },
        {
            "name": "refine_cuts",
            "description": "修复已剪好的口播轨切点：不改变剪辑内容，只把切在发音里的切点挪到真实静音，补回被吞掉的字尾/字头，并联动其他轨道、重建字幕。干净的切点不动，一次就修完，重复调用不会有新变化。validate_timeline 报 CUT_IN_SPEECH 时调用。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "track": { "type": "string", "description": "可选口播轨道 ID，默认自动选择" },
                    "syncCaptions": { "type": "boolean", "description": "是否同步重建 C1 字幕，默认 true" },
                    "rippleLinkedTracks": { "type": "boolean", "description": "其他轨道是否联动，默认 true" }
                }
            }
        },
        {
            "name": "fix_repeats",
            "description": "删连读口误：「我去我去招人」这类一口气说出来的重复，中间没有停顿，apply_script 剪了会吞字或留接痕，用本工具删。先不带 ids 调用，列出当前时间轴里的疑似重复（context 里【】是会删掉的字，kind=exact 是一字不差的重复，restart 是说到一半改口重说）；逐条判断是不是口误，再把确认的 id 传入 ids。工具会逐处试接并用本机语音识别听写核对，接得干净才删，否则保留原样并在 kept 里说明原因。字幕与其他轨道自动跟随。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "ids": { "type": "array", "items": { "type": "string" }, "description": "要删掉的重复；省略 = 只列出、不修改" },
                    "track": { "type": "string", "description": "可选口播轨道 ID，默认自动选择" }
                }
            }
        },
        {
            "name": "find_transcript",
            "description": "按关键词在当前已剪辑时间轴中定位某句话何时说出，返回精确的时间轴帧区间（fromFrame..toFrame）与秒数，用于锚定 B-Roll、文字卡或标记。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "要查找的台词片段" },
                    "track": { "type": "string", "description": "可选限定轨道 ID" },
                    "limit": { "type": "integer", "description": "最多返回命中条数，默认 10" }
                },
                "required": ["query"]
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
        },
        {
            "name": "read_captions",
            "description": "读取当前时间轴 C1 字幕轨的全部字幕条目（含 itemId、时间码；超长的带 tooLong 与字数），用于字幕校对与审片。分页返回：有 nextOffset 时用它继续读。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "offset": { "type": "integer", "description": "从第几条开始，默认 0" },
                    "limit": { "type": "integer", "description": "最多返回几条，默认 150，上限 300" },
                    "fromFrame": { "type": "integer", "description": "只返回与 [fromFrame, toFrame) 重叠的字幕" },
                    "toFrame": { "type": "integer" },
                    "onlyTooLong": { "type": "boolean", "description": "只返回超长的字幕" }
                }
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
        },
        {
            "name": "edit_captions",
            "description": "批量同步或修改 C1 字幕轨：action=\"sync_from_transcript\" 按当前已剪辑时间轴自动重生成精准对齐的字幕（只替换自动字幕，人工校对过或手动添加的保留）；action=\"update\" 批量修改指定 itemId 的错字/文案；action=\"show\"/\"hide\" 控制字幕显隐。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["sync_from_transcript", "update", "show", "hide"] },
                    "track": { "type": "string", "description": "sync_from_transcript 时可选指定口播轨道" },
                    "assetId": { "type": "string", "description": "sync_from_transcript 时可选：只重新生成该素材的字幕" },
                    "updates": {
                        "type": "array",
                        "description": "action=update 时的批量改动列表",
                        "items": {
                            "type": "object",
                            "properties": {
                                "itemId": { "type": "string" },
                                "text": { "type": "string" },
                                "disabled": { "type": "boolean" }
                            },
                            "required": ["itemId"]
                        }
                    }
                },
                "required": ["action"]
            }
        },
        {
            "name": "validate_timeline",
            "description": "【改完必调自查工具】确定性成片技术质检：主轨黑缝 / 开头黑场、同轨重叠、素材缺失、字幕越界 / 超长、残留长气口、没识别出文字但有声音的停顿（UNSCRIPTED_SOUND，默认保留）、切点声音质量、分离原声与画面错位（AV_OUT_OF_SYNC）、混音爆音（AUDIO_CLIPPING）、竖拍素材用着横屏画布（CANVAS_ORIENTATION）、画面看不见（INVISIBLE_CLIP / OFF_CANVAS / TOO_SMALL / CROP_TOO_MUCH）、关键帧落在片段外、极短碎片（TINY_CLIP）、复合片段缺失 / 为空、视频结束后仍有声音或叠加画面、低帧率素材慢放卡顿。每条问题带 severity（blocker 必须修 / warn 应修 / info 提示）、itemId 与时间。返回 jumpCutFrames 供 view_timeline_frames 视觉抽检。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "checkAudio": { "type": "boolean", "description": "是否扫描混音爆音（默认开启；超过 30 分钟的时间轴默认跳过）" }
                }
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
        },
        {
            "name": "fix_timeline_issues",
            "description": "自动修复 validate_timeline 报出的机械问题（修法确定，不需要判断）：BLACK_GAP（主轨黑缝 / 开头黑场，后面内容前移补齐）、TINY_CLIP（删除极短碎片）、AV_OUT_OF_SYNC（按画面重新对齐分离的原声）、KEYFRAME_OUT_OF_RANGE（把动画收进片段范围）、AUDIO_AFTER_VIDEO_END / OVERLAY_AFTER_VIDEO_END（跨过视频结尾的裁到结尾、声音加淡出；完全在结尾之后的内容不动，需自行决定删除或移动）。codes 省略时修复全部可修项。返回修复说明与修复后的复查结果。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "codes": { "type": "array", "items": { "type": "string" }, "description": "只修这些问题码；省略 = 全部可修项" }
                }
            }
        },
        {
            "name": "view_timeline_frames",
            "description": "使用 Rust wgpu GPU 合成器渲染成片画面并返回 PNG 图像，供多模态 Agent 改完自查画面、切点与字幕安全区。支持单帧 frame、批量 frames 数组（最多 6 帧）、cuts=true 以拼图形式覆盖全部跳剪切点（每次最多 24 个，按返回的 cutOffset 继续翻页直到覆盖全部），或 changes=true 看图验收本轮改动过的片段（变速、动画、定格、裁剪、新加的画面等）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "frame": { "type": "integer", "description": "单帧帧号" },
                    "frames": {
                        "type": "array",
                        "items": { "type": "integer" },
                        "description": "批量帧号列表（最多 6 帧）"
                    },
                    "cuts": { "type": "boolean", "description": "true = 抽检全部跳剪切点两侧画面（拼图，分页）" },
                    "changes": { "type": "boolean", "description": "true = 看图验收本轮改动过的片段（每处抽开头 / 中间 / 结尾，删除处抽前后衔接；只返回还没看过的，分批）" },
                    "includeReviewed": { "type": "boolean", "description": "changes=true 时连已看过的改动一起重看（修复后复查用）" },
                    "cutOffset": { "type": "integer", "description": "cuts=true 时的翻页偏移，取上次返回的 nextCutOffset" },
                    "width": { "type": "integer", "description": "渲染宽度（160~1280），默认 640" },
                    "height": { "type": "integer", "description": "渲染高度（90~720），默认 360" }
                }
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
        },
        {
            "name": "set_speed",
            "description": "片段变速（视频 / 音频 / 复合片段），源内容不变、自动重算片段时长并顺延后面的内容（主轨变速时其他轨道跟随），分离出的关联原声一起变速，声音默认保持音调。三选一：rate=匀速倍速（0.1~10，会清除曲线）；curve=曲线预设 montage(蒙太奇：快-慢-快) | hero(英雄时刻：中段大幅慢放) | bullet(子弹时间：中段极慢) | jump(跳接：中段快进) | flash-in(闪进：开头快) | flash-out(闪出：结尾快) | ease-in(先缓后急) | ease-out(先急后缓)；points=自定义曲线 [[u, 速度], ...]（u 为片段内归一化时间 0~1，速度相对基础倍速）。复合片段只支持 rate。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "itemId": { "type": "string" },
                    "rate": { "type": "number", "description": "匀速倍速，如 2 = 2 倍速，0.5 = 慢放一半" },
                    "curve": { "type": "string", "description": "曲线预设 ID" },
                    "points": { "type": "array", "items": { "type": "array", "items": { "type": "number" } }, "description": "自定义曲线点 [[0,1],[0.5,0.2],[1,1]]" }
                },
                "required": ["itemId"]
            }
        },
        {
            "name": "set_keyframes",
            "description": "设置片段某个属性的关键帧动画（替换该属性已有关键帧；keyframes 为空数组表示清除该属性动画）。prop: x / y（画布百分比位移，0 = 居中）| scale（等比缩放，1 = 原尺寸）| rotation（度）| opacity（0~1）| brightness / contrast / saturation（1 = 原样）| volume（1 = 原音量）。时间用 atSec（相对片段开头的秒数）或 frame（片段内帧号）。easing（从本关键帧到下一个的缓动）：linear | ease（缓入缓出，默认）| ease-out | hold（保持后跳变）| cubic-bezier(x1,y1,x2,y2)。可用 animations 一次设置多个属性。复合片段的动画会作用到其内部全部内容。镜头推拉优先用 apply_zoom。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "itemId": { "type": "string" },
                    "prop": { "type": "string" },
                    "keyframes": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "atSec": { "type": "number" },
                                "frame": { "type": "integer" },
                                "value": { "type": "number" },
                                "easing": { "type": "string" }
                            },
                            "required": ["value"]
                        }
                    },
                    "animations": {
                        "type": "array",
                        "description": "多个属性：[{prop, keyframes}]",
                        "items": { "type": "object", "properties": { "prop": { "type": "string" }, "keyframes": { "type": "array" } }, "required": ["prop", "keyframes"] }
                    }
                },
                "required": ["itemId"]
            }
        },
        {
            "name": "freeze_frame",
            "description": "定格帧：截取视频片段在 atSec（时间轴秒数）处的原分辨率画面，在该处切开片段并插入一段静帧（默认 3 秒），后面的内容顺延（主轨定格时其他轨道跟随；静帧期间没有原声）。常用于结尾定格、强调某个瞬间。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "itemId": { "type": "string", "description": "视频片段 ID；省略时取 atSec 处主轨上的视频片段" },
                    "atSec": { "type": "number", "description": "定格时间点（时间轴秒数）；省略时为片段最后一帧" },
                    "durationSec": { "type": "number", "description": "静帧时长（秒），默认 3" }
                }
            }
        },
        {
            "name": "reverse_clip",
            "description": "倒放：把视频 / 音频片段（画面与声音）倒放，片段时长不变；会在后台生成倒序文件（长片段需要一些时间，最长 10 分钟）。undo=true 取消倒放恢复原片。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "itemId": { "type": "string" },
                    "undo": { "type": "boolean" }
                },
                "required": ["itemId"]
            }
        },
        {
            "name": "pack_compound",
            "description": "把多个片段打包为一个复合片段（连同关联片段），之后可整体移动、加动画 / 调色 / 变速（作用到内部全部内容）。返回复合片段 ID。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "itemIds": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["itemIds"]
            }
        },
        {
            "name": "unpack_compound",
            "description": "解包复合片段：内部片段放回时间轴原位置（外层的变换 / 动画 / 调色已合并进内部片段）。只拆最外面一层，里面的复合片段保持完整，需要时再解包。",
            "inputSchema": {
                "type": "object",
                "properties": { "itemId": { "type": "string" } },
                "required": ["itemId"]
            }
        },
        {
            "name": "load_skill",
            "description": "按 slug 加载内置或用户自定义 SKILL.md 剪辑指南；不传 slug 时列出所有可用技能。",
            "inputSchema": {
                "type": "object",
                "properties": { "slug": { "type": "string" } }
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
        }
    ])
}

fn format_transcript_segments_for_agent(resp: &LocalTranscribeResponse) -> Vec<Value> {
    let mut out = Vec::with_capacity(resp.segments.len().max(resp.cues.len()));
    let mut prev_end_ms = 0_u64;

    if !resp.segments.is_empty() {
        for (idx, seg) in resp.segments.iter().enumerate() {
            let gap_before_sec = if seg.start_ms > prev_end_ms {
                ((seg.start_ms - prev_end_ms) as f64 / 1000.0 * 100.0).round() / 100.0
            } else {
                0.0
            };
            prev_end_ms = prev_end_ms.max(seg.end_ms);
            out.push(json!({
                "index": idx + 1,
                "startSec": ((seg.start_ms as f64) / 1000.0 * 100.0).round() / 100.0,
                "endSec": ((seg.end_ms as f64) / 1000.0 * 100.0).round() / 100.0,
                "gapBeforeSec": gap_before_sec,
                "text": seg.text,
            }));
        }
    } else {
        for (idx, cue) in resp.cues.iter().enumerate() {
            let gap_before_sec = if cue.start_ms > prev_end_ms {
                ((cue.start_ms - prev_end_ms) as f64 / 1000.0 * 100.0).round() / 100.0
            } else {
                0.0
            };
            prev_end_ms = prev_end_ms.max(cue.end_ms);
            out.push(json!({
                "index": idx + 1,
                "startSec": ((cue.start_ms as f64) / 1000.0 * 100.0).round() / 100.0,
                "endSec": ((cue.end_ms as f64) / 1000.0 * 100.0).round() / 100.0,
                "gapBeforeSec": gap_before_sec,
                "text": cue.text,
            }));
        }
    }
    out
}

/// 保存后的片段（磁吸、避让会改变它的位置和轨道）
fn saved_clip<'a>(doc: &'a ProjectDoc, id: &str) -> Option<&'a TimelineItem> {
    doc.timelines.iter().find(|t| t.id == doc.active_timeline_id)?.items.iter().find(|i| i.id == id)
}

fn load_target_doc(state: &McpServerState) -> Result<ProjectDoc, String> {
    let doc = read_target_doc(state)?;
    // 素材可能换过位置（重新链接）：之后按现在的文件判断逐字稿是否还对得上
    crate::caption_sync::follow_media(&state.store, &doc);
    Ok(doc)
}

fn read_target_doc(state: &McpServerState) -> Result<ProjectDoc, String> {
    let id = state.target_project_id()?;
    // 自己的草稿会话期间读写都针对草稿副本；别人的草稿对其他调用方不可见
    if let Some(session) = crate::edit_session::get(&id).filter(|s| s.owner == state.caller.owner()) {
        return Ok(session.doc);
    }
    state
        .store
        .load_project(&id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("目标工程不存在: {id}"))
}

fn save_and_notify(state: &McpServerState, mut doc: ProjectDoc, expected_rev: u64) -> Result<ProjectDoc, String> {
    let project_id = doc.id.clone();
    let tool = CURRENT_TOOL.with(|t| t.borrow().clone());
    let owner = state.caller.owner();
    let before = crate::edit_session::prepare(&state.store, &project_id, &owner, expected_rev)?
        .map(|s| s.doc)
        .or_else(|| state.store.load_project(&project_id).ok().flatten());
    // 与手动剪辑同一规则：编辑后对活跃时间轴应用主轨磁吸（主轨首尾相接，其他轨道跟随主轨内容）
    if let Some(before) = &before {
        if let (Some(prev), Some(next)) = (
            before.timelines.iter().find(|t| t.id == doc.active_timeline_id),
            doc.timelines.iter_mut().find(|t| t.id == before.active_timeline_id),
        ) {
            let placed = opencut_core::tracks::placed_ids(prev, next);
            opencut_core::magnetic::magnetize(prev, next);
            // 添加 / 挪动片段不压住同轨已有内容（磁吸会挪动其他片段，放在它之后判断）
            if matches!(tool.as_str(), "add_clip" | "update_clip") {
                opencut_core::tracks::avoid_overlaps(next, &placed);
            }
        }
    }
    // 统一护栏：锁定轨道上的内容不允许被任何工具改动
    if let Some(before) = &before {
        if let Some(msg) = crate::guard::locked_track_violation(before, &doc) {
            return Err(msg);
        }
    }
    // 结构护栏：不允许写入引用不存在的素材、编号重复、复合片段套进自己等修改
    if let Some(before) = &before {
        let new = opencut_core::integrity::introduced(before, &doc);
        if !new.is_empty() {
            let list: Vec<&str> = new.iter().take(5).map(|p| p.message.as_str()).collect();
            return Err(format!("本次修改会让工程结构出错，已拒绝：{}", list.join("；")));
        }
    }
    let (saved, drafted) = crate::edit_session::write(&state.store, &owner, doc, expected_rev, &tool)?;
    // 草稿不落盘，只通知界面刷新草稿审阅卡片
    let _ = state.change_tx.send(if drafted { format!("draft:{project_id}") } else { project_id.clone() });
    record_touched(before.as_ref(), &saved, &tool);
    remember_undo(&project_id, &owner, &tool, before, &saved);
    Ok(saved)
}

/// 记下本次修改涉及的片段（与修改前的活跃时间轴比较），供 view_timeline_frames(changes) 看图验收
fn record_touched(before: Option<&ProjectDoc>, doc: &ProjectDoc, tool: &str) {
    let Some(before) = before else { return };
    let (Some(old), Some(new)) = (
        before.timelines.iter().find(|t| t.id == doc.active_timeline_id),
        doc.timelines.iter().find(|t| t.id == doc.active_timeline_id),
    ) else {
        return;
    };
    crate::inspect::record_changes(&doc.id, crate::inspect::diff_touched(old, new, tool));
}

/// 每个工程最近的工具修改（改之前的样子），供 undo_edit 逐步撤销
struct UndoStep {
    owner: String,
    tool: String,
    before: ProjectDoc,
    after: ProjectDoc,
}

const UNDO_STEPS: usize = 20;

fn undo_steps() -> &'static std::sync::Mutex<std::collections::HashMap<String, Vec<UndoStep>>> {
    static MAP: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Vec<UndoStep>>>> = std::sync::OnceLock::new();
    MAP.get_or_init(Default::default)
}

/// 内容是否相同（不看版本号、更新时间和选中状态）
pub(crate) fn same_content(a: &ProjectDoc, b: &ProjectDoc) -> bool {
    let strip = |d: &ProjectDoc| {
        let mut tls = d.timelines.clone();
        for t in &mut tls {
            t.selected_id = None;
            t.selected_ids.clear();
        }
        tls
    };
    a.active_timeline_id == b.active_timeline_id && a.assets == b.assets && strip(a) == strip(b)
}

fn remember_undo(project_id: &str, owner: &str, tool: &str, before: Option<ProjectDoc>, after: &ProjectDoc) {
    let (Some(before), Ok(mut map)) = (before, undo_steps().lock()) else { return };
    if same_content(&before, after) {
        return;
    }
    let steps = map.entry(project_id.to_string()).or_default();
    steps.push(UndoStep { owner: owner.into(), tool: tool.into(), before, after: after.clone() });
    if steps.len() > UNDO_STEPS {
        steps.remove(0);
    }
}

/// 撤销自己最近的几次修改：直接回到改之前的样子。期间工程被别处改过时拒绝，免得盖掉用户的修改
fn undo_edits(state: &McpServerState, count: usize) -> Result<Value, String> {
    let doc = load_target_doc(state)?;
    let (project_id, owner) = (doc.id.clone(), state.caller.owner());
    let mut map = undo_steps().lock().map_err(|_| "撤销记录锁异常".to_string())?;
    let steps = map.entry(project_id.clone()).or_default();
    let mut target = doc.clone();
    let mut undone: Vec<String> = Vec::new();
    while undone.len() < count {
        let Some(step) = steps.get(steps.len().wrapping_sub(1 + undone.len())) else { break };
        if step.owner != owner || !same_content(&step.after, &target) {
            break;
        }
        undone.push(step.tool.clone());
        target = step.before.clone();
    }
    if undone.is_empty() {
        return Err("没有可以撤销的修改：本轮还没改过，或之后工程已在别处被修改".into());
    }
    // 只撤销剪辑内容：期间改过的工程名等保留
    target = ProjectDoc { timelines: target.timelines, assets: target.assets, active_timeline_id: target.active_timeline_id, ..doc.clone() };
    crate::edit_session::prepare(&state.store, &project_id, &owner, doc.revision)?;
    let (saved, drafted) = crate::edit_session::write(&state.store, &owner, target, doc.revision, "undo_edit")?;
    let _ = state.change_tx.send(if drafted { format!("draft:{project_id}") } else { project_id.clone() });
    steps.truncate(steps.len() - undone.len());
    record_touched(Some(&doc), &saved, "undo_edit");
    Ok(json!({
        "undone": undone,
        "remainingUndoSteps": steps.iter().rev().take_while(|s| s.owner == owner).count(),
        "projectRevision": saved.revision,
        "note": "时间轴已回到修改前，片段和字幕编号以重新读取的为准",
    }))
}

/// 工程概况：不含逐个片段（长工程有几百个，全部返回会占掉大量上下文）
fn project_overview(doc: &ProjectDoc) -> Value {
    let timelines: Vec<Value> = doc
        .timelines
        .iter()
        .map(|t| {
            let mut per_track: std::collections::BTreeMap<&str, usize> = Default::default();
            for i in &t.items {
                *per_track.entry(i.track_id.as_str()).or_default() += 1;
            }
            let end = t.items.iter().map(|i| i.start_frame + i.duration_in_frames).max().unwrap_or(0);
            json!({
                "id": t.id,
                "name": t.name,
                "active": t.id == doc.active_timeline_id,
                "isCompound": t.is_compound,
                "width": t.width,
                "height": t.height,
                "fps": t.fps,
                "durationInFrames": end,
                "trackOrder": t.track_order,
                "itemsPerTrack": per_track,
            })
        })
        .collect();
    json!({
        "id": doc.id,
        "name": doc.name,
        "revision": doc.revision,
        "activeTimelineId": doc.active_timeline_id,
        "assets": doc.assets,
        "timelines": timelines,
    })
}

fn text_result(val: Value) -> Value {
    json!({
        "content": [{
            "type": "text",
            "text": serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
        }]
    })
}

fn error_result(msg: impl Into<String>) -> Value {
    json!({
        "isError": true,
        "content": [{ "type": "text", "text": msg.into() }]
    })
}

fn active_timeline_mut(doc: &mut ProjectDoc) -> Result<&mut opencut_core::Timeline, String> {
    let id = doc.active_timeline_id.clone();
    doc.timelines.iter_mut().find(|t| t.id == id).ok_or_else(|| "未找到活跃时间轴".to_string())
}

fn doc_asset(doc: &ProjectDoc, item: &TimelineItem) -> Result<opencut_core::MediaAsset, String> {
    let id = item.source_asset_id.as_deref().ok_or("片段没有关联素材")?;
    doc.assets.iter().find(|a| a.id == id).cloned().ok_or_else(|| format!("素材不存在: {id}"))
}

/// OpenCut 数据目录（同桌面端：OPENCUT_DATA_DIR 或 ~/.opencut）
/// 单页片段 JSON 的字符上限（带大量关键帧的片段会很大，光限制个数不够）
const TIMELINE_PAGE_CHARS: usize = 30_000;

/// 片段 → JSON，省略取默认值的字段
fn compact_item(item: &TimelineItem) -> Result<Value, String> {
    let mut v = serde_json::to_value(item).map_err(|e| e.to_string())?;
    let defaults = [
        ("disabled", json!(false)),
        ("fadeInFrames", json!(0)),
        ("fadeOutFrames", json!(0)),
        ("playbackRate", json!(1.0)),
        ("preservePitch", json!(true)),
        ("volume", json!(1.0)),
        ("filters", serde_json::to_value(opencut_core::ClipFilters::default()).map_err(|e| e.to_string())?),
        ("transform", serde_json::to_value(opencut_core::ClipTransform::default()).map_err(|e| e.to_string())?),
    ];
    if let Some(map) = v.as_object_mut() {
        map.retain(|k, val| !val.is_null() && !defaults.iter().any(|(dk, dv)| dk == k && dv == val));
        map.remove("captionSource");
    }
    Ok(v)
}

/// 时间轴概况 + 一页片段
fn timeline_page(tl: &opencut_core::Timeline, args: &Value) -> Result<Value, String> {
    let track = args["trackId"].as_str().filter(|t| !t.is_empty());
    let with_captions = args["includeCaptions"].as_bool().unwrap_or(false) || track == Some("C1");
    let (from, to) = (args["fromFrame"].as_i64().unwrap_or(i64::MIN), args["toFrame"].as_i64().unwrap_or(i64::MAX));
    let mut items: Vec<&TimelineItem> = tl
        .items
        .iter()
        .filter(|i| track.is_none_or(|t| i.track_id == t))
        .filter(|i| with_captions || !crate::ripple::is_caption_item(i))
        .filter(|i| i.start_frame < to && i.start_frame + i.duration_in_frames > from)
        .collect();
    items.sort_by(|a, b| (a.start_frame, &a.track_id, &a.id).cmp(&(b.start_frame, &b.track_id, &b.id)));

    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    let limit = args["limit"].as_u64().unwrap_or(100).clamp(1, 300) as usize;
    let (mut page, mut chars) = (Vec::new(), 0usize);
    for item in items.iter().skip(offset).take(limit) {
        let v = compact_item(item)?;
        chars += v.to_string().chars().count();
        if !page.is_empty() && chars > TIMELINE_PAGE_CHARS {
            break;
        }
        page.push(v);
    }

    let mut head = tl.clone();
    head.items = Vec::new();
    let mut out = serde_json::to_value(&head).map_err(|e| e.to_string())?;
    let next = offset + page.len();
    out["items"] = json!(page);
    out["itemCount"] = json!(tl.items.len());
    out["matchedCount"] = json!(items.len());
    out["durationInFrames"] = json!(tl.items.iter().map(|i| i.start_frame + i.duration_in_frames).max().unwrap_or(0));
    if next < items.len() {
        out["nextOffset"] = json!(next);
    }
    if !with_captions {
        let captions = tl.items.iter().filter(|i| crate::ripple::is_caption_item(i)).count();
        if captions > 0 {
            out["captionsNotListed"] = json!(captions);
        }
    }
    Ok(out)
}

pub(crate) fn data_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("OPENCUT_DATA_DIR") {
        return PathBuf::from(custom);
    }
    dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")).join(".opencut")
}

/// 每个切点抽两帧（切前 / 切后）拼成一格；每张拼图 4 列 × 3 行 = 6 个切点
const CUTS_PER_SHEET: usize = 6;
const MAX_SHEETS_PER_CALL: usize = 4;

/// 把等尺寸 RGBA 帧按 `cols` 列平铺成一张拼图（格间留 4px 深色分隔）
fn tile_frames(frames: &[opencut_media_io::RgbaFrame], cols: usize) -> opencut_media_io::RgbaFrame {
    let gap = 4_usize;
    let (fw, fh) = frames
        .first()
        .map(|f| (f.width as usize, f.height as usize))
        .unwrap_or((2, 2));
    let rows = frames.len().div_ceil(cols.max(1)).max(1);
    let cols = cols.min(frames.len().max(1));
    let w = cols * fw + (cols - 1) * gap;
    let h = rows * fh + (rows - 1) * gap;
    let mut data = vec![0_u8; w * h * 4];
    for px in data.chunks_exact_mut(4) {
        px.copy_from_slice(&[24, 24, 28, 255]);
    }
    for (idx, f) in frames.iter().enumerate() {
        let (cx, cy) = (idx % cols, idx / cols);
        let (ox, oy) = (cx * (fw + gap), cy * (fh + gap));
        for row in 0..fh.min(f.height as usize) {
            let src = &f.data[row * f.width as usize * 4..(row * f.width as usize + fw) * 4];
            let dst_start = ((oy + row) * w + ox) * 4;
            data[dst_start..dst_start + fw * 4].copy_from_slice(src);
        }
    }
    opencut_media_io::RgbaFrame {
        width: w as u32,
        height: h as u32,
        data,
    }
}

/// `view_timeline_frames(cuts=true)`：覆盖全部跳剪切点（分页），每个切点渲染切前 2 帧 / 切后 2 帧并拼图返回
fn render_cut_contact_sheets(
    state: &McpServerState,
    doc: &ProjectDoc,
    tl: &opencut_core::Timeline,
    args: &Value,
) -> Result<Value, String> {
    let report = validate_active_timeline(doc, tl, &state.store);
    let mut cuts: Vec<i64> = report["jumpCutFrames"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    cuts.sort_unstable();
    cuts.dedup();
    let max_end = tl
        .items
        .iter()
        .filter(|i| !i.disabled)
        .map(|i| i.start_frame + i.duration_in_frames)
        .max()
        .unwrap_or(0);
    let last_frame = max_end.saturating_sub(1).max(0);
    let offset = args["cutOffset"].as_u64().unwrap_or(0) as usize;
    let page: Vec<i64> = cuts
        .iter()
        .skip(offset)
        .take(CUTS_PER_SHEET * MAX_SHEETS_PER_CALL)
        .copied()
        .collect();
    let next_offset = offset + page.len();

    let (tw, th) = (320_u32, 180_u32);
    let mut guard = state
        .compositor
        .lock()
        .map_err(|_| "GPU 合成器锁异常".to_string())?;
    if guard.is_none() {
        *guard = Some(GpuCompositor::new().map_err(|e| e.to_string())?);
    }
    let compositor = guard.as_mut().expect("compositor initialized");
    let fps_f = tl.fps.max(1) as f64;

    let mut content: Vec<Value> = Vec::new();
    content.push(json!({
        "type": "text",
        "text": format!(
            "共 {} 个跳剪切点，本次抽检第 {}~{} 个（每格左=切前 2 帧，右=切后 2 帧，按行从左到右）。{}",
            cuts.len(),
            if page.is_empty() { 0 } else { offset + 1 },
            next_offset,
            if next_offset < cuts.len() {
                format!("还有 {} 个未检，请以 cutOffset={next_offset} 继续调用。", cuts.len() - next_offset)
            } else {
                "已覆盖全部切点。".to_string()
            }
        )
    }));

    for (sheet_idx, chunk) in page.chunks(CUTS_PER_SHEET).enumerate() {
        let mut tiles = Vec::with_capacity(chunk.len() * 2);
        let mut legend = Vec::with_capacity(chunk.len());
        for (i, &cf) in chunk.iter().enumerate() {
            for f in [(cf - 2).max(0), (cf + 2).min(last_frame)] {
                let rendered = compositor
                    .render_timeline_frame(doc, f, tw, th)
                    .map_err(|e| e.to_string())?;
                tiles.push(rendered.frame);
            }
            legend.push(format!(
                "#{} 切点帧 {cf} ({:.2}s)",
                offset + sheet_idx * CUTS_PER_SHEET + i + 1,
                cf as f64 / fps_f
            ));
        }
        let sheet = tile_frames(&tiles, 4);
        let png = encode_rgba_to_png(&sheet).map_err(|e| e.to_string())?;
        content.push(json!({ "type": "text", "text": legend.join("；") }));
        content.push(json!({ "type": "image", "mimeType": "image/png", "data": BASE64.encode(png) }));
    }
    if page.is_empty() {
        // 无切点时退化为首尾帧
        for f in [(tl.fps.max(1) as i64 / 2).min(last_frame), last_frame] {
            let rendered = compositor
                .render_timeline_frame(doc, f, 640, 360)
                .map_err(|e| e.to_string())?;
            let png = encode_rgba_to_png(&rendered.frame).map_err(|e| e.to_string())?;
            content.push(json!({ "type": "text", "text": format!("第 {f} 帧") }));
            content.push(json!({ "type": "image", "mimeType": "image/png", "data": BASE64.encode(png) }));
        }
    }
    Ok(json!({ "content": content, "totalCuts": cuts.len(), "nextCutOffset": if next_offset < cuts.len() { json!(next_offset) } else { Value::Null } }))
}

/// 每张改动拼图 4 行（每行一个改动：3 帧）
const CHANGES_PER_SHEET: usize = 4;

/// 看图验收本轮改动：每个改动过的片段抽开头 / 中间 / 结尾，删除处抽前后衔接
fn render_change_contact_sheets(
    state: &McpServerState,
    doc: &ProjectDoc,
    tl: &opencut_core::Timeline,
    args: &Value,
) -> Result<Value, String> {
    let include_reviewed = args["includeReviewed"].as_bool().unwrap_or(false);
    let (batch, remaining) =
        crate::inspect::take_changes_page(&doc.id, include_reviewed, CHANGES_PER_SHEET * MAX_SHEETS_PER_CALL);
    let max_end = tl.items.iter().filter(|i| !i.disabled).map(|i| i.start_frame + i.duration_in_frames).max().unwrap_or(0);
    let last_frame = (max_end - 1).max(0);
    let rows: Vec<(Vec<i64>, String)> = batch.iter().filter_map(|t| crate::inspect::review_frames(tl, t)).collect();
    let mut content: Vec<Value> = Vec::new();
    if rows.is_empty() {
        content.push(json!({ "type": "text", "text": "没有待验收的改动（本轮还没有修改片段，或已全部看过；includeReviewed=true 可重看）。" }));
        return Ok(json!({ "content": content, "remaining": 0 }));
    }
    content.push(json!({
        "type": "text",
        "text": format!(
            "本次验收 {} 处改动（每行一处，从左到右 3 帧）。重点看：画面是否黑屏 / 跑出画面 / 被裁坏，动画方向与幅度是否合理，字幕和文字是否被挡或越界，定格 / 倒放 / 变速是否符合预期。{}",
            rows.len(),
            if remaining > 0 { format!("还有 {remaining} 处未看，请再次调用 changes=true 继续。") } else { "已覆盖全部改动。".into() }
        )
    }));
    let mut guard = state.compositor.lock().map_err(|_| "GPU 合成器锁异常".to_string())?;
    if guard.is_none() {
        *guard = Some(GpuCompositor::new().map_err(|e| e.to_string())?);
    }
    let compositor = guard.as_mut().expect("compositor initialized");
    let (tw, th) = (320_u32, 180_u32);
    for (sheet_idx, chunk) in rows.chunks(CHANGES_PER_SHEET).enumerate() {
        let mut tiles = Vec::new();
        let mut legend = Vec::new();
        for (i, (frames, desc)) in chunk.iter().enumerate() {
            let mut fs: Vec<i64> = frames.iter().map(|f| (*f).clamp(0, last_frame)).collect();
            while fs.len() < 3 {
                fs.push(*fs.last().unwrap_or(&0));
            }
            for f in fs.iter().take(3) {
                tiles.push(compositor.render_timeline_frame(doc, *f, tw, th).map_err(|e| e.to_string())?.frame);
            }
            legend.push(format!("#{} {desc}", sheet_idx * CHANGES_PER_SHEET + i + 1));
        }
        let sheet = tile_frames(&tiles, 3);
        let png = encode_rgba_to_png(&sheet).map_err(|e| e.to_string())?;
        content.push(json!({ "type": "text", "text": legend.join("；") }));
        content.push(json!({ "type": "image", "mimeType": "image/png", "data": BASE64.encode(png) }));
    }
    Ok(json!({ "content": content, "remaining": remaining }))
}

/// 指定素材；未指定时取口播主轨上第一个音视频片段的素材
fn speech_asset(state: &McpServerState, doc: &ProjectDoc, asset_id: Option<&str>) -> Result<opencut_core::MediaAsset, String> {
    if let Some(aid) = asset_id.filter(|s| !s.trim().is_empty()) {
        return doc.assets.iter().find(|a| a.id == aid).cloned().ok_or_else(|| format!("素材池中未找到资产: {aid}"));
    }
    let tl = doc
        .timelines
        .iter()
        .find(|t| t.id == doc.active_timeline_id)
        .ok_or_else(|| "未找到活跃时间轴".to_string())?;
    let track = resolve_speech_track(doc, tl, &state.store, None).ok();
    let aid = tl
        .items
        .iter()
        .filter(|i| track.as_deref().is_none_or(|t| i.track_id == t))
        .find(|i| matches!(i.kind, ClipKind::Video | ClipKind::Audio) && i.source_asset_id.is_some())
        .and_then(|i| i.source_asset_id.clone())
        .ok_or_else(|| "时间轴上没有音视频素材".to_string())?;
    doc.assets.iter().find(|a| a.id == aid).cloned().ok_or_else(|| format!("素材池中未找到资产: {aid}"))
}

/// 素材人脸轨迹（每 2 秒一个采样），按素材 ID + 文件大小 / 修改时间缓存在 KV 中
fn asset_face_track(state: &McpServerState, asset: &opencut_core::MediaAsset) -> Option<Vec<opencut_media_io::FaceSample>> {
    let path = PathBuf::from(asset.original_file_path.as_deref().unwrap_or(asset.src.as_str()));
    let meta = std::fs::metadata(&path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let key = format!("facetrack:v1:{}:{}:{}", asset.id, meta.len(), mtime);
    if let Some(track) = state.store.get_kv(&key).ok().flatten().and_then(|v| serde_json::from_str(&v).ok()) {
        return Some(track);
    }
    let track = opencut_media_io::face_track(&path, 2.0).ok()?;
    let _ = state.store.set_kv(&key, &serde_json::to_string(&track).ok()?);
    Some(track)
}

/// 素材整体响度（LUFS），按素材 ID + 文件大小 / 修改时间缓存在 KV 中
fn asset_loudness(state: &McpServerState, asset: &opencut_core::MediaAsset) -> Option<f64> {
    let path = PathBuf::from(asset.original_file_path.as_deref().unwrap_or(asset.src.as_str()));
    let meta = std::fs::metadata(&path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let key = format!("loudness:v2:{}:{}:{}", asset.id, meta.len(), mtime);
    if let Some(v) = state.store.get_kv(&key).ok().flatten().and_then(|v| v.parse::<f64>().ok()) {
        return Some(v);
    }
    let l = opencut_media_io::measure_integrated_loudness(&path).ok()?;
    let _ = state.store.set_kv(&key, &l.to_string());
    Some(l)
}

thread_local! {
    /// 当前执行中的工具名（草稿会话记录「执行过哪些修改」）
    static CURRENT_TOOL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

pub fn handle_tool_call(state: &McpServerState, name: &str, args: &Value) -> Value {
    CURRENT_TOOL.with(|t| *t.borrow_mut() = name.to_string());
    // 执行过程实时上报给 AI 面板（只报本轮 Agent 的调用，其他 MCP 客户端的操作不混进来）
    let report = state.caller.is_agent_turn();
    let call_id = crate::activity::next_call_id();
    if report {
        crate::activity::tool_start(call_id, name, args);
    }
    let started = std::time::Instant::now();
    // 一轮 Agent 停止或结束后，迟到的调用一律不执行（执行到一半的由 `edit_session::write` 拦下）
    let res = match state.caller.check_running(name).and_then(|_| dispatch_tool(state, name, args)) {
        Ok(res) => res,
        Err(err) => error_result(err),
    };
    if report {
        crate::activity::tool_end(call_id, name, &res, started.elapsed().as_millis());
    }
    res
}

fn dispatch_tool(state: &McpServerState, name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "opencut_status" => {
            let active = state.target_project_id().ok();
            let port = *state.bound_port.lock().expect("port lock");
            Ok(text_result(json!({
                "service": "opencut-mcp-server",
                "version": env!("CARGO_PKG_VERSION"),
                "port": port,
                "activeProjectId": active,
                "uiProjectId": *state.active_project_id.lock().expect("active lock"),
            })))
        }

        "list_projects" => {
            let list = state.store.list_projects().map_err(|e| e.to_string())?;
            Ok(text_result(json!({ "projects": list })))
        }

        "create_project" => {
            let project_name = args["name"].as_str().unwrap_or("未命名工程");
            let doc = state
                .store
                .create_project(project_name)
                .map_err(|e| e.to_string())?;
            // 只切换调用方自己的目标，不影响界面与其他调用方
            state.caller.set_target(&doc.id);
            let _ = state.change_tx.send(doc.id.clone());
            Ok(text_result(json!({ "created": doc })))
        }

        "target_project" => {
            let id = args["projectId"]
                .as_str()
                .ok_or_else(|| "缺少 projectId 参数".to_string())?;
            let exists = state
                .store
                .load_project(id)
                .map_err(|e| e.to_string())?
                .is_some();
            if !exists {
                return Err(format!("工程不存在: {id}"));
            }
            state.caller.set_target(id);
            Ok(text_result(json!({ "activeProjectId": id })))
        }

        "read_project" => {
            let doc = load_target_doc(state)?;
            Ok(text_result(project_overview(&doc)))
        }

        "read_timeline" => {
            let doc = load_target_doc(state)?;
            let tl = doc
                .timelines
                .iter()
                .find(|t| t.id == doc.active_timeline_id)
                .or_else(|| doc.timelines.first())
                .ok_or_else(|| "工程中不存在时间轴".to_string())?;
            let mut out = timeline_page(tl, args)?;
            // 复合片段：附上内部内容摘要（子时间轴本身不在这里展开）
            let compounds: Vec<Value> = tl
                .items
                .iter()
                .filter(|i| opencut_core::compound::is_compound(i))
                .filter_map(|c| {
                    let sub = doc.timelines.iter().find(|t| Some(&t.id) == c.source_asset_id.as_ref())?;
                    Some(json!({
                        "itemId": c.id,
                        "name": sub.name,
                        "subTimelineId": sub.id,
                        "innerItems": sub.items.iter().map(|i| json!({
                            "id": i.id, "kind": i.kind, "trackId": i.track_id,
                            "startFrame": i.start_frame, "durationInFrames": i.duration_in_frames,
                            "label": i.label, "text": i.text,
                        })).collect::<Vec<_>>(),
                    }))
                })
                .collect();
            if !compounds.is_empty() {
                out["compounds"] = json!(compounds);
            }
            Ok(text_result(out))
        }

        "import_local_media" => {
            let path = args["path"]
                .as_str()
                .ok_or_else(|| "缺少 path 参数".to_string())?;
            let asset = register_import(&PathBuf::from(path), &data_dir().join("converted")).map_err(|e| e.to_string())?;
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            doc.assets.push(asset.clone());
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({
                "asset": asset,
                "projectRevision": saved.revision,
            })))
        }

        "add_clip" => {
            let kind_str = args["kind"].as_str().unwrap_or("text");
            let kind = match kind_str {
                "video" => ClipKind::Video,
                "audio" => ClipKind::Audio,
                "image" => ClipKind::Image,
                "solid" => ClipKind::Solid,
                _ => ClipKind::Text,
            };
            let start_frame = args["startFrame"].as_i64().unwrap_or(0).max(0);
            let default_track = match kind {
                ClipKind::Audio => "A1",
                ClipKind::Text => "C1",
                _ => "V1",
            };
            let track_id = args["trackId"].as_str().unwrap_or(default_track).to_string();

            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let source_sec = args["sourceAssetId"]
                .as_str()
                .and_then(|id| doc.assets.iter().find(|a| a.id == id))
                .and_then(|a| a.duration_sec)
                .filter(|d| *d > 0.0);
            let source_size = args["sourceAssetId"]
                .as_str()
                .and_then(|id| doc.assets.iter().find(|a| a.id == id))
                .and_then(|a| a.width.zip(a.height));
            let active_id = doc.active_timeline_id.clone();
            let tl = doc
                .timelines
                .iter_mut()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            // 第一个画面决定横竖：竖屏素材放进横屏画布会两侧黑边、字幕伸到黑边里（与界面手动添加一致）
            let visual = |k: ClipKind| matches!(k, ClipKind::Video | ClipKind::Image);
            if let Some((w, h)) = source_size.filter(|_| visual(kind) && !tl.items.iter().any(|i| visual(i.kind))) {
                if (w > h && tl.width < tl.height) || (w < h && tl.width > tl.height) {
                    let was_portrait = tl.height > tl.width;
                    std::mem::swap(&mut tl.width, &mut tl.height);
                    tl.caption_style.follow_orientation(was_portrait, !was_portrait);
                }
            }

            // 不写时长时与界面手动添加一致：音视频放整段，图片 5 秒，文字 3 秒
            let default_sec = match kind {
                ClipKind::Video | ClipKind::Audio => source_sec.unwrap_or(5.0),
                ClipKind::Image => 5.0,
                _ => 3.0,
            };
            let duration = args["durationInFrames"]
                .as_i64()
                .unwrap_or_else(|| (default_sec * tl.fps.max(1) as f64).round() as i64)
                .max(1);
            let item = TimelineItem {
                id: format!("clip_{}", uuid::Uuid::new_v4().simple()),
                kind,
                track_id,
                start_frame,
                duration_in_frames: duration,
                src_in_frame: 0,
                playback_rate: 1.0,
                source_asset_id: args["sourceAssetId"].as_str().map(str::to_string),
                text: args["text"].as_str().map(str::to_string),
                transform: ClipTransform::default(),
                filters: ClipFilters::default(),
                volume: 1.0,
                fade_in_frames: 0,
                fade_out_frames: 0,
                disabled: false,
                label: args["label"]
                    .as_str()
                    .or_else(|| args["text"].as_str())
                    .map(str::to_string),
                    link_group: None,
                    audio_detached: false,
                    preserve_pitch: true,
                    reversed_from: None,
                    // 来源素材为空 = 不是转写生成的：重新生成字幕时保留
                    caption_source: args["text"]
                        .as_str()
                        .map(|t| opencut_core::CaptionSource { asset_id: String::new(), text: t.to_string() }),
            };
            let created_id = item.id.clone();
            tl.items.push(item.clone());
            tl.selected_id = Some(created_id.clone());
            tl.selected_ids = vec![created_id];

            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({
                "clip": saved_clip(&saved, &item.id).unwrap_or(&item),
                "projectRevision": saved.revision,
            })))
        }

        "split_clip" => {
            let item_id = args["itemId"]
                .as_str()
                .ok_or_else(|| "缺少 itemId 参数".to_string())?;
            let split_frame = args["splitFrame"]
                .as_i64()
                .ok_or_else(|| "缺少 splitFrame 参数".to_string())?;
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let tl = active_timeline_mut(&mut doc)?;
            // 与手动分割同一规则：关联片段（分离出的原声）在同一帧一起分割
            let right_id = format!("clip_{}", uuid::Uuid::new_v4().simple());
            crate::clip_ops::split_linked(tl, item_id, split_frame, &right_id)?;
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({
                "leftId": item_id,
                "rightId": right_id,
                "splitFrame": split_frame,
                "projectRevision": saved.revision,
            })))
        }

        "update_clip" => {
            let item_id = args["itemId"]
                .as_str()
                .ok_or_else(|| "缺少 itemId 参数".to_string())?;
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let active_id = doc.active_timeline_id.clone();
            let tl = doc
                .timelines
                .iter_mut()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;

            let item = tl
                .items
                .iter_mut()
                .find(|i| i.id == item_id)
                .ok_or_else(|| format!("未找到片段: {item_id}"))?;

            if let Some(v) = args["startFrame"].as_i64() {
                item.start_frame = v.max(0);
            }
            if let Some(v) = args["durationInFrames"].as_i64() {
                item.duration_in_frames = v.max(1);
            }
            if let Some(s) = args["text"].as_str() {
                item.text = Some(s.to_string());
            }
            if let Some(s) = args["label"].as_str() {
                item.label = Some(s.to_string());
            }
            if let Some(v) = args["volume"].as_f64() {
                item.volume = (v as f32).clamp(0.0, 2.0);
            }
            if let Some(v) = args["fadeInFrames"].as_i64() {
                item.fade_in_frames = v.max(0);
            }
            if let Some(v) = args["fadeOutFrames"].as_i64() {
                item.fade_out_frames = v.max(0);
            }
            if let Some(v) = args["brightness"].as_f64() {
                item.filters.brightness = v as f32;
            }
            if let Some(v) = args["contrast"].as_f64() {
                item.filters.contrast = v as f32;
            }
            if let Some(v) = args["saturation"].as_f64() {
                item.filters.saturation = v as f32;
            }
            if let Some(v) = args["blur"].as_f64() {
                item.filters.blur = (v as f32).max(0.0);
            }
            // lutPath: 字符串设置 LUT，空字符串或 null 移除
            if let Some(v) = args.get("lutPath") {
                let path = v.as_str().map(str::trim).filter(|p| !p.is_empty());
                if let Some(p) = path {
                    if !std::path::Path::new(p).is_file() {
                        return Err(format!("LUT 文件不存在: {p}"));
                    }
                }
                item.filters.lut_path = path.map(str::to_string);
            }
            if let Some(v) = args["lutStrength"].as_f64() {
                item.filters.lut_strength = (v as f32).clamp(0.0, 1.0);
            }
            if let Some(v) = args["x"].as_f64() {
                item.transform.x = v as f32;
            }
            if let Some(v) = args["y"].as_f64() {
                item.transform.y = v as f32;
            }
            if let Some(v) = args["scale"].as_f64() {
                item.transform.scale_x = v as f32;
                item.transform.scale_y = v as f32;
            }
            if let Some(v) = args["rotation"].as_f64() {
                item.transform.rotation = v as f32;
            }
            if let Some(v) = args["opacity"].as_f64() {
                item.transform.opacity = (v as f32).clamp(0.0, 1.0);
            }
            if let Some(v) = args["disabled"].as_bool() {
                item.disabled = v;
            }
            let crop = |v: f64| (v as f32).clamp(0.0, 0.49);
            if let Some(v) = args["cropLeft"].as_f64() {
                item.transform.crop_left = crop(v);
            }
            if let Some(v) = args["cropTop"].as_f64() {
                item.transform.crop_top = crop(v);
            }
            if let Some(v) = args["cropRight"].as_f64() {
                item.transform.crop_right = crop(v);
            }
            if let Some(v) = args["cropBottom"].as_f64() {
                item.transform.crop_bottom = crop(v);
            }
            if let Some(v) = args["preservePitch"].as_bool() {
                item.preserve_pitch = v;
            }

            let updated = item.clone();
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({
                "clip": saved_clip(&saved, item_id).unwrap_or(&updated),
                "projectRevision": saved.revision,
            })))
        }

        "remove_clip" => {
            let item_id = args["itemId"]
                .as_str()
                .ok_or_else(|| "缺少 itemId 参数".to_string())?;
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let tl = active_timeline_mut(&mut doc)?;
            if !tl.items.iter().any(|i| i.id == item_id) {
                return Err(format!("未找到片段: {item_id}"));
            }
            // 与手动删除同一规则：连同关联原声一起删；主轨开启磁吸时后面内容自动补位（保存时统一处理）
            let removed = crate::clip_ops::remove_items(tl, &[item_id.to_string()]);
            if removed == 0 {
                return Err("片段所在轨道已锁定，没有删除；请只修改未锁定的轨道，或请用户先解锁".into());
            }
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({
                "removedId": item_id,
                "removedCount": removed,
                "projectRevision": saved.revision,
            })))
        }

        "ripple_delete_clip" => {
            let item_id = args["itemId"]
                .as_str()
                .ok_or_else(|| "缺少 itemId 参数".to_string())?;
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let tl = active_timeline_mut(&mut doc)?;
            let dur = tl
                .items
                .iter()
                .find(|i| i.id == item_id)
                .map(|i| i.duration_in_frames)
                .ok_or_else(|| format!("未找到片段: {item_id}"))?;
            let removed = crate::clip_ops::ripple_delete_items(tl, &[item_id.to_string()]);
            if removed == 0 {
                return Err("片段所在轨道已锁定，没有删除；请只修改未锁定的轨道，或请用户先解锁".into());
            }
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({
                "rippleDeletedId": item_id,
                "removedCount": removed,
                "shiftedFrames": dur,
                "projectRevision": saved.revision,
            })))
        }

        "add_marker" => {
            let frame = args["frame"].as_i64().unwrap_or(0).max(0);
            let label = args["label"].as_str().unwrap_or("AI 标记").to_string();
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let active_id = doc.active_timeline_id.clone();
            let tl = doc
                .timelines
                .iter_mut()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            let marker = MarkerItem {
                id: format!("mk_{}", uuid::Uuid::new_v4().simple()),
                from_frame: frame,
                duration_frames: 0,
                label,
                color: Some("#38bdf8".into()),
            };
            tl.markers.push(marker.clone());
            tl.markers.sort_by_key(|m| m.from_frame);
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({
                "marker": marker,
                "projectRevision": saved.revision,
            })))
        }

        "transcribe_asset_local" => {
            let doc = load_target_doc(state)?;
            let language = args["language"].as_str().map(str::to_string);
            let force = args["force"].as_bool().unwrap_or(false);
            let write_captions = args["writeCaptions"].as_bool().unwrap_or(true);

            let active_id = doc.active_timeline_id.clone();
            let active_tl = doc
                .timelines
                .iter()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;

            let asset = if let Some(aid) = args["assetId"].as_str().filter(|s| !s.trim().is_empty()) {
                doc.assets
                    .iter()
                    .find(|a| a.id == aid)
                    .cloned()
                    .ok_or_else(|| format!("素材池中未找到资产: {aid}"))?
            } else {
                let first_aid = active_tl
                    .items
                    .iter()
                    .find(|i| matches!(i.kind, ClipKind::Video | ClipKind::Audio) && i.source_asset_id.is_some())
                    .and_then(|i| i.source_asset_id.as_deref());
                doc.assets
                    .iter()
                    .find(|a| Some(a.id.as_str()) == first_aid)
                    .or_else(|| doc.assets.iter().find(|a| matches!(a.kind, MediaKind::Video | MediaKind::Audio)))
                    .cloned()
                    .ok_or_else(|| "当前工程中没有可转写的音视频素材".to_string())?
            };

            let cached_resp = if force { None } else { load_transcript_words(&state.store, &asset.id) };

            let (resp, from_cache) = if let Some(hit) = cached_resp {
                (hit, true)
            } else {
                let settings: AsrSettings = state
                    .store
                    .get_kv("asr_settings")
                    .ok()
                    .flatten()
                    .and_then(|raw| serde_json::from_str(&raw).ok())
                    .unwrap_or_default();
                let media_path = asset.original_file_path.clone().unwrap_or(asset.src.clone());
                let mut fresh = transcribe_with_settings(
                    &LocalTranscribeRequest {
                        media_path: media_path.clone(),
                        language,
                        model_path: None,
                        max_chars_per_cue: Some(22),
                    },
                    &settings,
                )
                .map_err(|e| e.to_string())?;
                save_fresh_transcript(&state.store, &asset.id, std::path::Path::new(&media_path), &mut fresh)?;
                (fresh, false)
            };

            let mut project_rev = doc.revision;
            let mut captions = Value::Null;
            if write_captions {
                // 识别可能要几分钟，期间工程可能已被修改：重新读取最新工程再写字幕
                let mut doc = load_target_doc(state)?;
                let expected = doc.revision;
                let report = sync_captions(&mut doc, &state.store, Some(&asset.id), None)?;
                captions = json!({
                    "written": report.written,
                    "keptManual": report.kept,
                    "note": if report.clips == 0 { "该素材还没放到时间轴，只保存了逐字稿，没有写字幕" } else { "字幕已按片段在时间轴上的位置写入，人工校对过的字幕保留" },
                });
                if report.written > 0 {
                    project_rev = save_and_notify(state, doc, expected)?.revision;
                }
            }

            let formatted_segments = format_transcript_segments_for_agent(&resp);
            Ok(text_result(json!({
                "assetId": asset.id,
                "assetName": asset.name,
                "fromCache": from_cache,
                "usedBackend": resp.used_backend,
                "model": resp.model_path,
                "segmentCount": formatted_segments.len(),
                "segments": formatted_segments,
                "captions": captions,
                "projectRevision": project_rev,
            })))
        }

        "read_transcript" => {
            let doc = load_target_doc(state)?;
            let active_tl = doc
                .timelines
                .iter()
                .find(|t| t.id == doc.active_timeline_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;

            let asset = if let Some(aid) = args["assetId"].as_str().filter(|s| !s.trim().is_empty()) {
                doc.assets
                    .iter()
                    .find(|a| a.id == aid)
                    .cloned()
                    .ok_or_else(|| format!("素材池中未找到资产: {aid}"))?
            } else {
                let first_aid = active_tl
                    .items
                    .iter()
                    .find(|i| matches!(i.kind, ClipKind::Video | ClipKind::Audio) && i.source_asset_id.is_some())
                    .and_then(|i| i.source_asset_id.as_deref());
                doc.assets
                    .iter()
                    .find(|a| Some(a.id.as_str()) == first_aid)
                    .or_else(|| doc.assets.iter().find(|a| matches!(a.kind, MediaKind::Video | MediaKind::Audio)))
                    .cloned()
                    .ok_or_else(|| "当前工程中没有音视频素材".to_string())?
            };

            let Some(resp) = load_transcript_words(&state.store, &asset.id) else {
                return Ok(text_result(json!({
                    "hasTranscript": false,
                    "assetId": asset.id,
                    "assetName": asset.name,
                    "message": "该素材尚未完成 ASR 语音转写，请先调用 transcribe_asset_local 执行转写。"
                })));
            };

            let mut formatted_segments = format_transcript_segments_for_agent(&resp);
            let speakers = crate::highlights::load_speakers(&state.store, &asset.id);
            if let Some(spans) = speakers.as_deref() {
                for seg in formatted_segments.iter_mut() {
                    let mid = ((seg["startSec"].as_f64().unwrap_or(0.0) + seg["endSec"].as_f64().unwrap_or(0.0)) * 500.0) as u64;
                    if let Some(who) = crate::highlights::speaker_at(spans, mid) {
                        seg["speaker"] = json!(who);
                    }
                }
            }
            Ok(text_result(json!({
                "hasTranscript": true,
                "hasSpeakers": speakers.is_some(),
                "assetId": asset.id,
                "assetName": asset.name,
                "usedBackend": resp.used_backend,
                "model": resp.model_path,
                "segmentCount": formatted_segments.len(),
                "segments": formatted_segments,
            })))
        }

        "apply_transcript_cuts" => {
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let pad_sec = args["padSec"].as_f64().unwrap_or(0.05).clamp(0.0, 0.4);
            let sync_captions = args["syncCaptions"].as_bool().unwrap_or(true);

            let active_id = doc.active_timeline_id.clone();
            let tl_ref = doc
                .timelines
                .iter()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            let fps = tl_ref.fps.max(1) as f64;

            let target_item = if let Some(iid) = args["itemId"].as_str().filter(|s| !s.trim().is_empty()) {
                tl_ref
                    .items
                    .iter()
                    .find(|i| i.id == iid)
                    .cloned()
                    .ok_or_else(|| format!("未找到片段: {iid}"))?
            } else {
                tl_ref
                    .items
                    .iter()
                    .find(|i| matches!(i.kind, ClipKind::Video | ClipKind::Audio) && i.source_asset_id.is_some())
                    .cloned()
                    .ok_or_else(|| "主时间轴上没有可粗剪的音视频片段".to_string())?
            };

            let clip_src_start = (target_item.src_in_frame as f64) / fps;
            let clip_src_end =
                clip_src_start + opencut_core::clip_ops::src_length(&target_item) / fps;

            let keep_ranges: Vec<(f64, f64, Option<String>)> =
                if let Some(arr) = args["keepRangesSec"].as_array() {
                    let mut out = Vec::new();
                    for item in arr {
                        let s = item["startSec"].as_f64().unwrap_or(0.0);
                        let e = item["endSec"].as_f64().unwrap_or(0.0);
                        let label = item["label"].as_str().map(str::to_string);
                        let cs = (s - pad_sec).max(clip_src_start);
                        let ce = (e + pad_sec).min(clip_src_end);
                        if ce > cs + 0.04 {
                            out.push((cs, ce, label));
                        }
                    }
                    out.sort_by(|a, b| a.0.total_cmp(&b.0));
                    let mut merged: Vec<(f64, f64, Option<String>)> = Vec::new();
                    for (s, e, lbl) in out {
                        if let Some(last) = merged.last_mut() {
                            if s <= last.1 + 0.05 {
                                last.1 = last.1.max(e);
                                continue;
                            }
                        }
                        merged.push((s, e, lbl));
                    }
                    merged
                } else if let Some(arr) = args["removeRangesSec"].as_array() {
                    let mut removes: Vec<(f64, f64)> = arr
                        .iter()
                        .filter_map(|item| {
                            let s = item["startSec"].as_f64()?;
                            let e = item["endSec"].as_f64()?;
                            if e > s { Some((s, e)) } else { None }
                        })
                        .collect();
                    removes.sort_by(|a, b| a.0.total_cmp(&b.0));
                    let mut kept: Vec<(f64, f64, Option<String>)> = Vec::new();
                    let mut cursor = clip_src_start;
                    for (rs, re) in removes {
                        let cut_s = (rs + pad_sec).clamp(clip_src_start, clip_src_end);
                        let cut_e = (re - pad_sec).clamp(clip_src_start, clip_src_end);
                        if cut_e <= cut_s {
                            continue;
                        }
                        if cut_s > cursor + 0.05 {
                            kept.push((cursor, cut_s, None));
                        }
                        cursor = cursor.max(cut_e);
                    }
                    if clip_src_end > cursor + 0.05 {
                        kept.push((cursor, clip_src_end, None));
                    }
                    kept
                } else {
                    return Err("请传入 keepRangesSec 或 removeRangesSec 参数".into());
                };

            if keep_ranges.is_empty() {
                return Err("计算后的保留区间为空，未执行剪辑".into());
            }

            // 切点吸附到真实静音：修正 ASR 时间戳偏早造成的吞字（不越过相邻字，不超出原片段范围）
            let keep_ranges: Vec<(f64, f64, Option<String>)> = if args["snapToSilence"].as_bool().unwrap_or(true) {
                let asset_path = target_item.source_asset_id.as_deref().and_then(|aid| {
                    doc.assets.iter().find(|a| a.id == aid).map(|a| {
                        PathBuf::from(a.original_file_path.as_deref().unwrap_or(a.src.as_str()))
                    })
                });
                let env = asset_path.filter(|p| p.is_file()).and_then(|p| EnergyEnvelope::load(&p));
                if let Some(env) = env {
                    let bounds = target_item
                        .source_asset_id
                        .as_deref()
                        .and_then(|aid| load_transcript_words(&state.store, aid))
                        .map(|resp| {
                            WordBounds::new(
                                resp.segments
                                    .iter()
                                    .flat_map(|seg| seg.words.iter().map(|w| (w.start_ms, w.end_ms)))
                                    .collect(),
                            )
                        });
                    let mut snapped: Vec<(f64, f64, Option<String>)> = keep_ranges
                        .into_iter()
                        .map(|(s, e, label)| {
                            let (ns, ne) = snap_span(
                                &env,
                                bounds.as_ref(),
                                (s * 1000.0).round().max(0.0) as u64,
                                (e * 1000.0).round().max(0.0) as u64,
                            );
                            (
                                (ns as f64 / 1000.0).max(clip_src_start),
                                (ne as f64 / 1000.0).min(clip_src_end),
                                label,
                            )
                        })
                        .collect();
                    // 吸附后若相邻保留段在源上相接或重叠则合并，避免同一段声音播两遍
                    snapped.sort_by(|a, b| a.0.total_cmp(&b.0));
                    let mut merged: Vec<(f64, f64, Option<String>)> = Vec::with_capacity(snapped.len());
                    for r in snapped {
                        match merged.last_mut() {
                            Some(last) if r.0 <= last.1 => last.1 = last.1.max(r.1),
                            _ => merged.push(r),
                        }
                    }
                    merged
                } else {
                    keep_ranges
                }
            } else {
                keep_ranges
            };

            let ripple_linked = args["rippleLinkedTracks"].as_bool().unwrap_or(true);
            let mut new_clips: Vec<TimelineItem> = Vec::with_capacity(keep_ranges.len());
            let mut cursor_frame = target_item.start_frame;
            let base_label = target_item.label.clone().unwrap_or_else(|| "粗剪片段".into());

            // 源时间段 → 新时间轴起点（毫秒），供词级字幕重建；旧帧 → 新帧，供其他轨道联动
            let mut caption_mapping: Vec<CaptionSeg> = Vec::with_capacity(keep_ranges.len());
            let mut ripple_segs: Vec<RippleSeg> = Vec::with_capacity(keep_ranges.len());
            let mut prev_src_end_frame = i64::MIN;

            for (idx, (s_sec, e_sec, seg_label)) in keep_ranges.iter().enumerate() {
                // 开头向下、结尾向上取整到帧，绝不因帧网格切进发音
                let (mut src_in, mut src_frames) = frames_covering(
                    (*s_sec * 1000.0).round().max(0.0) as u64,
                    (*e_sec * 1000.0).round().max(0.0) as u64,
                    fps,
                );
                // 与上一段源上相接时共用帧边界，避免重复播放一帧
                if src_in < prev_src_end_frame {
                    let end_f = src_in + src_frames;
                    src_in = prev_src_end_frame;
                    src_frames = (end_f - src_in).max(1);
                }
                prev_src_end_frame = src_in + src_frames;
                // 时长按倍速 / 变速曲线换算，关键帧动画跟随各自的内容
                let (mut piece, local_start) = opencut_core::clip_ops::slice_source(&target_item, src_in, src_frames);
                let dur_frames = piece.duration_in_frames;
                piece.id = format!("clip_{}", uuid::Uuid::new_v4().simple());
                piece.start_frame = cursor_frame;
                piece.fade_in_frames = if idx == 0 { target_item.fade_in_frames } else { 0 };
                piece.fade_out_frames = if idx + 1 == keep_ranges.len() {
                    target_item.fade_out_frames
                } else {
                    0
                };
                piece.label = Some(
                    seg_label
                        .clone()
                        .unwrap_or_else(|| format!("{base_label} #{}", idx + 1)),
                );
                caption_mapping.push(CaptionSeg::from_clip(&piece, fps));
                ripple_segs.push(RippleSeg::for_piece(&target_item, local_start, &piece));
                cursor_frame += dur_frames;
                new_clips.push(piece);
            }

            let new_total_frames = cursor_frame - target_item.start_frame;
            let saved_frames = (target_item.duration_in_frames - new_total_frames).max(0);
            let orig_end = target_item.start_frame + target_item.duration_in_frames;
            let track_id = target_item.track_id.clone();
            let ripple_map = RippleMap::new(ripple_segs, (target_item.start_frame, orig_end), cursor_frame);

            let sync_captions = sync_captions
                && target_item
                    .source_asset_id
                    .as_deref()
                    .is_some_and(|aid| load_transcript_words(&state.store, aid).is_some());

            let tl = doc
                .timelines
                .iter_mut()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            let before = tl.clone();
            tl.items.retain(|i| i.id != target_item.id);

            // 只替换被剪片段范围内的字幕；范围外字幕保留，范围后整体前移
            if sync_captions {
                let old_layout = target_item.source_asset_id.iter().map(|a| (a.clone(), vec![CaptionSeg::from_clip(&target_item, fps)])).collect();
                let auto = AutoCaptions::load(&state.store, &old_layout, fps);
                clear_captions_in_span(tl, &ripple_map, |i| auto.is_auto(i));
            }
            let ripple_report = ripple_linked_items(tl, &ripple_map, |i| {
                if sync_captions && is_caption_item(i) {
                    return false;
                }
                // 关闭联动时仍保持旧行为：同轨后续片段波纹前移
                ripple_linked || (i.track_id == track_id && i.start_frame >= orig_end)
            });

            let first_new_id = new_clips.first().map(|c| c.id.clone());
            tl.items.extend(new_clips.iter().cloned());
            // 已分离原声的视频：按新片段重建对齐的音频
            tl.rebuild_linked_audio(&track_id, Some(&before));
            // 原片段已被拆成新片段：两端的转场接到新的首尾片段上
            let origin = new_clips.iter().map(|c| (c.id.clone(), target_item.id.clone())).collect();
            crate::ripple::carry_transitions(tl, &origin);
            tl.selected_id = first_new_id.clone();
            tl.selected_ids = first_new_id.into_iter().collect();

            let synced_caption_count = if sync_captions {
                let mut mapping = std::collections::HashMap::new();
                mapping.insert(
                    target_item.source_asset_id.clone().unwrap_or_default(),
                    caption_mapping,
                );
                rebuild_synced_captions(tl, &state.store, &mapping)
            } else {
                0
            };

            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({
                "changed": true,
                "originalItemId": target_item.id,
                "keptSegmentCount": new_clips.len(),
                "syncedCaptionCount": synced_caption_count,
                "linkedItemsMoved": ripple_report.moved_items,
                "markersMoved": ripple_report.moved_markers,
                "originalDurationSec": ((target_item.duration_in_frames as f64) / fps * 100.0).round() / 100.0,
                "newDurationSec": ((new_total_frames as f64) / fps * 100.0).round() / 100.0,
                "savedSec": ((saved_frames as f64) / fps * 100.0).round() / 100.0,
                "projectRevision": saved.revision,
            })))
        }

        "read_script" => {
            let doc = load_target_doc(state)?;
            let tl = doc
                .timelines
                .iter()
                .find(|t| t.id == doc.active_timeline_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            let track = args["track"].as_str();
            let show_silence = args["showSilence"].as_bool().unwrap_or(false);
            let include_timecodes = args["includeTimecodes"].as_bool().unwrap_or(false);
            let built = build_timeline_script(&doc, tl, &state.store, track, show_silence)?;
            let long_pauses = built.rows.iter().filter(|r| r.pause_before_ms >= 800).count();
            // 已做说话人识别时附上每行的说话人（不写进 timeline.md，避免影响 apply_script 的逐字比对）
            let row_speakers: Vec<Value> = built
                .rows
                .iter()
                .filter_map(|r| {
                    let spans = crate::highlights::load_speakers(&state.store, &r.asset_id)?;
                    let first = r.words.first()?;
                    let who = crate::highlights::speaker_at(&spans, (first.start_ms + first.end_ms) / 2)?;
                    Some(json!({ "sn": r.sn, "speaker": who }))
                })
                .collect();
            let timeline_md = if include_timecodes {
                render_timed_script_markdown(&built)
            } else {
                built.markdown
            };
            Ok(text_result(json!({
                "rowSpeakers": row_speakers,
                "trackId": built.track_id,
                "stamp": built.stamp,
                "segmentCount": built.rows.len(),
                "totalDurationSec": built.total_duration_sec,
                "longPauseCount": long_pauses,
                "timelineMd": timeline_md,
            })))
        }

        // 界面逐字稿编辑器专用（不在工具列表中公开给 Agent）
        "read_transcript_view" => {
            let doc = load_target_doc(state)?;
            let tl = doc
                .timelines
                .iter()
                .find(|t| t.id == doc.active_timeline_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            Ok(text_result(crate::script_editor::transcript_view(&doc, tl, &state.store, args["track"].as_str())?))
        }
        "apply_transcript_deletions" | "apply_transcript_edits" => {
            let stamp = args["stamp"].as_str().ok_or_else(|| "缺少 stamp".to_string())?;
            let mut edits = crate::script_editor::TranscriptEdits::default();
            for d in args["deletions"].as_array().cloned().unwrap_or_default() {
                let (Some(sn), Some(words)) = (d["sn"].as_u64(), d["words"].as_array()) else {
                    continue;
                };
                edits
                    .deleted
                    .entry(sn as usize)
                    .or_default()
                    .extend(words.iter().filter_map(|w| w.as_u64()).map(|w| w as usize));
            }
            for r in args["restores"].as_array().cloned().unwrap_or_default() {
                if let (Some(sn), Some(after), Some(s_ms), Some(e_ms)) =
                    (r["sn"].as_u64(), r["afterIndex"].as_i64(), r["startMs"].as_u64(), r["endMs"].as_u64())
                {
                    edits.restores.push((sn as usize, after, s_ms, e_ms));
                }
            }
            edits.order = args["order"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_u64()).map(|v| v as usize).collect());
            let deletes = edits.deleted.values().map(|v| v.len()).sum::<usize>();
            if deletes == 0 && edits.restores.is_empty() && edits.order.is_none() {
                return Err("没有要应用的修改".into());
            }
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let mut res = crate::script_editor::apply_transcript_edits(
                &mut doc,
                &state.store,
                args["track"].as_str(),
                stamp,
                &edits,
            )?;
            let saved = save_and_notify(state, doc, expected)?;
            if let Some(obj) = res.as_object_mut() {
                obj.insert("projectRevision".into(), json!(saved.revision));
            }
            Ok(text_result(res))
        }
        "apply_script" => {
            let track = args["track"].as_str();
            let preview = args["preview"].as_bool().unwrap_or(false);
            let sync_captions = args["syncCaptions"].as_bool().unwrap_or(true);
            let cut_pad_ms = args["cutPadMs"].as_u64().unwrap_or(60).min(200);
            let ripple_linked = args["rippleLinkedTracks"].as_bool().unwrap_or(true);
            let snap_to_silence = args["snapToSilence"].as_bool().unwrap_or(true);

            let parse_str_list = |v: &Value| -> Option<Vec<String>> {
                v.as_array().map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()).or_else(|| x.as_u64().map(|n| format!("s{n}"))))
                        .collect()
                })
            };
            let keep_segments = parse_str_list(&args["keepSegments"]);
            let drop_segments = parse_str_list(&args["dropSegments"]);

            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let mut res = if keep_segments.is_some() || drop_segments.is_some() {
                apply_segment_plan(
                    &mut doc,
                    &state.store,
                    track,
                    args["stamp"].as_str(),
                    keep_segments.as_deref(),
                    drop_segments.as_deref(),
                    preview,
                    sync_captions,
                    cut_pad_ms,
                    ripple_linked,
                    snap_to_silence,
                )?
            } else {
                let timeline_md = args["timelineMd"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| "apply_script 需要提供 timelineMd，或提供 keepSegments / dropSegments".to_string())?;
                apply_timeline_script(
                    &mut doc,
                    &state.store,
                    timeline_md,
                    track,
                    preview,
                    sync_captions,
                    cut_pad_ms,
                    ripple_linked,
                    snap_to_silence,
                )?
            };
            if !preview {
                let saved = save_and_notify(state, doc, expected)?;
                if let Some(obj) = res.as_object_mut() {
                    obj.insert("projectRevision".into(), json!(saved.revision));
                }
            }
            Ok(text_result(res))
        }

        "clean_script" => {
            let track = args["track"].as_str();
            let only = args["only"].as_str();
            let silence = args["silence"].as_str();
            let max_pause_sec = args["maxPauseSeconds"].as_f64();
            // 没指定松紧时按用户的偏好；只删语气词时不动停顿
            let wants_silence = only.is_none_or(|o| o.to_ascii_lowercase().contains("silence"));
            let silence = silence.or_else(|| {
                (wants_silence && max_pause_sec.is_none()).then(|| crate::pacing::load(&state.store).rule)
            });
            let remove_fillers = args["removeFillers"].as_bool();
            let cut_pad_ms = args["cutPadMs"].as_u64().unwrap_or(60).min(200);
            let sync_captions = args["syncCaptions"].as_bool().unwrap_or(true);

            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let mut res = clean_timeline_script(
                &mut doc,
                &state.store,
                track,
                only,
                silence,
                max_pause_sec,
                remove_fillers,
                cut_pad_ms,
                sync_captions,
                args["rippleLinkedTracks"].as_bool().unwrap_or(true),
                args["snapToSilence"].as_bool().unwrap_or(true),
            )?;
            let saved = save_and_notify(state, doc, expected)?;
            if let Some(obj) = res.as_object_mut() {
                obj.insert("projectRevision".into(), json!(saved.revision));
            }
            Ok(text_result(res))
        }

        "diarize_speakers" => {
            let doc = load_target_doc(state)?;
            let asset = speech_asset(state, &doc, args["assetId"].as_str())?;
            let resp = load_transcript_words(&state.store, &asset.id)
                .ok_or_else(|| "该素材尚未转写，请先调用 transcribe_asset_local".to_string())?;
            let segments: Vec<(u64, u64)> = if resp.segments.is_empty() {
                resp.cues.iter().map(|c| (c.start_ms, c.end_ms)).collect()
            } else {
                resp.segments.iter().map(|s| (s.start_ms, s.end_ms)).collect()
            };
            let path = PathBuf::from(asset.original_file_path.as_deref().unwrap_or(asset.src.as_str()));
            let pcm = opencut_media_io::extract_pcm_f32(&path, 16_000, 1).map_err(|e| e.to_string())?;
            let num = args["numSpeakers"].as_u64().map(|n| n.clamp(1, 6) as usize);
            let spans = opencut_inference::diarize::diarize_segments(&pcm, &segments, num);
            crate::highlights::save_speakers(&state.store, &asset.id, &spans)?;
            let texts: Vec<&str> = if resp.segments.is_empty() {
                resp.cues.iter().map(|c| c.text.as_str()).collect()
            } else {
                resp.segments.iter().map(|s| s.text.as_str()).collect()
            };
            let stats: Vec<Value> = opencut_inference::diarize::speaker_stats(&spans)
                .into_iter()
                .map(|(who, n, sec)| {
                    let sample = spans.iter().zip(&texts).find(|(s, _)| s.speaker == who).map(|(_, t)| *t).unwrap_or("");
                    json!({ "speaker": who, "segments": n, "totalSec": (sec * 10.0).round() / 10.0, "sample": sample.chars().take(40).collect::<String>() })
                })
                .collect();
            Ok(text_result(json!({
                "assetId": asset.id,
                "speakerCount": stats.len(),
                "estimated": num.is_none(),
                "speakers": stats,
            })))
        }

        "find_highlights" => {
            let doc = load_target_doc(state)?;
            let asset = speech_asset(state, &doc, args["assetId"].as_str())?;
            let resp = load_transcript_words(&state.store, &asset.id)
                .ok_or_else(|| "该素材尚未转写，请先调用 transcribe_asset_local".to_string())?;
            let sentences: Vec<crate::highlights::Sentence> = if resp.segments.is_empty() {
                resp.cues.iter().map(|c| crate::highlights::Sentence { start_ms: c.start_ms, end_ms: c.end_ms, text: c.text.clone() }).collect()
            } else {
                resp.segments.iter().map(|s| crate::highlights::Sentence { start_ms: s.start_ms, end_ms: s.end_ms, text: s.text.clone() }).collect()
            };
            let path = PathBuf::from(asset.original_file_path.as_deref().unwrap_or(asset.src.as_str()));
            let envelope = path.is_file().then(|| EnergyEnvelope::load(&path)).flatten();
            let speakers = crate::highlights::load_speakers(&state.store, &asset.id);
            let min_sec = args["minSec"].as_f64().unwrap_or(20.0).max(3.0);
            let max_sec = args["maxSec"].as_f64().unwrap_or(60.0).max(min_sec + 1.0);
            let count = args["count"].as_u64().unwrap_or(5).clamp(1, 20) as usize;
            let hs = crate::highlights::find_highlights(&sentences, envelope.as_deref(), speakers.as_deref(), min_sec, max_sec, count);
            Ok(text_result(json!({ "assetId": asset.id, "candidates": hs })))
        }

        "create_highlight_timeline" => {
            let start = args["startSec"].as_f64().ok_or_else(|| "缺少 startSec".to_string())?;
            let end = args["endSec"].as_f64().ok_or_else(|| "缺少 endSec".to_string())?;
            if end <= start + 0.5 {
                return Err("endSec 需大于 startSec 至少 0.5 秒".into());
            }
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let asset = speech_asset(state, &doc, args["assetId"].as_str())?;
            let active = doc
                .timelines
                .iter()
                .find(|t| t.id == doc.active_timeline_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?
                .clone();
            let fps = active.fps.max(1) as f64;
            // 首尾吸附到真实静音（修正 ASR 时间戳偏早）
            let (mut s_ms, mut e_ms) = ((start * 1000.0).max(0.0) as u64, (end * 1000.0) as u64);
            let path = PathBuf::from(asset.original_file_path.as_deref().unwrap_or(asset.src.as_str()));
            if let Some(env) = path.is_file().then(|| EnergyEnvelope::load(&path)).flatten() {
                let bounds = load_transcript_words(&state.store, &asset.id).map(|r| {
                    WordBounds::new(r.segments.iter().flat_map(|seg| seg.words.iter().map(|w| (w.start_ms, w.end_ms))).collect())
                });
                (s_ms, e_ms) = snap_span(&env, bounds.as_ref(), s_ms, e_ms);
            }
            let (src_in, src_frames) = frames_covering(s_ms, e_ms, fps);
            let n = doc.timelines.len() + 1;
            let name = args["name"].as_str().map(str::to_string).unwrap_or_else(|| format!("高光 {n}"));
            let mut tl = opencut_core::Timeline::new_default(format!("tl_{}", uuid::Uuid::new_v4().simple()), name.clone());
            tl.fps = active.fps;
            tl.width = active.width;
            tl.height = active.height;
            tl.caption_style = active.caption_style.clone();
            tl.order = doc.timelines.iter().map(|t| t.order).max().unwrap_or(0) + 1;
            let is_video = matches!(asset.kind, MediaKind::Video);
            tl.items.push(TimelineItem {
                id: format!("clip_{}", uuid::Uuid::new_v4().simple()),
                kind: if is_video { ClipKind::Video } else { ClipKind::Audio },
                track_id: if is_video { "V1".into() } else { "A1".into() },
                start_frame: 0,
                duration_in_frames: src_frames,
                src_in_frame: src_in,
                playback_rate: 1.0,
                source_asset_id: Some(asset.id.clone()),
                text: None,
                transform: ClipTransform::default(),
                filters: ClipFilters::default(),
                volume: 1.0,
                fade_in_frames: 0,
                fade_out_frames: 0,
                disabled: false,
                label: Some(name.clone()),
                link_group: None,
                audio_detached: false,
                preserve_pitch: true,
                reversed_from: None,
                caption_source: None,
            });
            let mut mapping = std::collections::HashMap::new();
            mapping.insert(
                asset.id.clone(),
                vec![CaptionSeg::from_clip(&tl.items[0], fps)],
            );
            let captions = rebuild_synced_captions(&mut tl, &state.store, &mapping);
            let tl_id = tl.id.clone();
            doc.timelines.push(tl);
            doc.active_timeline_id = tl_id.clone();
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({
                "created": true,
                "timelineId": tl_id,
                "name": name,
                "durationSec": ((src_frames as f64 / fps) * 100.0).round() / 100.0,
                "sourceStartSec": (s_ms as f64 / 10.0).round() / 100.0,
                "sourceEndSec": (e_ms as f64 / 10.0).round() / 100.0,
                "captionCount": captions,
                "projectRevision": saved.revision,
            })))
        }

        "reframe_timeline" => {
            use crate::reframe::{canvas_for, cover_scale, decide_mode, follow_keyframes, ReframeMode};
            let aspect = args["aspect"].as_str().unwrap_or("9:16");
            let (cw, ch) = canvas_for(aspect).ok_or_else(|| format!("不支持的画幅 {aspect}，可选 9:16 / 3:4 / 4:5 / 1:1 / 16:9"))?;
            let forced = args["mode"].as_str().unwrap_or("auto");
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let active = doc
                .timelines
                .iter()
                .find(|t| t.id == doc.active_timeline_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?
                .clone();
            let main_track = resolve_speech_track(&doc, &active, &state.store, None).ok().unwrap_or_else(|| "V1".into());
            let fps = active.fps.max(1) as f64;
            let canvas_aspect = cw as f32 / ch as f32;

            let mut tl = active.clone();
            tl.id = format!("tl_{}", uuid::Uuid::new_v4().simple());
            tl.name = args["name"].as_str().map(str::to_string).unwrap_or_else(|| format!("{} · {aspect}", active.name));
            tl.width = cw;
            tl.height = ch;
            tl.order = doc.timelines.iter().map(|t| t.order).max().unwrap_or(0) + 1;
            // 新时间轴的片段换新 ID（转场引用同步更新）
            let mut id_map = std::collections::HashMap::new();
            for item in tl.items.iter_mut() {
                let new_id = format!("clip_{}", uuid::Uuid::new_v4().simple());
                id_map.insert(item.id.clone(), new_id.clone());
                item.id = new_id;
            }
            for t in tl.transitions.iter_mut() {
                t.id = format!("tr_{}", uuid::Uuid::new_v4().simple());
                if let Some(n) = id_map.get(&t.outgoing_item_id) {
                    t.outgoing_item_id = n.clone();
                }
                if let Some(n) = id_map.get(&t.incoming_item_id) {
                    t.incoming_item_id = n.clone();
                }
            }
            tl.selected_id = None;
            tl.selected_ids.clear();

            let mut report: Vec<Value> = Vec::new();
            let mut tracks_cache: std::collections::HashMap<String, (Vec<opencut_media_io::FaceSample>, ReframeMode, f32)> = Default::default();
            let (mut followed, mut fitted) = (0usize, 0usize);
            for item in tl.items.iter_mut() {
                if item.track_id != main_track || item.kind != ClipKind::Video || item.disabled {
                    continue;
                }
                let Some(asset) = item.source_asset_id.as_ref().and_then(|aid| doc.assets.iter().find(|a| &a.id == aid)) else {
                    continue;
                };
                let source_aspect = match (asset.width, asset.height) {
                    (Some(w), Some(h)) if h > 0 => w as f32 / h as f32,
                    _ => 16.0 / 9.0,
                };
                if !tracks_cache.contains_key(&asset.id) {
                    // 素材本来就是目标画幅（竖拍素材放错了横屏画布）：换画布即可填满，不用分析人脸
                    let same_shape = (source_aspect / canvas_aspect - 1.0).abs() < 0.02;
                    let track = if same_shape { Vec::new() } else { asset_face_track(state, asset).unwrap_or_default() };
                    let (auto_mode, median_w, coverage) = decide_mode(&track);
                    let mode = match forced {
                        "follow" => ReframeMode::Follow,
                        "fit" => ReframeMode::Fit,
                        _ => auto_mode,
                    };
                    report.push(json!({
                        "asset": asset.name,
                        "mode": if mode == ReframeMode::Follow { "follow" } else { "fit" },
                        "faceCoverage": (coverage * 100.0).round() / 100.0,
                        "medianFaceWidth": (median_w * 1000.0).round() / 1000.0,
                        "reason": if forced != "auto" { "按指定模式".to_string() }
                            else if same_shape { "素材与目标画幅一致：直接填满".to_string() }
                            else if mode == ReframeMode::Follow { "人脸清晰且大部分时间在画面中：裁切跟随人脸".to_string() }
                            else { "人脸太小或常不在画面中（如录屏 + 摄像头小窗）：完整保留原画面".to_string() },
                    }));
                    tracks_cache.insert(asset.id.clone(), (track, mode, source_aspect));
                }
                let (track, mode, source_aspect) = &tracks_cache[&asset.id];
                // 原有的推近倍数叠加在填满倍数之上
                let punch = item.transform.scale_x.max(0.01);
                item.transform.keyframes.retain(|k| !matches!(k.prop.as_str(), "x" | "y" | "scale"));
                match mode {
                    ReframeMode::Follow => {
                        let s = cover_scale(*source_aspect, canvas_aspect) * punch;
                        let (x, keys) = follow_keyframes(track, item.src_in_frame, item.duration_in_frames, item.playback_rate, fps, s);
                        item.transform.scale_x = s;
                        item.transform.scale_y = s;
                        item.transform.x = x;
                        item.transform.y = 0.0;
                        item.transform.keyframes.extend(keys);
                        followed += 1;
                    }
                    ReframeMode::Fit => {
                        item.transform.scale_x = punch;
                        item.transform.scale_y = punch;
                        item.transform.x = 0.0;
                        item.transform.y = 0.0;
                        fitted += 1;
                    }
                }
            }
            tl.caption_style.follow_orientation(active.height > active.width, ch > cw);
            let caption_changed = aspect == "9:16" && tl.caption_style.preset == "boxed";
            if caption_changed {
                tl.caption_style = opencut_core::caption_preset_for("big-center", true).unwrap_or_default();
            }
            let in_place = args["inPlace"].as_bool().unwrap_or(false);
            if in_place {
                // 原地转换：沿用原时间轴 ID 与名称
                tl.id = active.id.clone();
                tl.name = args["name"].as_str().map(str::to_string).unwrap_or_else(|| active.name.clone());
                tl.order = active.order;
            }
            let tl_id = tl.id.clone();
            let name = tl.name.clone();
            if in_place {
                if let Some(slot) = doc.timelines.iter_mut().find(|t| t.id == tl_id) {
                    *slot = tl;
                }
            } else {
                doc.timelines.push(tl);
            }
            doc.active_timeline_id = tl_id.clone();
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({
                "created": !in_place,
                "converted": in_place,
                "timelineId": tl_id,
                "name": name,
                "canvas": format!("{cw}x{ch}"),
                "followedClips": followed,
                "fittedClips": fitted,
                "assets": report,
                "captionStyleChanged": caption_changed,
                "projectRevision": saved.revision,
            })))
        }

        "begin_edit_session" => {
            let id = state.target_project_id()?;
            let mode = args["mode"].as_str().unwrap_or("manual");
            let session = crate::edit_session::begin(&state.store, &id, mode, &state.caller.owner())?;
            Ok(text_result(json!({
                "active": true,
                "mode": session.mode,
                "baseRevision": session.base_revision,
                "note": "之后的修改只写入草稿；自查完成后 manual 模式请告诉用户在 OpenCut 中确认，auto 模式可调用 commit_edit_session",
            })))
        }

        "review_edit_session" => {
            let id = state.target_project_id()?;
            crate::edit_session::own(&id, &state.caller.owner())?;
            let view = crate::edit_session::view(&state.store, &id).ok_or_else(|| "当前没有草稿会话".to_string())?;
            Ok(text_result(json!({ "mode": view["mode"], "toolCalls": view["toolCalls"], "summary": view["summary"] })))
        }

        "commit_edit_session" => {
            let id = state.target_project_id()?;
            let saved = crate::edit_session::commit_own(&state.store, &id, &state.caller.owner())?;
            let _ = state.change_tx.send(saved.id.clone());
            Ok(text_result(json!({ "committed": true, "projectRevision": saved.revision })))
        }

        "undo_edit" => Ok(text_result(undo_edits(state, args["steps"].as_u64().unwrap_or(1).clamp(1, UNDO_STEPS as u64) as usize)?)),

        "discard_edit_session" => {
            let id = state.target_project_id()?;
            crate::edit_session::own(&id, &state.caller.owner())?;
            let discarded = crate::edit_session::discard(&id);
            let _ = state.change_tx.send(format!("draft:{id}"));
            Ok(text_result(json!({ "discarded": discarded })))
        }

        "set_caption_style" => {
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let active_id = doc.active_timeline_id.clone();
            let tl = doc
                .timelines
                .iter_mut()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            let mut style = match args["preset"].as_str() {
                Some(p) => opencut_core::caption_preset_for(p, tl.height > tl.width).ok_or_else(|| {
                    format!("不支持的字幕预设 {p}，可选: {}", opencut_core::CAPTION_PRESETS.join(" / "))
                })?,
                None => tl.caption_style.clone(),
            };
            if let Some(v) = args["fontScale"].as_f64() {
                style.font_scale = (v as f32).clamp(0.02, 0.2);
            }
            if let Some(v) = args["positionY"].as_f64() {
                style.position_y = (v as f32).clamp(0.0, 1.0);
            }
            if let Some(v) = args["strokeWidth"].as_f64() {
                style.stroke_width = (v as f32).clamp(0.0, 0.3);
            }
            for (key, slot) in [("color", &mut style.color), ("strokeColor", &mut style.stroke_color)] {
                if let Some(v) = args[key].as_str() {
                    if opencut_core::parse_hex_color(v).is_none() {
                        return Err(format!("{key} 颜色格式应为 #RRGGBB 或 #RRGGBBAA: {v}"));
                    }
                    *slot = v.to_string();
                }
            }
            if let Some(v) = args.get("background") {
                style.background = match v.as_str() {
                    Some(c) if opencut_core::parse_hex_color(c).is_some() => Some(c.to_string()),
                    Some(c) => return Err(format!("background 颜色格式错误: {c}")),
                    None => None,
                };
            }
            if let Some(v) = args["bold"].as_bool() {
                style.bold = v;
            }
            tl.caption_style = style.clone();
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({ "changed": true, "captionStyle": style, "projectRevision": saved.revision })))
        }

        "auto_place_captions" => {
            let samples = args["samples"].as_u64().unwrap_or(24).clamp(4, 80) as usize;
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let active_id = doc.active_timeline_id.clone();
            let tl = doc
                .timelines
                .iter()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?
                .clone();
            let mut captions: Vec<&TimelineItem> = tl
                .items
                .iter()
                .filter(|i| i.track_id == "C1" && i.kind == ClipKind::Text && !i.disabled)
                .collect();
            if captions.is_empty() {
                return Err("时间轴上没有 C1 字幕".into());
            }
            captions.sort_by_key(|c| c.start_frame);
            let step = (captions.len() as f64 / samples as f64).max(1.0);
            let picked: Vec<&TimelineItem> = (0..samples.min(captions.len()))
                .map(|k| captions[((k as f64 * step) as usize).min(captions.len() - 1)])
                .collect();

            // 渲染去掉字幕后的最终画面（小尺寸即可）并检测人脸
            let aspect = tl.height.max(1) as f64 / tl.width.max(1) as f64;
            let (rw, rh) = (640_u32, ((640.0 * aspect / 2.0).round() as u32 * 2).max(2));
            let mut no_caps = doc.clone();
            if let Some(t) = no_caps.timelines.iter_mut().find(|t| t.id == active_id) {
                t.items.retain(|i| i.track_id != "C1");
            }
            let frames: Vec<opencut_media_io::RgbaFrame> = {
                let mut guard = state.compositor.lock().map_err(|_| "GPU 合成器锁异常".to_string())?;
                if guard.is_none() {
                    *guard = Some(GpuCompositor::new().map_err(|e| e.to_string())?);
                }
                let comp = guard.as_mut().expect("compositor initialized");
                picked
                    .iter()
                    .map(|c| comp.render_timeline_frame(&no_caps, c.start_frame + c.duration_in_frames / 2, rw, rh).map(|r| r.frame))
                    .collect::<Result<_, _>>()
                    .map_err(|e| e.to_string())?
            };
            let faces = opencut_media_io::detect_faces_in_frames(&frames).map_err(|e| e.to_string())?;
            let frames_with_faces = faces.iter().filter(|f| !f.is_empty()).count();

            let style = tl.caption_style.clone();
            // 字幕框估算：宽度按字数（中文约 1 个字号宽、ASCII 约 0.55），高度按行数
            let band = |text: &str, y: f32| -> (f32, f32, f32, f32) {
                let units: f32 = text.chars().map(|c| if c.is_ascii() { 0.55 } else { 1.0 }).sum();
                let est_w = (units * style.font_scale * (1.0 / aspect as f32) * 1.05 + 0.04).min(style.max_width);
                let lines = (units * style.font_scale * (1.0 / aspect as f32) / style.max_width).ceil().clamp(1.0, 2.0);
                let half_h = (lines * style.font_scale * 1.32 + if style.background.is_some() { style.font_scale * 0.56 } else { 0.0 }
                    + style.stroke_width * style.font_scale * 2.0)
                    / 2.0;
                (0.5 - est_w / 2.0, y - half_h, 0.5 + est_w / 2.0, y + half_h)
            };
            let conflicts = |y: f32| -> usize {
                picked
                    .iter()
                    .zip(&faces)
                    .filter(|(c, fs)| {
                        let (x0, y0, x1, y1) = band(c.text.as_deref().unwrap_or(""), y);
                        fs.iter().any(|f| {
                            let m = 0.02;
                            f.x - m < x1 && f.x + f.w + m > x0 && f.y - m < y1 && f.y + f.h + m > y0
                        })
                    })
                    .count()
            };
            let before = conflicts(style.position_y);
            let mut candidates = vec![style.position_y, 0.86, 0.8, 0.74, 0.68, 0.62, 0.16, 0.1];
            candidates.dedup();
            let tolerance = (picked.len() as f64 * 0.1).floor() as usize;
            let chosen = candidates
                .iter()
                .copied()
                .find(|&y| conflicts(y) <= tolerance)
                .unwrap_or_else(|| {
                    candidates
                        .iter()
                        .copied()
                        .min_by_key(|&y| conflicts(y))
                        .unwrap_or(style.position_y)
                });
            let after = conflicts(chosen);
            let changed = (chosen - style.position_y).abs() > 1e-4;
            let mut revision = doc.revision;
            if changed {
                if let Some(t) = doc.timelines.iter_mut().find(|t| t.id == active_id) {
                    t.caption_style.position_y = chosen;
                }
                revision = save_and_notify(state, doc, expected)?.revision;
            }
            Ok(text_result(json!({
                "changed": changed,
                "sampledCaptions": picked.len(),
                "framesWithFaces": frames_with_faces,
                "previousPositionY": style.position_y,
                "positionY": chosen,
                "conflictsBefore": before,
                "conflictsAfter": after,
                "projectRevision": revision,
            })))
        }

        "normalize_loudness" => {
            let speech_lufs = args["speechLufs"].as_f64().unwrap_or(-16.0).clamp(-40.0, -5.0);
            let music_lufs = args["musicLufs"].as_f64().unwrap_or(-28.0).clamp(-50.0, -5.0);
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let active_id = doc.active_timeline_id.clone();
            let used_assets: std::collections::BTreeSet<String> = doc
                .timelines
                .iter()
                .find(|t| t.id == active_id)
                .map(|tl| {
                    tl.items
                        .iter()
                        .filter(|i| matches!(i.kind, ClipKind::Video | ClipKind::Audio))
                        .filter_map(|i| i.source_asset_id.clone())
                        .collect()
                })
                .unwrap_or_default();
            let mut measured: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
            let mut report: Vec<Value> = Vec::new();
            for aid in &used_assets {
                let Some(asset) = doc.assets.iter().find(|a| &a.id == aid) else { continue };
                match asset_loudness(state, asset) {
                    Some(l) => {
                        measured.insert(aid.clone(), l);
                        report.push(json!({ "asset": asset.name, "integratedLufs": (l * 10.0).round() / 10.0 }));
                    }
                    None => report.push(json!({ "asset": asset.name, "skipped": "无音轨或无法测量" })),
                }
            }
            let tl = doc
                .timelines
                .iter_mut()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            let mut adjusted = 0_usize;
            for item in tl.items.iter_mut() {
                if !matches!(item.kind, ClipKind::Video | ClipKind::Audio) {
                    continue;
                }
                let Some(l) = item.source_asset_id.as_ref().and_then(|a| measured.get(a)) else { continue };
                let music = tl.tracks.get(&item.track_id).is_some_and(|t| t.ducking);
                let target = if music { music_lufs } else { speech_lufs };
                item.volume = 10f64.powf((target - l) / 20.0).clamp(0.05, 4.0) as f32;
                adjusted += 1;
            }
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({
                "changed": adjusted > 0,
                "adjustedClipCount": adjusted,
                "speechLufs": speech_lufs,
                "musicLufs": music_lufs,
                "assets": report,
                "projectRevision": saved.revision,
            })))
        }

        "set_track_ducking" => {
            let track_id = args["trackId"].as_str().ok_or_else(|| "缺少 trackId".to_string())?;
            let enabled = args["enabled"].as_bool().unwrap_or(true);
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let active_id = doc.active_timeline_id.clone();
            let tl = doc
                .timelines
                .iter_mut()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            let track = tl.tracks.get_mut(track_id).ok_or_else(|| format!("未找到轨道: {track_id}"))?;
            if !matches!(track.kind, opencut_core::TrackKind::Audio) {
                return Err("自动闪避只能用于音频轨".into());
            }
            track.ducking = enabled;
            if let Some(db) = args["duckingDb"].as_f64() {
                track.ducking_db = (db as f32).clamp(-40.0, 0.0);
            }
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({ "changed": true, "trackId": track_id, "ducking": enabled, "projectRevision": saved.revision })))
        }

        "add_background_music" => {
            let asset_id = args["assetId"].as_str().ok_or_else(|| "缺少 assetId".to_string())?;
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let asset = doc
                .assets
                .iter()
                .find(|a| a.id == asset_id)
                .cloned()
                .ok_or_else(|| format!("未找到素材: {asset_id}"))?;
            if !matches!(asset.kind, MediaKind::Audio | MediaKind::Video) {
                return Err("背景音乐素材需为音频（或带音轨的视频）".into());
            }
            let asset_sec = asset.duration_sec.filter(|d| *d > 0.1).ok_or_else(|| "素材时长未知，无法铺设".to_string())?;
            let music_volume = asset_loudness(state, &asset)
                .map(|l| 10f64.powf((-28.0 - l) / 20.0).clamp(0.05, 4.0) as f32)
                .unwrap_or(0.35);
            let active_id = doc.active_timeline_id.clone();
            let tl = doc
                .timelines
                .iter_mut()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            let fps = tl.fps.max(1) as f64;
            let content_end = tl
                .items
                .iter()
                .filter(|i| !i.disabled && matches!(i.kind, ClipKind::Video | ClipKind::Audio | ClipKind::Image))
                .map(|i| i.start_frame + i.duration_in_frames)
                .max()
                .unwrap_or(0);
            let start = (args["startSec"].as_f64().unwrap_or(0.0).max(0.0) * fps).round() as i64;
            let end = args["endSec"].as_f64().map(|s| (s * fps).round() as i64).unwrap_or(content_end);
            if end <= start + 1 {
                return Err("铺设区间为空：时间轴上还没有内容，或 endSec 不大于 startSec".into());
            }
            // 选轨：指定轨 → 区间内空闲的音频轨 → 新建
            let free = |tl: &opencut_core::Timeline, tid: &str| {
                !tl.items.iter().any(|i| i.track_id == tid && !i.disabled && i.start_frame < end && i.start_frame + i.duration_in_frames > start)
            };
            let track_id = if let Some(t) = args["trackId"].as_str() {
                if !tl.tracks.get(t).is_some_and(|f| matches!(f.kind, opencut_core::TrackKind::Audio)) {
                    return Err(format!("{t} 不是音频轨"));
                }
                t.to_string()
            } else if let Some(t) = tl
                .track_order
                .iter()
                .find(|t| tl.tracks.get(*t).is_some_and(|f| matches!(f.kind, opencut_core::TrackKind::Audio)) && free(tl, t))
                .cloned()
            {
                t
            } else {
                let mut n = 1;
                while tl.tracks.contains_key(&format!("A{n}")) {
                    n += 1;
                }
                let id = format!("A{n}");
                tl.tracks.insert(id.clone(), opencut_core::TrackFlags::new(opencut_core::TrackKind::Audio));
                tl.track_order.push(id.clone());
                id
            };
            let loop_frames = ((asset_sec * fps).floor() as i64).max(1);
            let fade_in = (args["fadeInSec"].as_f64().unwrap_or(1.0).max(0.0) * fps).round() as i64;
            let fade_out = (args["fadeOutSec"].as_f64().unwrap_or(2.0).max(0.0) * fps).round() as i64;
            let mut cursor = start;
            let mut pieces: Vec<TimelineItem> = Vec::new();
            while cursor < end {
                let dur = loop_frames.min(end - cursor);
                pieces.push(TimelineItem {
                    id: format!("clip_{}", uuid::Uuid::new_v4().simple()),
                    kind: ClipKind::Audio,
                    track_id: track_id.clone(),
                    start_frame: cursor,
                    duration_in_frames: dur,
                    src_in_frame: 0,
                    playback_rate: 1.0,
                    source_asset_id: Some(asset.id.clone()),
                    text: None,
                    transform: ClipTransform::default(),
                    filters: ClipFilters::default(),
                    volume: music_volume,
                    fade_in_frames: 0,
                    fade_out_frames: 0,
                    disabled: false,
                    label: Some(format!("背景音乐 · {}", asset.name)),
                    link_group: None,
                    audio_detached: false,
                    preserve_pitch: true,
                    reversed_from: None,
                    caption_source: None,
                });
                cursor += dur;
            }
            if let Some(first) = pieces.first_mut() {
                first.fade_in_frames = fade_in.min(first.duration_in_frames);
            }
            if let Some(last) = pieces.last_mut() {
                last.fade_out_frames = fade_out.min(last.duration_in_frames);
            }
            let piece_count = pieces.len();
            tl.items.extend(pieces);
            if let Some(flags) = tl.tracks.get_mut(&track_id) {
                flags.ducking = true;
                flags.ducking_db = args["duckingDb"].as_f64().map(|d| (d as f32).clamp(-40.0, 0.0)).unwrap_or(-12.0);
            }
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({
                "changed": true,
                "trackId": track_id,
                "pieceCount": piece_count,
                "loops": piece_count > 1,
                "durationSec": (((end - start) as f64 / fps) * 100.0).round() / 100.0,
                "volume": music_volume,
                "ducking": true,
                "projectRevision": saved.revision,
            })))
        }

        "apply_zoom" => {
            let preset = args["preset"].as_str().unwrap_or("punch-in").trim().to_string();
            if !opencut_core::ZOOM_PRESETS.contains(&preset.as_str()) {
                return Err(format!("不支持的缩放预设 {preset}，可选: {}", opencut_core::ZOOM_PRESETS.join(" / ")));
            }
            let amount = args["amount"].as_f64().map(|v| v as f32).unwrap_or(match preset.as_str() {
                "slow-zoom-in" | "slow-zoom-out" => 0.08,
                "push-in-fast" => 0.15,
                _ => 0.12,
            });
            let anchor = (
                args["anchorX"].as_f64().unwrap_or(0.5).clamp(0.0, 1.0) as f32,
                args["anchorY"].as_f64().unwrap_or(0.42).clamp(0.0, 1.0) as f32,
            );
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let active_id = doc.active_timeline_id.clone();

            // 目标片段及其要套的预设
            let mut plan: Vec<(String, String)> = Vec::new();
            if args["jumpCuts"].as_bool().unwrap_or(false) {
                let track_id = {
                    let tl_ref = doc
                        .timelines
                        .iter()
                        .find(|t| t.id == active_id)
                        .ok_or_else(|| "未找到活跃时间轴".to_string())?;
                    resolve_speech_track(&doc, tl_ref, &state.store, args["track"].as_str())?
                };
                let tl_ref = doc.timelines.iter().find(|t| t.id == active_id).expect("active timeline");
                let mut clips: Vec<&TimelineItem> = tl_ref
                    .items
                    .iter()
                    .filter(|i| i.track_id == track_id && !i.disabled && matches!(i.kind, ClipKind::Video | ClipKind::Image))
                    .collect();
                clips.sort_by_key(|c| c.start_frame);
                let mut zoomed = false;
                let mut prev: Option<&TimelineItem> = None;
                for c in clips {
                    if let Some(p) = prev {
                        let p_out = p.src_in_frame as f64 + opencut_core::clip_ops::src_length(p);
                        let continuous = p.source_asset_id == c.source_asset_id
                            && p.start_frame + p.duration_in_frames == c.start_frame
                            && (p_out - c.src_in_frame as f64).abs() < 1.0;
                        if !continuous {
                            zoomed = !zoomed;
                        }
                    }
                    plan.push((c.id.clone(), if zoomed { preset.clone() } else { "reset".to_string() }));
                    prev = Some(c);
                }
            } else if let Some(ids) = args["itemIds"].as_array() {
                plan = ids.iter().filter_map(|v| v.as_str()).map(|id| (id.to_string(), preset.clone())).collect();
            }
            if plan.is_empty() {
                return Err("请提供 itemIds，或设置 jumpCuts=true".into());
            }

            let tl = doc
                .timelines
                .iter_mut()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            let mut applied = 0_usize;
            let mut missing: Vec<String> = Vec::new();
            for (id, p) in &plan {
                let Some(item) = tl.items.iter_mut().find(|i| &i.id == id) else {
                    missing.push(id.clone());
                    continue;
                };
                item.transform = opencut_core::apply_zoom_preset(&item.transform, p, item.duration_in_frames, amount, anchor)?;
                if p != "reset" {
                    applied += 1;
                }
            }
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({
                "changed": true,
                "preset": preset,
                "zoomedClipCount": applied,
                "resetClipCount": plan.len() - applied - missing.len(),
                "missingItemIds": missing,
                "projectRevision": saved.revision,
            })))
        }

        "detach_audio" | "reattach_audio" | "jl_cut" => {
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let active_id = doc.active_timeline_id.clone();
            let asset_frames: std::collections::HashMap<String, f64> = doc
                .assets
                .iter()
                .filter_map(|a| a.duration_sec.map(|d| (a.id.clone(), d)))
                .collect();
            let main_track = {
                let tl = doc
                    .timelines
                    .iter()
                    .find(|t| t.id == active_id)
                    .ok_or_else(|| "未找到活跃时间轴".to_string())?;
                crate::script_editor::resolve_speech_track(&doc, tl, &state.store, None).ok()
            };
            let tl = doc
                .timelines
                .iter_mut()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            let fps = tl.fps.max(1) as f64;
            let ids: Vec<String> = args["itemIds"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let result = match name {
                "detach_audio" => {
                    let ids = if ids.is_empty() {
                        let track = main_track.clone().unwrap_or_else(|| "V1".into());
                        tl.items
                            .iter()
                            .filter(|i| i.track_id == track && i.kind == ClipKind::Video)
                            .map(|i| i.id.clone())
                            .collect()
                    } else {
                        ids
                    };
                    let created = tl.detach_audio(&ids);
                    if created.is_empty() {
                        return Err("没有可分离原声的视频片段（可能已分离、轨道已锁定或不是视频）".into());
                    }
                    json!({ "detached": created.len(), "audioItemIds": created })
                }
                "reattach_audio" => {
                    if ids.is_empty() {
                        return Err("reattach_audio 需要 itemIds".into());
                    }
                    json!({ "reattached": tl.reattach_audio(&ids) })
                }
                _ => {
                    let mode = args["mode"].as_str().unwrap_or("").trim().to_ascii_uppercase();
                    if mode != "J" && mode != "L" {
                        return Err("mode 只能是 J 或 L".into());
                    }
                    let right_id = if let Some(id) = args["itemId"].as_str().filter(|s| !s.trim().is_empty()) {
                        id.to_string()
                    } else {
                        let at = args["atSec"].as_f64().ok_or_else(|| "jl_cut 需要 itemId 或 atSec".to_string())?;
                        let track = main_track.clone().unwrap_or_else(|| "V1".into());
                        let target = (at * fps).round() as i64;
                        let starts: Vec<(i64, String)> = tl
                            .items
                            .iter()
                            .filter(|r| r.track_id == track && r.kind == ClipKind::Video)
                            .filter(|r| {
                                tl.items.iter().any(|l| {
                                    l.track_id == r.track_id && l.kind == ClipKind::Video && l.start_frame + l.duration_in_frames == r.start_frame
                                })
                            })
                            .map(|r| (r.start_frame, r.id.clone()))
                            .collect();
                        starts
                            .into_iter()
                            .min_by_key(|(f, _)| (f - target).abs())
                            .map(|(_, id)| id)
                            .ok_or_else(|| "主轨上没有相邻的两段视频（没有切点）".to_string())?
                    };
                    let frames = (args["seconds"].as_f64().unwrap_or(0.5).clamp(0.04, 5.0) * fps).round() as i64;
                    let left_src = tl
                        .items
                        .iter()
                        .find(|r| r.id == right_id)
                        .and_then(|r| {
                            tl.items.iter().find(|l| {
                                l.track_id == r.track_id && l.kind == ClipKind::Video && l.start_frame + l.duration_in_frames == r.start_frame
                            })
                        })
                        .and_then(|l| l.source_asset_id.as_ref())
                        .and_then(|a| asset_frames.get(a))
                        .map(|d| d * fps);
                    let shift = tl.jl_cut(&right_id, mode == "J", frames, left_src)?;
                    json!({
                        "mode": mode,
                        "rightItemId": right_id,
                        "shiftedFrames": shift,
                        "shiftedSec": (shift.abs() as f64 / fps * 100.0).round() / 100.0,
                    })
                }
            };
            let saved = save_and_notify(state, doc, expected)?;
            let mut result = result;
            result["projectRevision"] = json!(saved.revision);
            Ok(text_result(result))
        }
        "set_transition" => {
            let outgoing_id = args["outgoingItemId"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| "set_transition 需要 outgoingItemId".to_string())?;
            let kind = args["type"].as_str().unwrap_or("crossfade").trim().to_ascii_lowercase();
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let active_id = doc.active_timeline_id.clone();
            let tl = doc
                .timelines
                .iter_mut()
                .find(|t| t.id == active_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            let outgoing = tl
                .items
                .iter()
                .find(|i| i.id == outgoing_id)
                .cloned()
                .ok_or_else(|| format!("未找到片段: {outgoing_id}"))?;
            tl.transitions.retain(|t| t.outgoing_item_id != outgoing.id);
            let result = if kind == "none" || kind.is_empty() {
                json!({ "changed": true, "removed": true })
            } else {
                if !opencut_core::TRANSITION_TYPES.contains(&kind.as_str()) {
                    return Err(format!(
                        "不支持的转场类型 {kind}，可选: {}",
                        opencut_core::TRANSITION_TYPES.join(" / ")
                    ));
                }
                let cut = outgoing.start_frame + outgoing.duration_in_frames;
                let incoming = tl
                    .items
                    .iter()
                    .find(|i| i.id != outgoing.id && i.track_id == outgoing.track_id && !i.disabled && i.start_frame == cut)
                    .cloned()
                    .ok_or_else(|| "该片段与同轨下一片段并不首尾相接，无法添加转场".to_string())?;
                let fps = tl.fps.max(1) as f64;
                let duration = ((args["durationSec"].as_f64().unwrap_or(0.5).clamp(0.05, 5.0)) * fps).round() as i64;
                tl.transitions.push(TransitionItem {
                    id: format!("tr_{}", uuid::Uuid::new_v4().simple()),
                    r#type: kind.clone(),
                    duration_in_frames: duration.max(1),
                    outgoing_item_id: outgoing.id.clone(),
                    incoming_item_id: incoming.id.clone(),
                    track_id: outgoing.track_id.clone(),
                    enabled: true,
                });
                let applied = tl
                    .resolved_transitions()
                    .iter()
                    .find(|t| t.outgoing.id == outgoing.id)
                    .map(|t| t.end_frame - t.start_frame)
                    .unwrap_or(duration);
                json!({
                    "changed": true,
                    "type": kind,
                    "incomingItemId": incoming.id,
                    "cutSec": ((cut as f64 / fps) * 100.0).round() / 100.0,
                    "appliedDurationSec": ((applied as f64 / fps) * 100.0).round() / 100.0,
                })
            };
            let saved = save_and_notify(state, doc, expected)?;
            let mut result = result;
            if let Some(obj) = result.as_object_mut() {
                obj.insert("projectRevision".into(), json!(saved.revision));
            }
            Ok(text_result(result))
        }

        "refine_cuts" => {
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let mut res = refine_timeline_cuts(
                &mut doc,
                &state.store,
                args["track"].as_str(),
                args["syncCaptions"].as_bool().unwrap_or(true),
                args["rippleLinkedTracks"].as_bool().unwrap_or(true),
            )?;
            let saved = save_and_notify(state, doc, expected)?;
            if let Some(obj) = res.as_object_mut() {
                obj.insert("projectRevision".into(), json!(saved.revision));
            }
            Ok(text_result(res))
        }

        "fix_repeats" => {
            let mut doc = load_target_doc(state)?;
            let track = args["track"].as_str();
            let ids: Vec<String> =
                args["ids"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect();
            if ids.is_empty() {
                return Ok(text_result(list_repeats(&doc, &state.store, track)?));
            }
            let expected = doc.revision;
            let listener = local_listener();
            let listen = listener.as_ref().map(|l| l as &(dyn Fn(&[f32]) -> Option<String> + Sync));
            let mut res = remove_repeats(&mut doc, &state.store, track, &ids, listen)?;
            if res["removedCount"] != 0 {
                res["projectRevision"] = json!(save_and_notify(state, doc, expected)?.revision);
            }
            Ok(text_result(res))
        }

        "find_transcript" => {
            let query = args["query"]
                .as_str()
                .ok_or_else(|| "find_transcript 需要 query 参数".to_string())?;
            let track = args["track"].as_str();
            let limit = args["limit"].as_u64().unwrap_or(10).clamp(1, 50) as usize;
            let doc = load_target_doc(state)?;
            let tl = doc
                .timelines
                .iter()
                .find(|t| t.id == doc.active_timeline_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            let res = find_in_transcript(&doc, tl, &state.store, query, track, limit)?;
            Ok(text_result(res))
        }

        "read_captions" => {
            let doc = load_target_doc(state)?;
            let tl = doc
                .timelines
                .iter()
                .find(|t| t.id == doc.active_timeline_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            Ok(text_result(read_captions_summary(tl, args)))
        }

        "edit_captions" => {
            let action = args["action"]
                .as_str()
                .ok_or_else(|| "edit_captions 需要 action 参数".to_string())?;
            let track = args["track"].as_str();
            let updates = args["updates"].as_array().map(|v| v.as_slice());

            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let asset = args["assetId"].as_str().filter(|a| !a.trim().is_empty());
            let mut res = match asset {
                Some(aid) if action == "sync_from_transcript" => {
                    let r = sync_captions(&mut doc, &state.store, Some(aid), None)?;
                    json!({ "action": action, "assetId": aid, "clipCount": r.clips, "syncedCaptionCount": r.written, "keptManualCaptionCount": r.kept })
                }
                _ => edit_captions_on_timeline(&mut doc, &state.store, action, updates, track)?,
            };
            let saved = save_and_notify(state, doc, expected)?;
            if let Some(obj) = res.as_object_mut() {
                obj.insert("projectRevision".into(), json!(saved.revision));
            }
            Ok(text_result(res))
        }

        "validate_timeline" => {
            let doc = load_target_doc(state)?;
            let tl = doc
                .timelines
                .iter()
                .find(|t| t.id == doc.active_timeline_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;
            let mut result = validate_active_timeline(&doc, tl, &state.store);
            // 混音爆音扫描（解码实际用到的音频；超过 30 分钟的时间轴默认跳过，可用 checkAudio=true 强制）
            let fps = tl.fps.max(1) as f64;
            let long = result["totalDurationSec"].as_f64().unwrap_or(0.0) > 1800.0;
            if args["checkAudio"].as_bool().unwrap_or(!long) {
                if let Ok(scan) = opencut_export::scan_mix_peaks(&doc) {
                    result["audioPeakDb"] = json!((scan.peak_db as f64 * 10.0).round() / 10.0);
                    let mut added = 0;
                    // 导出和预览都有限幅器，略微超过 0 dBFS 听不出来；超出很多才会被压得发扁
                    const AUDIBLE_LIMIT_DB: f32 = 3.0;
                    for (from, to, db) in scan.clipping_spans.iter().filter(|s| s.2 as f32 >= AUDIBLE_LIMIT_DB).take(8) {
                        added += 1;
                        if let Some(list) = result["issues"].as_array_mut() {
                            list.push(json!({
                                "severity": "warn",
                                "code": "AUDIO_CLIPPING",
                                "frame": from,
                                "sec": (*from as f64 / fps * 100.0).round() / 100.0,
                                "finding": format!(
                                    "{:.1}s–{:.1}s 混音峰值 +{:.1} dB，超出太多，会被限幅器压得发扁失真（多轨叠加或音量过大）；降低该处音量、给背景音乐开闪避，或 normalize_loudness",
                                    *from as f64 / fps, *to as f64 / fps, db
                                ),
                            }));
                        }
                    }
                    if added > 0 {
                        result["warnCount"] = json!(result["warnCount"].as_u64().unwrap_or(0) + added);
                    }
                }
            }
            Ok(text_result(result))
        }

        "fix_timeline_issues" => {
            let picked: Vec<String> = args["codes"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let codes: Vec<&str> = if picked.is_empty() {
                crate::inspect::FIXABLE_CODES.to_vec()
            } else {
                crate::inspect::FIXABLE_CODES.iter().copied().filter(|c| picked.iter().any(|p| p == c)).collect()
            };
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let fixes = crate::inspect::auto_fix(active_timeline_mut(&mut doc)?, &codes);
            let saved = if fixes.is_empty() { doc } else { save_and_notify(state, doc, expected)? };
            let tl = saved.timelines.iter().find(|t| t.id == saved.active_timeline_id).ok_or("未找到活跃时间轴")?;
            let after = validate_active_timeline(&saved, tl, &state.store);
            Ok(text_result(json!({
                "fixed": fixes,
                "remaining": {
                    "blockerCount": after["blockerCount"],
                    "warnCount": after["warnCount"],
                    "issues": after["issues"],
                },
                "projectRevision": saved.revision,
            })))
        }

        "view_timeline_frames" => {
            let width = args["width"].as_u64().unwrap_or(640).clamp(160, 1280) as u32;
            let height = args["height"].as_u64().unwrap_or(360).clamp(90, 720) as u32;
            let doc = load_target_doc(state)?;
            let tl = doc
                .timelines
                .iter()
                .find(|t| t.id == doc.active_timeline_id)
                .ok_or_else(|| "未找到活跃时间轴".to_string())?;

            let mut target_frames: Vec<i64> = Vec::new();
            if let Some(arr) = args["frames"].as_array() {
                for v in arr.iter().take(6) {
                    if let Some(f) = v.as_i64() {
                        target_frames.push(f.max(0));
                    }
                }
            } else if args["cuts"].as_bool().unwrap_or(false) {
                return render_cut_contact_sheets(state, &doc, tl, args);
            } else if args["changes"].as_bool().unwrap_or(false) {
                return render_change_contact_sheets(state, &doc, tl, args);
            }
            if target_frames.is_empty() {
                target_frames.push(args["frame"].as_i64().unwrap_or(0).max(0));
            }

            let mut guard = state
                .compositor
                .lock()
                .map_err(|_| "GPU 合成器锁异常".to_string())?;
            if guard.is_none() {
                *guard = Some(GpuCompositor::new().map_err(|e| e.to_string())?);
            }
            let compositor = guard.as_mut().expect("compositor initialized");

            let mut content: Vec<Value> = Vec::with_capacity(target_frames.len() * 2);
            let fps_f = tl.fps.max(1) as f64;
            for frame in target_frames {
                let rendered = compositor
                    .render_timeline_frame(&doc, frame, width, height)
                    .map_err(|e| e.to_string())?;
                let png = encode_rgba_to_png(&rendered.frame).map_err(|e| e.to_string())?;
                content.push(json!({
                    "type": "text",
                    "text": format!(
                        "已使用 Rust wgpu ({}) 渲染第 {} 帧 ({:.2}s, {}x{}, 活跃层={}, 耗时={:.1}ms)",
                        rendered.backend,
                        frame,
                        (frame as f64) / fps_f,
                        width,
                        height,
                        rendered.active_layers,
                        rendered.render_ms
                    )
                }));
                content.push(json!({
                    "type": "image",
                    "mimeType": "image/png",
                    "data": BASE64.encode(png)
                }));
            }

            Ok(json!({ "content": content }))
        }

        "set_speed" => {
            let item_id = args["itemId"].as_str().ok_or("缺少 itemId 参数")?;
            let change = if let Some(r) = args["rate"].as_f64() {
                SpeedChange::Constant(r)
            } else if let Some(id) = args["curve"].as_str() {
                let preset = SPEED_CURVES.iter().find(|c| c.0 == id).ok_or_else(|| {
                    format!("未知曲线预设 {id}，可用：{}", SPEED_CURVES.iter().map(|c| c.0).collect::<Vec<_>>().join(" / "))
                })?;
                SpeedChange::Curve(preset.2.to_vec())
            } else if let Some(points) = args["points"].as_array() {
                let pts: Vec<(f64, f64)> = points
                    .iter()
                    .filter_map(|p| Some((p.get(0)?.as_f64()?.clamp(0.0, 1.0), p.get(1)?.as_f64()?)))
                    .collect();
                if pts.len() < 2 {
                    return Err("points 至少需要 2 个点 [[u, 速度], ...]".into());
                }
                SpeedChange::Curve(pts)
            } else {
                return Err("需要 rate、curve 或 points 之一".into());
            };
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let tl = active_timeline_mut(&mut doc)?;
            let fps = tl.fps.max(1) as f64;
            let old = tl.items.iter().find(|i| i.id == item_id).map(|i| i.duration_in_frames).unwrap_or(0);
            let dur = change_speed(tl, item_id, &change)?;
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({
                "itemId": item_id,
                "oldDurationSec": (old as f64 / fps * 100.0).round() / 100.0,
                "newDurationSec": (dur as f64 / fps * 100.0).round() / 100.0,
                "note": "后面的内容已按新时长顺延",
                "projectRevision": saved.revision,
            })))
        }

        "set_keyframes" => {
            let item_id = args["itemId"].as_str().ok_or("缺少 itemId 参数")?;
            let mut groups: Vec<(String, Vec<Value>)> = Vec::new();
            if let Some(prop) = args["prop"].as_str() {
                groups.push((prop.to_string(), args["keyframes"].as_array().cloned().unwrap_or_default()));
            }
            for a in args["animations"].as_array().into_iter().flatten() {
                let prop = a["prop"].as_str().ok_or("animations 每项需要 prop")?;
                groups.push((prop.to_string(), a["keyframes"].as_array().cloned().unwrap_or_default()));
            }
            if groups.is_empty() {
                return Err("需要 prop + keyframes 或 animations".into());
            }
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let tl = active_timeline_mut(&mut doc)?;
            let fps = tl.fps.max(1) as f64;
            let item = tl.items.iter_mut().find(|i| i.id == item_id).ok_or_else(|| format!("未找到片段: {item_id}"))?;
            let mut summary = Vec::new();
            for (prop, keys) in &groups {
                let parsed: Vec<(i64, f32, String)> = keys
                    .iter()
                    .map(|k| {
                        let frame = k["frame"].as_i64().or_else(|| k["atSec"].as_f64().map(|s| (s * fps).round() as i64)).unwrap_or(0);
                        let value = k["value"].as_f64().ok_or("每个关键帧需要 value")? as f32;
                        let easing = k["easing"].as_str().unwrap_or("ease").to_string();
                        Ok((frame, value, easing))
                    })
                    .collect::<Result<_, String>>()?;
                set_prop_keyframes(item, prop, &parsed)?;
                summary.push(json!({ "prop": prop, "keyframes": parsed.len() }));
            }
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({ "itemId": item_id, "set": summary, "projectRevision": saved.revision })))
        }

        "freeze_frame" => {
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let tl = active_timeline_mut(&mut doc)?;
            let fps = tl.fps.max(1) as f64;
            let at = args["atSec"].as_f64().map(|s| (s * fps).round() as i64);
            let item = match args["itemId"].as_str() {
                Some(id) => tl.items.iter().find(|i| i.id == id).cloned().ok_or_else(|| format!("未找到片段: {id}"))?,
                None => {
                    let f = at.ok_or("需要 itemId 或 atSec")?;
                    let main = main_track_id(tl);
                    tl.items
                        .iter()
                        .filter(|i| i.kind == ClipKind::Video && !i.disabled && f >= i.start_frame && f < i.start_frame + i.duration_in_frames)
                        .min_by_key(|i| (Some(&i.track_id) != main.as_ref()) as u8)
                        .cloned()
                        .ok_or_else(|| format!("{:.2} 秒处没有视频片段", f as f64 / fps))?
                }
            };
            // 省略 atSec：结尾定格（取最后一帧画面，接在片段后面）
            let frame = at.unwrap_or(item.start_frame + item.duration_in_frames);
            if frame < item.start_frame || frame > item.start_frame + item.duration_in_frames {
                return Err("atSec 不在该片段范围内".into());
            }
            let duration = ((args["durationSec"].as_f64().unwrap_or(3.0).clamp(0.1, 60.0)) * fps).round() as i64;
            let asset = doc_asset(&doc, &item)?;
            let path = asset.original_file_path.clone().unwrap_or_else(|| asset.src.clone());
            let local = (frame - item.start_frame).min(item.duration_in_frames - 1);
            let src_sec = (item.src_in_frame as f64 + opencut_core::SpeedMap::new(&item).src_offset(local as f64)) / fps;
            let (w0, h0) = (asset.width.unwrap_or(1920), asset.height.unwrap_or(1080));
            let scale = (3840.0 / w0.max(h0).max(1) as f64).min(1.0);
            let (w, h) = (((w0.max(2) as f64 * scale) as u32) & !1, ((h0.max(2) as f64 * scale) as u32) & !1);
            let rgba = opencut_media_io::decode_frame_rgba(std::path::Path::new(&path), src_sec.max(0.0), w, h).map_err(|e| e.to_string())?;
            let png = encode_rgba_to_png(&rgba).map_err(|e| e.to_string())?;
            let dir = data_dir().join("stills");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let out = dir.join(format!("still_{}.png", uuid::Uuid::new_v4().simple()));
            std::fs::write(&out, png).map_err(|e| e.to_string())?;
            let out_path = out.to_string_lossy().into_owned();
            let still_asset: opencut_core::MediaAsset = serde_json::from_value(json!({
                "id": format!("asset_still_{}", uuid::Uuid::new_v4().simple()),
                "kind": "image",
                "name": format!("定格 {:.2}s.png", frame as f64 / fps),
                "src": out_path, "originalFilePath": out_path,
                "width": asset.width, "height": asset.height,
            }))
            .map_err(|e| e.to_string())?;
            let still_asset_id = still_asset.id.clone();
            doc.assets.push(still_asset);
            let tl = active_timeline_mut(&mut doc)?;
            let still_id = freeze_frame(tl, &item.id, frame, duration, &still_asset_id, &format!("clip_{}", uuid::Uuid::new_v4().simple()))?;
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({
                "stillItemId": still_id,
                "atSec": (frame as f64 / fps * 100.0).round() / 100.0,
                "durationSec": (duration as f64 / fps * 100.0).round() / 100.0,
                "projectRevision": saved.revision,
            })))
        }

        "reverse_clip" => {
            let item_id = args["itemId"].as_str().ok_or("缺少 itemId 参数")?;
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            if args["undo"].as_bool().unwrap_or(false) {
                unreverse_item(active_timeline_mut(&mut doc)?, item_id)?;
                let saved = save_and_notify(state, doc, expected)?;
                return Ok(text_result(json!({ "itemId": item_id, "reversed": false, "projectRevision": saved.revision })));
            }
            let tl = active_timeline_mut(&mut doc)?;
            let fps = tl.fps.max(1) as f64;
            let item = tl.items.iter().find(|i| i.id == item_id).cloned().ok_or_else(|| format!("未找到片段: {item_id}"))?;
            if !matches!(item.kind, ClipKind::Video | ClipKind::Audio) {
                return Err("只有视频 / 音频片段可以倒放".into());
            }
            if item.reversed_from.is_some() {
                return Err("片段已经是倒放；取消倒放请传 undo=true".into());
            }
            let asset = doc_asset(&doc, &item)?;
            let path = asset.original_file_path.clone().unwrap_or_else(|| asset.src.clone());
            let start_sec = item.src_in_frame as f64 / fps;
            let duration_sec = src_length(&item) / fps;
            if duration_sec > 600.0 {
                return Err("倒放片段最长 10 分钟，请先分割成更短的片段".into());
            }
            let dir = data_dir().join("reversed");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let out = dir.join(format!("rev_{}.mp4", uuid::Uuid::new_v4().simple()));
            opencut_media_io::reverse::reverse_segment(std::path::Path::new(&path), &out, start_sec, duration_sec, |_| {})
                .map_err(|e| e.to_string())?;
            let out_path = out.to_string_lossy().into_owned();
            let rev_asset: opencut_core::MediaAsset = serde_json::from_value(json!({
                "id": format!("asset_rev_{}", uuid::Uuid::new_v4().simple()),
                "kind": asset.kind,
                "name": format!("倒放 · {}", asset.name),
                "src": out_path, "originalFilePath": out_path,
                "durationSec": duration_sec, "width": asset.width, "height": asset.height, "fps": asset.fps,
            }))
            .map_err(|e| e.to_string())?;
            let rev_id = rev_asset.id.clone();
            doc.assets.push(rev_asset);
            reverse_item(active_timeline_mut(&mut doc)?, item_id, &rev_id)?;
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({ "itemId": item_id, "reversed": true, "projectRevision": saved.revision })))
        }

        "pack_compound" => {
            let ids: Vec<String> = args["itemIds"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            if ids.is_empty() {
                return Err("缺少 itemIds".into());
            }
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let tl_id = active_timeline_mut(&mut doc)?.id.clone();
            let compound_id = format!("clip_{}", uuid::Uuid::new_v4().simple());
            let sub_id = format!("tl_{}", uuid::Uuid::new_v4().simple());
            opencut_core::compound::pack_compound(&mut doc, &tl_id, &ids, &compound_id, &sub_id)?;
            // 选中的其他轨道内容比所在轨道片段更长时，复合片段会压住同轨后面的片段：主轨顺延，其他轨道给出提示
            let tl = active_timeline_mut(&mut doc)?;
            let mut warning = Value::Null;
            if let Some(c) = tl.items.iter().find(|i| i.id == compound_id).cloned() {
                let end = c.start_frame + c.duration_in_frames;
                let hit = tl
                    .items
                    .iter()
                    .filter(|i| i.track_id == c.track_id && i.id != c.id && i.start_frame > c.start_frame && i.start_frame < end)
                    .map(|i| i.start_frame)
                    .min();
                if let Some(at) = hit {
                    if main_track_id(tl).as_deref() == Some(c.track_id.as_str()) {
                        ripple_after(tl, &c.track_id, at, end - at, &std::collections::HashSet::from([c.id.clone()]));
                        warning = json!(format!("复合片段比原主轨片段长，后面的内容已顺延 {:.2} 秒", (end - at) as f64 / tl.fps.max(1) as f64));
                    } else {
                        warning = json!("复合片段与同轨后面的片段重叠，请调整位置或时长");
                    }
                }
            }
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({ "compoundItemId": compound_id, "warning": warning, "projectRevision": saved.revision })))
        }

        "unpack_compound" => {
            let item_id = args["itemId"].as_str().ok_or("缺少 itemId 参数")?;
            let mut doc = load_target_doc(state)?;
            let expected = doc.revision;
            let tl_id = active_timeline_mut(&mut doc)?.id.clone();
            let suffix = uuid::Uuid::new_v4().simple().to_string()[..6].to_string();
            let ids = opencut_core::compound::unpack_compound(&mut doc, &tl_id, item_id, &suffix)?;
            let saved = save_and_notify(state, doc, expected)?;
            Ok(text_result(json!({ "itemIds": ids, "projectRevision": saved.revision })))
        }

        "load_skill" => {
            if let Some(slug) = args["slug"].as_str().filter(|s| !s.trim().is_empty()) {
                let loaded = load_skill(&state.skills_dir, slug)
                    .ok_or_else(|| format!("未找到技能: {slug}"))?;
                Ok(text_result(serde_json::to_value(loaded).map_err(|e| e.to_string())?))
            } else {
                let skills = list_skills(&state.skills_dir);
                Ok(text_result(json!({ "skills": skills })))
            }
        }

        _ => {
            let _ = MediaKind::Video;
            Err(format!("未知的 MCP 工具: {name}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencut_media_io::RgbaFrame;

    #[test]
    fn tile_frames_lays_out_grid_with_gaps() {
        let frames: Vec<RgbaFrame> = (0..6)
            .map(|i| RgbaFrame::solid(8, 4, [i * 40, 0, 0, 255]))
            .collect();
        let sheet = tile_frames(&frames, 4);
        assert_eq!((sheet.width, sheet.height), (4 * 8 + 3 * 4, 2 * 4 + 4));
        // 第 2 行第 2 格（索引 5）左上像素
        let (x, y) = (8 + 4, 4 + 4);
        assert_eq!(sheet.data[(y * sheet.width as usize + x) * 4], 200);
    }
}
