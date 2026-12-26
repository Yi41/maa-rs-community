//! maa-mcp integration: real daemon dispatcher + MockController behind the gateway.
//! Status: written without a Rust toolchain; run `cargo test -p maa-mcp` on Win11/Linux.

mod common;

use std::io::Cursor;
use std::sync::Arc;

use common::*;
use maa_mcp::audit::Audit;
use maa_mcp::{Backend, Gateway, McpServer, Policy};
use serde_json::{json, Value};

fn gateway(core: &Arc<maa_core::CoreService>, policy: Policy, key: Option<&str>) -> McpServer {
    let backend: Arc<dyn Backend> = Arc::new(DispatchBackend::new(core.clone()));
    McpServer::new(Gateway::new(backend, policy, key.map(str::to_owned), Audit::new(None)).unwrap())
}

fn init(s: &McpServer) {
    let r = s
        .handle(&json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}))
        .unwrap();
    assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
}

fn call(s: &McpServer, name: &str, args: Value) -> Value {
    let r = s
        .handle(&json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":name,"arguments":args}}))
        .unwrap();
    assert!(r.get("error").is_none(), "{name}: protocol error {r}");
    r["result"].clone()
}

fn ok(s: &McpServer, name: &str, args: Value) -> Value {
    let r = call(s, name, args);
    assert_eq!(r["isError"], false, "{name} failed: {r}");
    r["structuredContent"].clone()
}

fn reason(s: &McpServer, name: &str, args: Value) -> String {
    let r = call(s, name, args);
    assert_eq!(r["isError"], true, "{name} unexpectedly succeeded: {r}");
    r["structuredContent"]["error"]["reason_code"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

fn tool_names(s: &McpServer) -> Vec<String> {
    let r = s
        .handle(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
        .unwrap();
    r["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

fn write_policy() -> Policy {
    Policy {
        allow_write: true,
        ..Policy::default()
    }
}
fn direct_policy() -> Policy {
    Policy {
        allow_write: true,
        direct_write: true,
        ..Policy::default()
    }
}

#[test]
fn stdio_handshake_order_and_framing() {
    let (core, _c, _t) = connected(false, false);
    let s = gateway(&core, Policy::default(), None);
    let input = [
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string(),
        json!({"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}).to_string(),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string(),
        String::new(),
        "{not json".to_string(),
        json!({"jsonrpc":"2.0","id":3,"method":"ping"}).to_string(),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/list"}).to_string(),
        json!({"jsonrpc":"2.0","id":5,"method":"nope"}).to_string(),
    ]
    .join("\n");
    let mut out = Vec::new();
    s.serve(Cursor::new(input), &mut out).unwrap();
    let lines: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    // notification and blank line produce nothing: 6 replies
    assert_eq!(lines.len(), 6, "{lines:?}");
    assert_eq!(lines[0]["error"]["code"], -32002, "tools before initialize");
    assert_eq!(
        lines[1]["result"]["protocolVersion"], "2025-06-18",
        "unknown version -> latest supported"
    );
    assert!(lines[1]["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("READ-ONLY"));
    assert_eq!(lines[2]["error"]["code"], -32700);
    assert_eq!(lines[3]["result"], json!({}));
    assert!(lines[4]["result"]["tools"].is_array());
    assert_eq!(lines[5]["error"]["code"], -32601);
}

#[test]
fn read_only_by_default_lists_no_write_tools() {
    let (core, _c, _t) = connected(true, true);
    let s = gateway(&core, Policy::default(), Some(AI_KEY));
    init(&s);
    let names = tool_names(&s);
    for read in [
        "maa_status",
        "maa_trace_query",
        "maa_trace_runs",
        "maa_log_query",
        "maa_frame_get",
        "maa_observe_screenshot",
        "maa_discover_surfaces",
        "maa_probe_surface",
        "maa_dump_blackbox",
        "maa_kill_switch",
    ] {
        assert!(names.iter().any(|n| n == read), "missing {read}");
    }
    for write in [
        "maa_task_append",
        "maa_task_start",
        "maa_tap",
        "maa_swipe",
        "maa_config_patch",
        "maa_screenshot",
    ] {
        assert!(
            !names.iter().any(|n| n == write),
            "{write} must be hidden in read-only mode"
        );
    }
    // Calling a hidden tool anyway is refused with a reason a model cannot act on.
    assert_eq!(
        reason(&s, "maa_task_append", json!({"type":"StartUp"})),
        "tool_not_enabled"
    );
    assert_eq!(
        reason(&s, "maa_tap", json!({"x":1,"y":1})),
        "tool_not_enabled"
    );
    // Unknown tool is a protocol error.
    let r = s.handle(&json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"maa_root","arguments":{}}})).unwrap();
    assert_eq!(r["error"]["code"], -32602);
}

#[test]
fn read_tools_need_no_lease_and_never_leak_secrets() {
    let (core, _c, _t) = connected(false, false);
    let s = gateway(&core, write_policy(), Some(AI_KEY));
    init(&s);
    let st = ok(&s, "maa_status", json!({}));
    assert_eq!(st["core"]["state"], "connected");
    assert_eq!(st["mcp"]["policy"]["mode"], "controlled_write");
    assert_eq!(st["mcp"]["direct_write_active"], false);
    let frame = ok(&s, "maa_observe_screenshot", json!({}));
    assert!(frame["frame_id"].is_string());
    ok(&s, "maa_trace_runs", json!({"limit": 5}));
    ok(&s, "maa_log_query", json!({"limit": 50}));
    // Writes acquire an AI lease internally; neither key nor lease id may surface anywhere.
    ok(
        &s,
        "maa_task_append",
        json!({"type":"StartUp","params":{"start_game_enabled":false}}),
    );
    let everything = format!(
        "{} {} {:?}",
        ok(&s, "maa_status", json!({})),
        ok(&s, "maa_log_query", json!({"limit": 500})),
        s.gateway().audit().recent()
    );
    for secret in [AI_KEY, HUMAN_KEY] {
        assert!(!everything.contains(secret), "secret leaked");
    }
    let r = core.control_status().unwrap();
    assert_eq!(r["owner"], "ai");
    assert!(!everything.contains(&format!("\"lease_id\":\"{}", "human-lease")));
}

#[test]
fn arguments_cannot_smuggle_control_or_unknown_fields() {
    let (core, _c, _t) = connected(false, false);
    let s = gateway(&core, write_policy(), Some(AI_KEY));
    init(&s);
    assert_eq!(
        reason(
            &s,
            "maa_task_start",
            json!({"_control":{"lease_id":"x","epoch":1,"command_id":"y"}})
        ),
        "invalid_arguments"
    );
    assert_eq!(
        reason(&s, "maa_trace_query", json!({"evil": 1})),
        "invalid_arguments"
    );
    assert_eq!(reason(&s, "maa_frame_get", json!({})), "invalid_arguments");
    assert_eq!(
        reason(&s, "maa_task_append", json!({"type":"Fight"})),
        "consuming_action_disabled"
    );
}

#[test]
fn consuming_task_types_need_allow_consuming_even_with_allow_write() {
    let (core, ctrl, _t) = connected(false, false);
    let s = gateway(&core, write_policy(), Some(AI_KEY));
    init(&s);
    for ty in [
        "FightStart",
        "RecruitStart",
        "MallBuyCredit",
        "Fight",
        "Recruit",
        "Mall",
        "Infrast",
    ] {
        assert!(
            maa_mcp::policy::CONSUMING_TASK_TYPES.contains(&ty),
            "{ty} missing from consuming list"
        );
        assert_eq!(
            reason(&s, "maa_task_append", json!({"type": ty})),
            "consuming_action_disabled",
            "{ty}"
        );
    }
    assert!(core.task_list().is_empty(), "refused tasks are not queued");
    // Low-risk reward claiming is not in the consuming list; the daemon policy still governs
    // the action when the task runs.
    ok(
        &s,
        "maa_task_append",
        json!({"type": "Award", "params": {}}),
    );
    assert_eq!(core.task_list().len(), 1);
    // Read-only tools and maa_agent_* previews stay available without --allow-consuming.
    let names = tool_names(&s);
    for name in [
        "maa_status",
        "maa_agent_state",
        "maa_agent_plan",
        "maa_agent_diagnose",
    ] {
        assert!(names.iter().any(|n| n == name), "missing {name}");
    }
    ok(&s, "maa_status", json!({}));
    ok(&s, "maa_agent_state", json!({}));
    assert!(ctrl.clicks().is_empty());
}

#[test]
fn controlled_write_is_idempotent_and_runs_a_task() {
    let (core, _c, _t) = connected(false, false);
    let s = gateway(&core, write_policy(), Some(AI_KEY));
    init(&s);
    let args =
        json!({"type":"StartUp","params":{"start_game_enabled":false},"command_id":"append-1"});
    let a = ok(&s, "maa_task_append", args.clone());
    let b = ok(&s, "maa_task_append", args);
    assert_eq!(
        a["task_id"], b["task_id"],
        "same command_id must not append twice"
    );
    assert_eq!(core.task_list().len(), 1);
    let started = ok(&s, "maa_task_start", json!({}));
    assert!(started["run_id"].is_string());
    wait_idle(&core);
    let q = ok(&s, "maa_trace_query", json!({"limit": 1, "tail": true}));
    assert_eq!(q["run_summary"]["status"], "completed");
    assert!(q["diagnostic"].is_object());
}

#[test]
fn human_takeover_invalidates_ai_lease_and_ai_cannot_take_back() {
    let (core, _c, _t) = connected(false, false);
    let s = gateway(&core, write_policy(), Some(AI_KEY));
    init(&s);
    ok(&s, "maa_task_append", json!({"type":"Award","params":{}}));
    let epoch = core.control_status().unwrap()["epoch"].as_u64().unwrap();
    core.acquire(
        &json!({"owner":"gui","write_key":HUMAN_KEY,"expected_epoch":epoch}),
        "gui-2".into(),
    )
    .unwrap();
    // Cached AI lease is now stale -> refused, cache dropped.
    assert_eq!(
        reason(&s, "maa_task_append", json!({"type":"Award","params":{}})),
        "stale_or_missing_lease"
    );
    // Re-acquire attempt: the human holds the lease; AI never sends expected_epoch.
    assert_eq!(
        reason(&s, "maa_task_append", json!({"type":"Award","params":{}})),
        "lease_held"
    );
    assert_eq!(core.control_status().unwrap()["owner"], "gui");
}

#[test]
fn write_without_ai_key_is_refused_cleanly() {
    let (core, _c, _t) = connected(false, false);
    let s = gateway(&core, write_policy(), None);
    init(&s);
    assert_eq!(
        reason(&s, "maa_task_start", json!({})),
        "ai_write_key_missing"
    );
}

#[test]
fn direct_write_needs_both_keys() {
    // Gateway allows direct, daemon does not.
    let (core, ctrl, _t) = connected(false, false);
    let s = gateway(&core, direct_policy(), Some(AI_KEY));
    init(&s);
    assert!(tool_names(&s).iter().any(|n| n == "maa_tap"));
    assert_eq!(
        reason(&s, "maa_tap", json!({"x": 100, "y": 100})),
        "direct_input_disabled"
    );
    assert!(ctrl.clicks().is_empty());
    let st = ok(&s, "maa_status", json!({}));
    assert_eq!(st["mcp"]["direct_write_active"], false);

    // Both enabled; a human explicitly pre-approves two bounded direct-input actions.
    let (core, ctrl, _t2) = connected(true, false);
    human_allow_ai(&core, "input:tap", 4);
    human_allow_ai(&core, "input:swipe", 2);
    let s = gateway(&core, direct_policy(), Some(AI_KEY));
    init(&s);
    let r = ok(&s, "maa_tap", json!({"x": 100, "y": 200}));
    assert_eq!(r["dispatch_status"], "accepted");
    assert_eq!(
        r["verification"], "unknown",
        "direct input never claims verification"
    );
    assert_eq!(ctrl.clicks(), vec![(100.0, 200.0)]);
    ok(
        &s,
        "maa_swipe",
        json!({"x1": 10, "y1": 10, "x2": 300, "y2": 10, "duration_ms": 50}),
    );
    assert_eq!(ctrl.swipes().len(), 1);
    assert_eq!(
        reason(&s, "maa_tap", json!({"x": 5000, "y": 1})),
        "point_out_of_bounds"
    );
    let st = ok(&s, "maa_status", json!({}));
    assert_eq!(st["mcp"]["direct_write_active"], true);
    assert!(st["mcp"]["banner"]
        .as_str()
        .unwrap()
        .contains("DIRECT WRITE"));
    assert_eq!(st["control"]["direct_input"], true);
    let init_text = s
        .handle(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}))
        .unwrap()["result"]["instructions"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(init_text.contains("DIRECT WRITE ENABLED"));
}

#[test]
fn config_patch_is_a_separate_switch() {
    let (core, _c, _t) = connected(true, false);
    let s = gateway(
        &core,
        Policy {
            allow_write: true,
            allow_config_patch: true,
            ..Policy::default()
        },
        Some(AI_KEY),
    );
    init(&s);
    // Daemon not started with --ai-allow-config-patch -> AI allowlist refuses.
    assert_eq!(
        reason(
            &s,
            "maa_config_patch",
            json!({"patch":{"log_level":"debug"}})
        ),
        "write_denied"
    );
    let (core, _c, _t2) = connected(false, true);
    human_allow_ai(&core, "config:write", 2);
    let s = gateway(
        &core,
        Policy {
            allow_write: true,
            allow_config_patch: true,
            ..Policy::default()
        },
        Some(AI_KEY),
    );
    init(&s);
    let cfg = ok(
        &s,
        "maa_config_patch",
        json!({"patch":{"log_level":"debug"}}),
    );
    assert_eq!(cfg["log_level"], "debug");
}

#[test]
fn kill_switch_stops_everything_and_cannot_be_undone_by_the_model() {
    let (core, ctrl, _t) = connected(true, false);
    human_allow_ai(&core, "input:tap", 2);
    let s = gateway(&core, direct_policy(), Some(AI_KEY));
    init(&s);
    ok(&s, "maa_tap", json!({"x": 1, "y": 1}));
    ok(
        &s,
        "maa_task_append",
        json!({"type":"StartUp","params":{"start_game_enabled":false}}),
    );
    let k = ok(&s, "maa_kill_switch", json!({}));
    assert_eq!(k["gateway_writes_blocked"], true);
    assert_eq!(k["daemon"]["ai_lease_revoked"], true);
    let ctl = core.control_status().unwrap();
    assert_eq!(ctl["kill_switch"], true);
    assert_eq!(ctl["direct_input"], false);
    assert_eq!(ctl["owner"], "");
    assert!(
        core.task_list().iter().all(|t| t.state != "pending"),
        "pending AI tasks dropped"
    );
    // Gateway refuses locally; no new device action after the stop.
    let clicks = ctrl.clicks().len();
    assert_eq!(
        reason(&s, "maa_tap", json!({"x": 2, "y": 2})),
        "kill_switch_engaged"
    );
    assert_eq!(
        reason(&s, "maa_task_start", json!({})),
        "kill_switch_engaged"
    );
    assert_eq!(ctrl.clicks().len(), clicks);
    // A fresh gateway (model restarts it) still cannot write: daemon refuses AI acquire.
    let s2 = gateway(&core, direct_policy(), Some(AI_KEY));
    init(&s2);
    assert_eq!(
        reason(&s2, "maa_tap", json!({"x": 2, "y": 2})),
        "kill_switch_engaged"
    );
    // Read tools keep working for diagnosis.
    ok(&s2, "maa_status", json!({}));
}

#[test]
fn kill_file_blocks_writes() {
    let (core, _c, t) = connected(false, false);
    let kill = t[1].path().join("maa-mcp.kill");
    let s = gateway(
        &core,
        Policy {
            allow_write: true,
            kill_file: Some(kill.clone()),
            ..Policy::default()
        },
        Some(AI_KEY),
    );
    init(&s);
    ok(&s, "maa_task_append", json!({"type":"Award","params":{}}));
    std::fs::write(&kill, b"stop").unwrap();
    assert_eq!(
        reason(&s, "maa_task_append", json!({"type":"Award","params":{}})),
        "kill_switch_engaged"
    );
    assert_eq!(ok(&s, "maa_status", json!({}))["mcp"]["killed"], true);
}

#[test]
fn policy_flags_need_allow_write() {
    assert!(Policy {
        direct_write: true,
        ..Policy::default()
    }
    .validate()
    .is_err());
    assert!(Policy {
        allow_config_patch: true,
        ..Policy::default()
    }
    .validate()
    .is_err());
    assert!(Policy {
        allow_write: true,
        direct_write: true,
        ..Policy::default()
    }
    .validate()
    .is_ok());
}

#[test]
fn audit_records_every_call_redacted() {
    let (core, _c, t) = connected(false, false);
    let path = t[1].path().join("audit.jsonl");
    let backend: Arc<dyn Backend> = Arc::new(DispatchBackend::new(core.clone()));
    let gw = Gateway::new(
        backend,
        write_policy(),
        Some(AI_KEY.into()),
        Audit::new(Some(path.clone())),
    )
    .unwrap();
    let s = McpServer::new(gw);
    init(&s);
    ok(&s, "maa_status", json!({}));
    ok(
        &s,
        "maa_task_append",
        json!({"type":"Award","params":{},"command_id":"c-9"}),
    );
    reason(&s, "maa_task_append", json!({"type":"Fight"}));
    let text = std::fs::read_to_string(&path).unwrap();
    let rows: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1]["tool"], "maa_task_append");
    assert_eq!(rows[1]["command_id"], "c-9");
    assert!(rows[1]["epoch"].is_u64());
    assert_eq!(rows[2]["ok"], false);
    assert_eq!(rows[2]["reason_code"], "consuming_action_disabled");
    assert!(!text.contains(AI_KEY) && !text.contains("human-lease"));
}

#[test]
fn backend_error_json_redacts_bearer_text() {
    let e =
        maa_mcp::BackendError::transport("connect failed: Bearer deadbeefdeadbeefdeadbeefdeadbeef");
    let j = e.to_json().to_string();
    assert!(!j.contains("deadbeefdeadbeefdeadbeefdeadbeef"), "{j}");
}

#[test]
fn consuming_gate_blocks_generic_fight_daily_run_and_unknown_types_fail_closed() {
    let (core, _ctrl, _t) = connected(false, false);
    let s = gateway(&core, write_policy(), Some(AI_KEY));
    init(&s);
    for ty in ["GenericFight", "DailyRun", "UnknownFutureConsumingTask"] {
        assert!(
            maa_mcp::policy::is_consuming_task_type(ty),
            "{ty} must be treated as consuming/fail-closed"
        );
        assert_eq!(
            reason(&s, "maa_task_append", json!({"type": ty})),
            "consuming_action_disabled",
            "{ty}"
        );
    }
    assert!(
        !maa_mcp::policy::is_consuming_task_type("SanityInspect")
            && !maa_mcp::policy::is_consuming_task_type("InfrastShift")
            && !maa_mcp::policy::is_consuming_task_type("Award")
    );
    assert!(core.task_list().is_empty());
}

#[test]
fn diagnosis_export_mcp_tool_rejects_arbitrary_out_parameter() {
    let (core, _ctrl, _t) = connected(false, false);
    let s = gateway(&core, Policy::default(), None);
    init(&s);
    assert_eq!(
        reason(
            &s,
            "maa_diagnosis_export",
            json!({"run_id": "r1", "out": "/tmp/evil-out"})
        ),
        "invalid_arguments"
    );
}
