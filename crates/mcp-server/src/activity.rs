//! Agent 执行过程实时事件：工具调用开始 / 结束（中文名称、参数摘要、结果摘要、耗时）与 Agent 的阶段说明。
//!
//! 所有工具调用（内置 Agent、Codex、Antigravity、外部 MCP 客户端）都经过 `handle_tool_call`，在那里统一上报；
//! 桌面端注册 sink 后转成 `agent-activity` 事件推给 AI 面板。

use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub type ActivitySink = Arc<dyn Fn(&Value) + Send + Sync>;

static SINK: Mutex<Option<ActivitySink>> = Mutex::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub fn set_sink(sink: ActivitySink) {
    *SINK.lock().expect("activity sink") = Some(sink);
}

pub fn emit(event: Value) {
    let sink = SINK.lock().expect("activity sink").clone();
    if let Some(s) = sink {
        s(&event);
    }
}

pub fn next_call_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Agent 的阶段说明（如 Codex 的「我先读取逐字稿…」）
pub fn emit_message(text: &str) {
    let t = text.trim();
    if !t.is_empty() {
        emit(json!({ "kind": "message", "text": t }));
    }
}

/// 工具的中文名称
pub fn tool_label(name: &str) -> &'static str {
    match name {
        "opencut_status" => "检查连接",
        "list_projects" => "查看工程列表",
        "create_project" => "新建工程",
        "target_project" => "切换目标工程",
        "read_project" => "读取工程",
        "read_timeline" => "读取时间轴",
        "import_local_media" => "导入素材",
        "add_clip" => "添加片段",
        "split_clip" => "分割片段",
        "update_clip" => "调整片段",
        "remove_clip" => "删除片段",
        "ripple_delete_clip" => "波纹删除片段",
        "add_marker" => "添加标记",
        "transcribe_asset_local" => "语音转写",
        "read_transcript" | "read_transcript_view" => "读取逐字稿",
        "apply_transcript_cuts" | "apply_transcript_deletions" | "apply_transcript_edits" => "按逐字稿剪辑",
        "read_script" => "读取剪辑脚本",
        "apply_script" => "按脚本重剪口播",
        "clean_script" => "去语气词 / 压气口",
        "diarize_speakers" => "识别说话人",
        "find_highlights" => "挑选高光片段",
        "create_highlight_timeline" => "生成高光切片",
        "reframe_timeline" => "转换画幅",
        "begin_edit_session" => "开始草稿",
        "review_edit_session" => "查看草稿",
        "commit_edit_session" => "应用草稿",
        "discard_edit_session" => "放弃草稿",
        "undo_edit" => "撤销修改",
        "set_caption_style" => "设置字幕样式",
        "auto_place_captions" => "字幕避开人脸",
        "normalize_loudness" => "响度标准化",
        "add_background_music" => "添加背景音乐",
        "set_track_ducking" => "设置音乐闪避",
        "apply_zoom" => "镜头推拉",
        "set_transition" => "设置转场",
        "detach_audio" => "分离音频",
        "reattach_audio" => "恢复原声",
        "jl_cut" => "J/L 剪辑",
        "refine_cuts" => "修复切点吞字",
        "fix_repeats" => "清理连读口误",
        "find_transcript" => "查找台词位置",
        "read_captions" => "读取字幕",
        "edit_captions" => "修改字幕",
        "validate_timeline" => "自查时间轴",
        "fix_timeline_issues" => "自动修复问题",
        "view_timeline_frames" => "看图检查画面",
        "load_skill" => "加载剪辑技能",
        "set_speed" => "变速",
        "set_keyframes" => "设置动画",
        "freeze_frame" => "定格",
        "reverse_clip" => "倒放",
        "pack_compound" => "打包复合片段",
        "unpack_compound" => "解包复合片段",
        _ => "调用工具",
    }
}

fn secs(v: &Value) -> Option<String> {
    v.as_f64().map(|s| format!("{s:.1}s"))
}

