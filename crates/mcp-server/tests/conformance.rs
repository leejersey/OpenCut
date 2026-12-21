//! 手动剪辑（前端 reducer）与 AI 剪辑（MCP 工具）一致性：读取前端生成的 tests/conformance/golden.json，
//! 对每个用例用同一份工程调用对应 MCP 工具，规范化后与前端结果逐项比较。

use opencut_core::ProjectDoc;
use opencut_mcp_server::tools::handle_tool_call;
use opencut_mcp_server::McpServerState;
use opencut_storage::ProjectStore;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// 与前端 conformance.test.ts 的 normalize 同一规则
fn normalize(doc: &ProjectDoc, timeline_id: &str) -> Value {
    let tl = doc.timelines.iter().find(|t| t.id == timeline_id).expect("timeline");
    let mut items: Vec<_> = tl.items.iter().collect();
    let kind = |i: &opencut_core::TimelineItem| serde_json::to_value(&i.kind).unwrap().as_str().unwrap().to_string();
    items.sort_by(|x, y| {
        x.track_id
            .cmp(&y.track_id)
            .then(x.start_frame.cmp(&y.start_frame))
            .then(kind(x).cmp(&kind(y)))
            .then(x.src_in_frame.cmp(&y.src_in_frame))
    });
    let mut groups: HashMap<String, usize> = HashMap::new();
    let out: Vec<Value> = items
        .iter()
        .map(|i| {
            let group = i.link_group.as_ref().map(|g| {
                let n = groups.len();
                *groups.entry(g.clone()).or_insert(n)
            });
            let is_seq = kind(i) == "sequence";
            let mut keys: Vec<(String, i64, f64)> =
                i.transform.keyframes.iter().map(|k| (k.prop.clone(), k.frame, r3(k.value as f64))).collect();
            keys.sort_by(|p, q| p.0.cmp(&q.0).then(p.1.cmp(&q.1)));
            let inner = if is_seq {
                i.source_asset_id.as_deref().filter(|id| doc.timelines.iter().any(|t| &t.id == id)).map(|id| normalize(doc, id)["items"].clone())
            } else {
                None
            };
            json!({
                "track": i.track_id,
                "kind": kind(i),
                "start": i.start_frame,
                "dur": i.duration_in_frames,
                "src": i.src_in_frame,
                "rate": r3(i.playback_rate),
                "asset": if is_seq { Value::Null } else { json!(i.source_asset_id) },
                "group": group,
                "detached": i.audio_detached,
                "fadeIn": i.fade_in_frames,
                "fadeOut": i.fade_out_frames,
                "keys": keys.iter().map(|(p, f, v)| json!([p, f, v])).collect::<Vec<_>>(),
                "inner": inner,
            })
        })
        .collect();
    let mut markers: Vec<i64> = tl.markers.iter().map(|m| m.from_frame).collect();
    markers.sort_unstable();
    json!({ "items": out, "markers": markers })
}

/// 数值比较时 1.0 与 1 视为相同
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => (x.as_f64().unwrap() - y.as_f64().unwrap()).abs() < 1e-6,
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w))),
        _ => a == b,
    }
}

fn run_case(case: &Value) -> Result<(), String> {
    let store = Arc::new(ProjectStore::open_in_memory().unwrap());
    let doc: ProjectDoc = serde_json::from_value(case["doc"].clone()).map_err(|e| format!("工程解析失败: {e}"))?;
    let saved = store.save_project(doc, None).unwrap();
    let (tx, _rx) = tokio::sync::broadcast::channel(16);
    let state = McpServerState {
        store: Arc::clone(&store),
        compositor: Arc::new(Mutex::new(None)),
        token: "t".into(),
        skills_dir: std::env::temp_dir(),
        bound_port: Arc::new(Mutex::new(0)),
        active_project_id: Arc::new(Mutex::new(Some(saved.id.clone()))),
        pinned_project_id: Arc::new(Mutex::new(None)),
        change_tx: tx,
    };
    let tool = case["tool"]["name"].as_str().unwrap();
    let res = handle_tool_call(&state, tool, &case["tool"]["args"]);
    let after = store.load_project(&saved.id).unwrap().unwrap();
    let got = normalize(&after, &after.active_timeline_id);
    if same(&got, &case["expected"]) {
        return Ok(());
    }
    let fmt = |v: &Value| {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| format!("{}@{}+{} src{} g{}", i["track"].as_str().unwrap(), i["start"], i["dur"], i["src"], i["group"]))
            .collect::<Vec<_>>()
            .join(", ")
    };
    Err(format!(
        "\n  手动（前端）: {}\n  AI（{tool}）:  {}{}",
        fmt(&case["expected"]),
        fmt(&got),
        if res["isError"] == true { format!("\n  工具返回错误: {}", res["content"][0]["text"]) } else { String::new() }
    ))
}

#[test]
fn ai_tools_match_manual_editing() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/conformance/golden.json");
    let cases: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).expect("先运行 npm test 生成 golden")).unwrap();
    let mut failures = Vec::new();
    for case in &cases {
        if let Err(diff) = run_case(case) {
            failures.push(format!("【{}】{diff}", case["name"].as_str().unwrap()));
        }
    }
    assert!(failures.is_empty(), "{} / {} 个用例不一致：\n{}", failures.len(), cases.len(), failures.join("\n"));
}
