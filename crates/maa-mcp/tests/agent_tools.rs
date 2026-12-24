//! Read-only `maa_agent_*` tools over the real daemon dispatcher and a mock controller.

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use common::*;
use maa_mcp::audit::Audit;
use maa_mcp::{Backend, Gateway, McpServer, Policy};
use serde_json::{json, Value};

const GUARD: &str = include_str!("../../maa-agent/tests/fixtures/fight_guard_failed.json");

fn server(core: &Arc<maa_core::CoreService>, policy: Policy) -> McpServer {
    let backend: Arc<dyn Backend> = Arc::new(DispatchBackend::new(core.clone()));
    let gw = Gateway::new(backend, policy, Some(AI_KEY.into()), Audit::new(None)).unwrap();
    let s = McpServer::new(gw);
    s.handle(&json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{}}))
        .unwrap();
    s
}

fn call(s: &McpServer, name: &str, args: Value) -> (bool, Value) {
    let r = s
        .handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}}))
        .unwrap();
    let r = &r["result"];
    (r["isError"] == false, r["structuredContent"].clone())
}

fn ok(s: &McpServer, name: &str, args: Value) -> Value {
    let (ok, v) = call(s, name, args);
    assert!(ok, "{name} failed: {v}");
    v
}

fn reason(s: &McpServer, name: &str, args: Value) -> String {
    let (ok, v) = call(s, name, args);
    assert!(!ok, "{name} unexpectedly succeeded: {v}");
    v["error"]["reason_code"].as_str().unwrap_or("").to_string()
}

fn goal(kind: Value) -> Value {
    json!({"goal": {"schema": "maa-rs/agent-goal/1", "objectives": [kind]}})
}