/// 调用参数摘要（给用户看的一句话，不含内部 ID）
pub fn tool_detail(name: &str, args: &Value) -> Option<String> {
    let s = |k: &str| args[k].as_str().map(str::to_string);
    let d = match name {
        "set_speed" => {
            if let Some(r) = args["rate"].as_f64() {
                Some(format!("{r}x"))
            } else if let Some(c) = s("curve") {
                crate::clip_ops::SPEED_CURVES.iter().find(|x| x.0 == c).map(|x| x.1.to_string()).or(Some(c))
            } else {
                args["points"].is_array().then(|| "自定义曲线".to_string())
            }
        }
        "set_keyframes" => {
            let mut props: Vec<String> = s("prop").into_iter().collect();
            for a in args["animations"].as_array().into_iter().flatten() {
                if let Some(p) = a["prop"].as_str() {
                    props.push(p.to_string());
                }
            }
            (!props.is_empty()).then(|| props.join(" / "))
        }
        "freeze_frame" => Some(match (secs(&args["atSec"]), secs(&args["durationSec"])) {
            (Some(at), Some(d)) => format!("{at} 处 {d}"),
            (Some(at), None) => format!("{at} 处"),
            (None, Some(d)) => format!("结尾 {d}"),
            (None, None) => "结尾".into(),
        }),
        "reverse_clip" => args["undo"].as_bool().filter(|u| *u).map(|_| "取消倒放".to_string()),
        "view_timeline_frames" => {
            if args["cuts"].as_bool() == Some(true) {
                Some("全部切点".into())
            } else if args["changes"].as_bool() == Some(true) {
                Some("本轮改动处".into())
            } else if let Some(fs) = args["frames"].as_array() {
                Some(format!("{} 帧", fs.len()))
            } else {
                None
            }
        }
        "apply_zoom" => s("preset"),
        "set_transition" => s("type"),
        "jl_cut" => s("mode").map(|m| format!("{m} 剪辑")),
        "find_transcript" => s("query").map(|q| format!("「{q}」")),
        "edit_captions" => s("action"),
        "clean_script" => s("silence"),
        "add_clip" => s("text").map(|t| format!("文字「{}」", t.chars().take(12).collect::<String>())).or_else(|| s("kind")),
        "load_skill" => s("slug"),
        "pack_compound" => args["itemIds"].as_array().map(|a| format!("{} 个片段", a.len())),
        _ => None,
    };
    d.filter(|x| !x.trim().is_empty())
}

/// 结果摘要（只挑用户关心的信息）
pub fn result_summary(name: &str, result: &Value) -> Option<String> {
    if result["isError"].as_bool() == Some(true) {
        let msg = result["content"][0]["text"].as_str().unwrap_or("出错");
        return Some(msg.chars().take(80).collect());
    }
    let text = result["content"].as_array()?.iter().find_map(|c| c["text"].as_str())?;
    let v: Value = serde_json::from_str(text).ok()?;
    match name {
        "validate_timeline" => {
            let b = v["blockerCount"].as_u64().unwrap_or(0);
            let w = v["warnCount"].as_u64().unwrap_or(0);
            Some(if b + w == 0 { "没有发现问题".into() } else { format!("{b} 个必须修复、{w} 个建议修复") })
        }
        "fix_timeline_issues" => {
            let n = v["fixed"].as_array().map(|a| a.len()).unwrap_or(0);
            Some(if n == 0 { "没有可自动修复的问题".into() } else { format!("修好 {n} 处") })
        }
        "set_speed" => v["newDurationSec"].as_f64().map(|d| format!("时长 {:.1}s → {d:.1}s", v["oldDurationSec"].as_f64().unwrap_or(0.0))),
        "find_transcript" => v["matches"].as_array().map(|a| format!("找到 {} 处", a.len())),
        "read_captions" => v["captionCount"].as_u64().map(|n| format!("{n} 条字幕")),
        _ => None,
    }
}

/// 工具开始执行
pub fn tool_start(call_id: u64, name: &str, args: &Value) {
    emit(json!({
        "kind": "tool",
        "phase": "start",
        "callId": call_id,
        "tool": name,
        "label": tool_label(name),
        "detail": tool_detail(name, args),
    }));
}

/// 工具执行结束
pub fn tool_end(call_id: u64, name: &str, result: &Value, ms: u128) {
    emit(json!({
        "kind": "tool",
        "phase": "end",
        "callId": call_id,
        "tool": name,
        "ok": result["isError"].as_bool() != Some(true),
        "ms": ms as u64,
        "summary": result_summary(name, result),
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_details_and_summaries_are_user_friendly() {
        assert_eq!(tool_label("apply_script"), "按脚本重剪口播");
        assert_eq!(tool_detail("set_speed", &json!({ "itemId": "clip_x", "curve": "bullet" })).as_deref(), Some("子弹时间"));
        assert_eq!(tool_detail("freeze_frame", &json!({ "durationSec": 2 })).as_deref(), Some("结尾 2.0s"));
        assert_eq!(tool_detail("view_timeline_frames", &json!({ "changes": true })).as_deref(), Some("本轮改动处"));
        let res = json!({ "content": [{ "type": "text", "text": "{\"blockerCount\":1,\"warnCount\":2}" }] });
        assert_eq!(result_summary("validate_timeline", &res).as_deref(), Some("1 个必须修复、2 个建议修复"));
        let err = json!({ "isError": true, "content": [{ "type": "text", "text": "未找到片段" }] });
        assert_eq!(result_summary("split_clip", &err).as_deref(), Some("未找到片段"));
    }
}