#[test]
fn agent_tools_are_listed_as_read_only_by_default() {
    let (core, _c, _t) = connected(false, false);
    let s = server(&core, Policy::default());
    let r = s
        .handle(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
        .unwrap();
    let tools = r["result"]["tools"].as_array().unwrap();
    for name in ["maa_agent_state", "maa_agent_plan", "maa_agent_diagnose"] {
        let t = tools.iter().find(|t| t["name"] == name).unwrap();
        assert_eq!(t["annotations"]["readOnlyHint"], true, "{name}");
        assert_eq!(t["annotations"]["destructiveHint"], false, "{name}");
    }
    assert_eq!(tools.len(), 18, "docs/STATUS.md quotes this number");
    assert_eq!(maa_mcp::policy::tools().len(), 28);
    assert!(tools.iter().all(|t| t["name"] != "maa_agent_run"));
}

#[test]
fn planning_reads_state_and_changes_nothing() {
    let (core, ctrl, _t) = connected(false, false);
    // Even a gateway that may write must not write for a preview.
    let s = server(
        &core,
        Policy {
            allow_write: true,
            allow_consuming: true,
            ..Policy::default()
        },
    );
    let state = ok(&s, "maa_agent_state", json!({}));
    assert_eq!(state["state"]["schema"], "maa-rs/agent-state/1");
    assert!(state["state"]["facts"].is_object());

    let args = goal(json!({"kind": "spend_sanity", "max_runs": 3}));
    let p = ok(&s, "maa_agent_plan", args.clone());
    assert_eq!(p["executed"], false);
    assert_eq!(p["plan_hash"].as_str().unwrap().len(), 64);
    assert_eq!(p["steps"][1]["task_type"], "FightStart");
    assert!(p["steps"][1]["blocked"].is_string(), "sanity is unknown");
    assert_eq!(p["plan_hash"], ok(&s, "maa_agent_plan", args)["plan_hash"]);

    let p = ok(&s, "maa_agent_plan", goal(json!({"kind": "claim_mail"})));
    let draft = &p["approval_drafts"][0];
    assert_eq!(draft["capability"], "mail:claim");
    assert!(draft["cli"]
        .as_str()
        .unwrap()
        .starts_with("maa policy grant"));

    assert!(core.task_list().is_empty(), "nothing was queued");
    assert!(ctrl.clicks().is_empty());
    let control = core.control_status().unwrap();
    assert_eq!(control["owner"], "", "no lease was taken");
    assert!(core.policy().status(10).grants.is_empty());
    assert_eq!(
        s.gateway().audit().recent().len(),
        4,
        "previews are audited"
    );
}

#[test]
fn bad_input_is_refused_and_writes_stay_closed() {
    let (core, _c, _t) = connected(false, false);
    let s = server(&core, Policy::default());
    for args in [
        json!({}),
        json!({"goal": {"objectives": []}}),
        goal(json!({"kind": "roguelike"})),
        goal(json!({"kind": "check_credit_store", "max_purchases": u32::MAX})),
        json!({"goal": {}, "approve": "hash"}),
    ] {
        assert_eq!(reason(&s, "maa_agent_plan", args), "invalid_arguments");
    }
    for args in [json!({}), json!({"run_id": "a", "trace_file": "b.json"})] {
        assert_eq!(reason(&s, "maa_agent_diagnose", args), "invalid_arguments");
    }
    assert_eq!(
        reason(&s, "maa_task_append", json!({"type": "StartUp"})),
        "tool_not_enabled"
    );
}

#[test]
fn recorded_run_is_diagnosed_without_a_baseline() {
    let (core, _c, _t) = connected(false, false);
    let s = server(
        &core,
        Policy {
            allow_write: true,
            ..Policy::default()
        },
    );
    ok(
        &s,
        "maa_task_append",
        json!({"type":"StartUp","params":{"start_game_enabled":false}}),
    );
    let run_id = ok(&s, "maa_task_start", json!({}))["run_id"].clone();
    wait_idle(&core);
    let v = ok(&s, "maa_agent_diagnose", json!({"run_id": run_id}));
    let d = &v["diagnosis"];
    assert_eq!(d["run_id"], run_id);
    assert_eq!(d["task_type"], "StartUp");
    assert_eq!(d["comparison"]["status"], "no_baseline");
    assert_eq!(v["truncated"], false);
    let (found, _) = call(&s, "maa_agent_diagnose", json!({"run_id": "run-nope"}));
    assert!(!found, "an unknown run is an error, not an empty success");
}

#[test]
fn trace_files_are_confined_to_the_configured_directory() {
    let (core, _c, _t) = connected(false, false);
    let closed = server(&core, Policy::default());
    assert_eq!(
        reason(
            &closed,
            "maa_agent_diagnose",
            json!({"trace_file": "a.json"})
        ),
        "trace_dir_not_configured"
    );

    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("traces");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("guard.json"), GUARD).unwrap();
    std::fs::write(root.path().join("outside.json"), GUARD).unwrap();
    let secret = "deadbeefdeadbeefdeadbeefdeadbeef";
    std::fs::write(
        dir.join("daemon.json"),
        json!({"token": secret, "ws_url": "ws://127.0.0.1:1"}).to_string(),
    )
    .unwrap();
    std::fs::write(dir.join("notes.txt"), secret).unwrap();
    let s = server(
        &core,
        Policy {
            trace_dir: Some(dir.clone()),
            ..Policy::default()
        },
    );
    let v = ok(
        &s,
        "maa_agent_diagnose",
        json!({"trace_file": "guard.json"}),
    );
    assert_eq!(v["diagnosis"]["conclusion"], "failed");
    assert_eq!(v["diagnosis"]["failure_class"]["mode"], "recognition");

    let absolute = root.path().join("outside.json").display().to_string();
    for name in [
        "../outside.json",
        absolute.as_str(),
        "missing.json",
        "notes.txt",
        "",
    ] {
        assert_eq!(
            reason(&s, "maa_agent_diagnose", json!({"trace_file": name})),
            "trace_file_not_allowed",
            "{name}"
        );
    }
    let (found, v) = call(
        &s,
        "maa_agent_diagnose",
        json!({"trace_file": "daemon.json"}),
    );
    assert!(!found);
    let text = v.to_string();
    assert!(!text.contains(secret) && !text.contains("traces"), "{text}");

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.path().join("outside.json"), dir.join("link.json"))
            .unwrap();
        assert_eq!(
            reason(&s, "maa_agent_diagnose", json!({"trace_file": "link.json"})),
            "trace_file_not_allowed"
        );
    }
    let left: Vec<PathBuf> = std::fs::read_dir(root.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(left.len(), 2, "diagnosis writes no files: {left:?}");
}
