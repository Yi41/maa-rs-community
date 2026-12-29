//! P0-A / P0-B / P1 offline integration: Policy kernel, failure diagnosis summary,
//! redacted diagnostic bundle and default-off automation. Uses only the in-repo fixture
//! resource + MockController, no `vendor/` and no real device.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use maa_controller::{Controller, MockController};
use maa_core::CoreService;
use maa_ipc::server::{dispatch, ConnSession};
use maa_resource::{ClientVariant, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_types::policy::{GrantConditions, GrantRequest, GrantScope, PolicyBudget};
use serde_json::{json, Value};

const TEST_KEY: &str = "01234567890123456789012345678901";
const AI_KEY: &str = "abcdefghijklmnopqrstuvwxyz0123456789";

fn pattern_rgb(w: u32, h: u32, seed: u32) -> Vec<u8> {
    let mut s = seed.wrapping_mul(2654435761).wrapping_add(12345);
    let mut out = Vec::with_capacity((w * h * 3) as usize);
    for _ in 0..(w * h) {
        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        out.push(((s >> 24) as u8) | 0x20);
        out.push(((s >> 16) as u8) ^ 0x5A);
        out.push(((s >> 8) as u8).wrapping_add(0x33));
    }
    out
}

fn frame_with_patch(id: &str, rect: Rect, pat: &[u8]) -> Frame {
    let (w, h) = (1280u32, 720u32);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            rgba.push(((x * 3 + y) % 200 + 20) as u8);
            rgba.push(((x + y * 2) % 180 + 30) as u8);
            rgba.push(((x * 2 + y * 3) % 190 + 20) as u8);
            rgba.push(255);
        }
    }
    for y in 0..rect.h {
        for x in 0..rect.w {
            let src = ((y * rect.w + x) * 3) as usize;
            let dst = (((rect.y + y) as u32 * w + (rect.x + x) as u32) * 4) as usize;
            rgba[dst] = pat[src];
            rgba[dst + 1] = pat[src + 1];
            rgba[dst + 2] = pat[src + 2];
            rgba[dst + 3] = 255;
        }
    }
    Frame::new(id, w, h, rgba)
}

/// `failing=false`: StartUp -> Finish completes on matching frames.
/// `failing=true`: StartUp retries twice on unmatched frames and fails.
fn fixture_core(
    failing: bool,
) -> (
    Arc<CoreService>,
    Arc<MockController>,
    tempfile::TempDir,
    tempfile::TempDir,
) {
    let resource_tmp = tempfile::tempdir().unwrap();
    let root = resource_tmp.path().join("resource");
    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::create_dir_all(root.join("template")).unwrap();
    let pat_a = pattern_rgb(36, 24, 3);
    image::RgbImage::from_raw(36, 24, pat_a.clone())
        .unwrap()
        .save(root.join("template/a.png"))
        .unwrap();
    let tasks = if failing {
        r#"{
          "StartUp": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "maxTimes": 2}
        }"#
    } else {
        r#"{
          "StartUp": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["Finish"]},
          "Finish": {"algorithm": "MatchTemplate", "template":"a.png", "templThreshold":0.9, "action": "Stop"}
        }"#
    };
    std::fs::write(root.join("tasks/fixture.json"), tasks).unwrap();
    let ocr = root.join("PaddleOCR");
    std::fs::create_dir_all(ocr.join("det")).unwrap();
    std::fs::create_dir_all(ocr.join("rec")).unwrap();
    std::fs::write(ocr.join("det/inference.onnx"), b"x").unwrap();
    std::fs::write(ocr.join("det/version.txt"), "d\n").unwrap();
    std::fs::write(ocr.join("rec/inference.onnx"), b"x").unwrap();
    std::fs::write(ocr.join("rec/keys.txt"), "a\n").unwrap();
    std::fs::write(ocr.join("rec/version.txt"), "r\n").unwrap();
    std::fs::write(root.join("ocr_config.json"), "{}\n").unwrap();
    let report = maa_resource::validate(&root, ClientVariant::Cn, None);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let set = ResourceSet::load(&root, ClientVariant::Cn, None).unwrap();
    let rect_a = Rect::new(600, 300, 36, 24);
    let frames = if failing {
        vec![
            frame_with_patch("m1", Rect::new(0, 0, 0, 0), &[]),
            frame_with_patch("m2", Rect::new(0, 0, 0, 0), &[]),
        ]
    } else {
        vec![
            frame_with_patch("f1", rect_a, &pat_a),
            frame_with_patch("f2", rect_a, &pat_a),
            frame_with_patch("f3", rect_a, &pat_a),
        ]
    };
    let ctrl = Arc::new(MockController::new(frames));
    let state = tempfile::tempdir().unwrap();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(state.path().display().to_string());
    cfg.ocr.preload = false;
    let core = CoreService::new_with_controller(
        cfg,
        set,
        report,
        None,
        Some(ctrl.clone() as Arc<dyn Controller>),
    );
    (core, ctrl, resource_tmp, state)
}

fn read(
    core: &Arc<CoreService>,
    sess: &mut ConnSession,
    method: &str,
    p: Value,
) -> Result<Value, Value> {
    dispatch(core, sess, method, p)
        .0
        .map_err(|e| serde_json::to_value(e).unwrap())
}

/// Writer helper: GUI lease "test-lease" at epoch 1 with a unique command id.
fn write(
    core: &Arc<CoreService>,
    sess: &mut ConnSession,
    id: u64,
    method: &str,
    mut p: Value,
) -> Result<Value, Value> {
    p["_control"] = json!({"lease_id":"test-lease","epoch":1,"command_id":format!("pd-{id}")});
    dispatch(core, sess, method, p)
        .0
        .map_err(|e| serde_json::to_value(e).unwrap())
}

fn write_ok(
    core: &Arc<CoreService>,
    sess: &mut ConnSession,
    id: u64,
    method: &str,
    p: Value,
) -> Value {
    write(core, sess, id, method, p).unwrap_or_else(|e| panic!("{method} failed: {e}"))
}

fn reason(err: &Value) -> String {
    err["data"]["reason_code"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

fn connected_core(
    failing: bool,
) -> (
    Arc<CoreService>,
    Arc<MockController>,
    tempfile::TempDir,
    tempfile::TempDir,
) {
    let (core, ctrl, res, state) = fixture_core(failing);
    core.enable_control(TEST_KEY, None).unwrap();
    core.acquire(
        &json!({"owner":"gui","write_key":TEST_KEY}),
        "test-lease".into(),
    )
    .unwrap();
    let mut sess = ConnSession::default();
    write_ok(&core, &mut sess, 1, "core.connect", json!({}));
    (core, ctrl, res, state)
}

#[test]
fn default_policy_asks_and_grants_are_bounded_and_revocable() {
    let (core, _ctrl, _res, _state) = connected_core(false);
    let mut sess = ConnSession::default();

    let st = read(&core, &mut sess, "core.status", json!({})).unwrap();
    let caps = &st["policy"]["capabilities"];
    assert_eq!(caps["input:tap"], "ask");
    assert_eq!(caps["input:swipe"], "ask");
    assert_eq!(caps["config:write"], "ask");
    assert_eq!(caps["task:consuming"], "ask");
    assert_eq!(caps["read"], "auto_allow");
    assert_eq!(caps["capture"], "auto_allow");
    assert_eq!(st["automation"]["config"]["reconnect_enabled"], false);

    // Default ask: config:write requires explicit human approval.
    let err = write(
        &core,
        &mut sess,
        10,
        "config.patch",
        json!({"patch":{"log_level":"debug"}}),
    )
    .unwrap_err();
    assert_eq!(reason(&err), "policy_approval_required");

    // "once": exactly one admitted action, then the budget is exhausted (falls back to ask).
    let g1 = write_ok(
        &core,
        &mut sess,
        11,
        "policy.grant",
        json!({"capability":"config:write","subject":"gui","scope":"once"}),
    );
    assert_eq!(g1["budget"]["count"], 1);
    let ok = write_ok(
        &core,
        &mut sess,
        12,
        "config.patch",
        json!({"patch":{"log_level":"debug"}}),
    );
    assert_eq!(ok["log_level"], "debug");
    let err = write(
        &core,
        &mut sess,
        13,
        "config.patch",
        json!({"patch":{"log_level":"info"}}),
    )
    .unwrap_err();
    assert_eq!(reason(&err), "policy_budget_exhausted");
    write_ok(
        &core,
        &mut sess,
        14,
        "policy.revoke",
        json!({"grant_id": g1["id"]}),
    );

    // "session" budget=2: two actions admitted, the third falls back to ask; revoke is immediate.
    let g2 = write_ok(
        &core,
        &mut sess,
        15,
        "policy.grant",
        json!({"capability":"config:write","subject":"gui","scope":"session","budget":{"count":2,"daily_limit":2}}),
    );
    write_ok(
        &core,
        &mut sess,
        16,
        "config.patch",
        json!({"patch":{"log_level":"warn"}}),
    );
    write_ok(
        &core,
        &mut sess,
        17,
        "config.patch",
        json!({"patch":{"log_level":"info"}}),
    );
    let err = write(
        &core,
        &mut sess,
        18,
        "config.patch",
        json!({"patch":{"log_level":"debug"}}),
    )
    .unwrap_err();
    assert_eq!(reason(&err), "policy_budget_exhausted");
    write_ok(
        &core,
        &mut sess,
        19,
        "policy.revoke",
        json!({"grant_id": g2["id"]}),
    );
    let err = write(
        &core,
        &mut sess,
        20,
        "config.patch",
        json!({"patch":{"log_level":"trace"}}),
    )
    .unwrap_err();
    assert_eq!(reason(&err), "policy_approval_required");

    // "拒绝并记住" (auto_deny): effective immediately, revocable.
    let g3 = write_ok(
        &core,
        &mut sess,
        21,
        "policy.grant",
        json!({"capability":"config:write","subject":"gui","scope":"session","effect":"auto_deny"}),
    );
    assert_eq!(g3["effect"], "auto_deny");
    let err = write(
        &core,
        &mut sess,
        22,
        "config.patch",
        json!({"patch":{"log_level":"debug"}}),
    )
    .unwrap_err();
    assert_eq!(reason(&err), "policy_denied");
    write_ok(
        &core,
        &mut sess,
        23,
        "policy.revoke",
        json!({"grant_id": g3["id"]}),
    );
    let err = write(
        &core,
        &mut sess,
        24,
        "config.patch",
        json!({"patch":{"log_level":"debug"}}),
    )
    .unwrap_err();
    assert_eq!(reason(&err), "policy_approval_required");

    // Audit/status stay bounded, redacted and never echo write keys.
    let status = read(
        &core,
        &mut sess,
        "policy.status",
        json!({"audit_limit": 100}),
    )
    .unwrap();
    let text = status.to_string();
    assert!(!text.contains(TEST_KEY), "policy status leaked key");
    assert!(
        text.contains("\"decision\":\"denied\"") && text.contains("\"decision\":\"allowed\""),
        "{text}"
    );
    assert!(status["recent_audit"].as_array().unwrap().len() >= 6);
}

#[test]
fn idempotent_replay_does_not_consume_policy_budget_twice() {
    let (core, _ctrl, _res, _state) = connected_core(false);
    let mut sess = ConnSession::default();
    write_ok(
        &core,
        &mut sess,
        30,
        "policy.grant",
        json!({"capability":"config:write","subject":"gui","scope":"session","budget":{"count":1,"daily_limit":1}}),
    );
    let proof = |id: &str| json!({"lease_id":"test-lease","epoch":1,"command_id":id});
    let first = read(
        &core,
        &mut sess,
        "config.patch",
        json!({"patch":{"log_level":"debug"},"_control":proof("replay-1")}),
    )
    .unwrap();
    let replay = read(
        &core,
        &mut sess,
        "config.patch",
        json!({"patch":{"log_level":"debug"},"_control":proof("replay-1")}),
    )
    .unwrap();
    assert_eq!(first, replay);
    // Same command id with different params is a conflict, not a second grant.
    let conflict = read(
        &core,
        &mut sess,
        "config.patch",
        json!({"patch":{"log_level":"warn"},"_control":proof("replay-1")}),
    )
    .unwrap_err();
    assert_eq!(reason(&conflict), "command_id_conflict");
    // A new command id sees the single-use budget already consumed by the first call only.
    let next = read(
        &core,
        &mut sess,
        "config.patch",
        json!({"patch":{"log_level":"debug"},"_control":proof("replay-2")}),
    )
    .unwrap_err();
    let r = reason(&next);
    assert!(
        r == "policy_budget_exhausted" || r == "policy_approval_required",
        "{r} {next}"
    );
    let status = read(&core, &mut sess, "policy.status", json!({})).unwrap();
    let used = status["recent_audit"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["decision"] == "allowed" && a["capability"] == "config:write")
        .count();
    assert_eq!(used, 1, "replay must be admitted exactly once: {status}");
}

#[test]
fn ai_cannot_self_grant_and_kill_switch_revokes_ai_policy_grants() {
    let (core, ctrl, _res, _state) = fixture_core(false);
    core.enable_control(TEST_KEY, Some(AI_KEY)).unwrap();
    core.set_ai_policy(true, false).unwrap();
    let human = core
        .acquire(
            &json!({"owner":"gui","write_key":TEST_KEY}),
            "human-lease".into(),
        )
        .unwrap();
    let mut sess = ConnSession::default();
    let hp = |id: &str| json!({"lease_id": human["lease_id"], "epoch": human["epoch"], "command_id": id});
    read(
        &core,
        &mut sess,
        "core.connect",
        json!({"_control": hp("h1")}),
    )
    .unwrap();
    read(
        &core,
        &mut sess,
        "control.release",
        json!({"_control": hp("h2")}),
    )
    .unwrap();
    let ai = core
        .acquire(&json!({"owner":"ai","write_key":AI_KEY}), "ai-lease".into())
        .unwrap();
    let ap = |id: &str| json!({"lease_id": ai["lease_id"], "epoch": ai["epoch"], "command_id": id});

    // AI can never grant or revoke approvals for itself.
    let err = read(
        &core,
        &mut sess,
        "policy.grant",
        json!({"capability":"input:tap","subject":"ai","scope":"session","_control": ap("ai-grant")}),
    )
    .unwrap_err();
    assert_eq!(reason(&err), "write_denied");
    let err = read(
        &core,
        &mut sess,
        "policy.revoke",
        json!({"grant_id":"x","_control": ap("ai-revoke")}),
    )
    .unwrap_err();
    assert_eq!(reason(&err), "write_denied");

    // Direct input is enabled by the daemon flag, but Policy still asks for explicit approval.
    let err = read(
        &core,
        &mut sess,
        "input.tap",
        json!({"x":10,"y":10,"_control": ap("tap-0")}),
    )
    .unwrap_err();
    assert_eq!(reason(&err), "policy_approval_required");
    assert!(ctrl.clicks().is_empty());

    // Human explicitly grants one bounded AI tap.
    core.policy()
        .grant(
            GrantRequest {
                capability: "input:tap".into(),
                subject: "ai".into(),
                scope: GrantScope::Session,
                budget: PolicyBudget {
                    count: Some(1),
                    daily_limit: Some(1),
                    ..PolicyBudget::default()
                },
                conditions: GrantConditions::default(),
                reason: "test bounded AI approval".into(),
                ..GrantRequest::default()
            },
            "human",
            None,
        )
        .unwrap();
    let ok = read(
        &core,
        &mut sess,
        "input.tap",
        json!({"x":10,"y":10,"_control": ap("tap-1")}),
    )
    .unwrap();
    assert_eq!(ok["verification"], "unknown");
    assert_eq!(ctrl.clicks(), vec![(10.0, 10.0)]);
    let err = read(
        &core,
        &mut sess,
        "input.tap",
        json!({"x":11,"y":11,"_control": ap("tap-2")}),
    )
    .unwrap_err();
    assert_eq!(reason(&err), "policy_budget_exhausted");
    assert_eq!(ctrl.clicks().len(), 1);

    // Kill switch stops AI and revokes all AI grants immediately; nothing else is clicked.
    let k = read(&core, &mut sess, "control.kill_switch", json!({})).unwrap();
    assert_eq!(k["ai_lease_revoked"], true);
    let st = core.policy().status(100);
    assert!(st
        .grants
        .iter()
        .filter(|g| g.subject == "ai")
        .all(|g| g.revoked));
    let err = read(
        &core,
        &mut sess,
        "input.tap",
        json!({"x":12,"y":12,"_control": ap("tap-3")}),
    )
    .unwrap_err();
    let r = reason(&err);
    assert!(
        r == "stale_or_missing_lease" || r == "kill_switch_engaged",
        "{r} {err}"
    );
    assert_eq!(ctrl.clicks().len(), 1);
}

#[test]
fn automation_defaults_off_and_never_steals_leases() {
    let (core, ctrl, _res, _state) = connected_core(false);
    let mut sess = ConnSession::default();
    let st = read(&core, &mut sess, "automation.status", json!({})).unwrap();
    assert_eq!(st["config"]["reconnect_enabled"], false);
    assert_eq!(st["config"]["notifications_enabled"], false);
    assert_eq!(st["config"]["export_on_failure"], false);
    assert_eq!(st["config"]["schedules"].as_array().unwrap().len(), 0);
    assert_eq!(st["read_only_status_endpoint"], "not_implemented");

    // configure is a config:write; default policy asks first and nothing is persisted.
    let cfg = json!({"config":{
        "reconnect_enabled": false,
        "notifications_enabled": false,
        "schedules": [{"enabled": true, "time_utc": "08:00", "task_type": "StartUp"}]
    }});
    let err = write(&core, &mut sess, 40, "automation.configure", cfg.clone()).unwrap_err();
    assert_eq!(reason(&err), "policy_approval_required");

    write_ok(
        &core,
        &mut sess,
        41,
        "policy.grant",
        json!({"capability":"config:write","subject":"gui","scope":"session","budget":{"count":4,"daily_limit":4}}),
    );
    // Non-allowlisted task types and non-private webhooks are rejected before anything is persisted.
    let err = write(
        &core,
        &mut sess,
        42,
        "automation.configure",
        json!({"config":{"schedules":[{"enabled":true,"time_utc":"08:00","task_type":"Fight"}]}}),
    )
    .unwrap_err();
    let msg = err["message"].as_str().unwrap_or("");
    assert!(msg.contains("StartUp") && msg.contains("Award"), "{msg}");
    let err = write(
        &core,
        &mut sess,
        43,
        "automation.configure",
        json!({"config":{"webhook_url":"http://8.8.8.8/hook"}}),
    )
    .unwrap_err();
    let msg = err["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("loopback") || msg.contains("private") || msg.contains("localhost"),
        "{msg}"
    );
    assert_eq!(
        core.automation().status()["config"]["schedules"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    let saved = write_ok(&core, &mut sess, 44, "automation.configure", cfg);
    assert_eq!(saved["config"]["schedules"][0]["enabled"], true);
    let grants = core.policy().status(200).grants;
    for cap in ["task:start", "input:tap", "input:swipe"] {
        assert!(
            grants
                .iter()
                .any(|g| g.subject == "automation" && g.capability == cap && !g.revoked),
            "missing automation grant {cap}"
        );
    }

    // Human lease is held: the internal scheduler must not start, steal, or click anything.
    assert!(core.automation_start("StartUp").is_err());
    assert!(core.task_list().is_empty());
    assert!(ctrl.clicks().is_empty());

    // Default-off tick never starts a task on its own.
    core.automation_tick();
    core.automation_tick();
    assert!(core.task_list().is_empty());
    assert!(ctrl.clicks().is_empty());

    // Kill switch revokes automation grants and blocks the internal scheduler.
    core.kill_switch().unwrap();
    assert!(core
        .policy()
        .status(200)
        .grants
        .iter()
        .filter(|g| g.subject == "automation")
        .all(|g| g.revoked));
    assert!(core.automation_start("StartUp").is_err());
    assert!(ctrl.clicks().is_empty());
}

#[test]
fn trace_failure_summary_and_redacted_diagnostic_bundle() {
    let (core, _ctrl, _res, _state) = connected_core(true);
    let mut sess = ConnSession::default();
    core.push_log(
        "info",
        "test",
        format!("Bearer {TEST_KEY} token={TEST_KEY}"),
        json!({}),
    );
    let task = core
        .task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    assert_eq!(task.task_type, "StartUp");
    let run_id = core.task_start().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(10)));

    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed");
    let failure = &q["failure"];
    assert_eq!(failure["category"], "recognition_mismatch", "{failure}");
    assert_eq!(failure["first_failed_node"], "StartUp");
    assert!(failure["evidence"].as_str().unwrap().contains("score="));
    assert!(!failure["suggested_action"].as_str().unwrap().is_empty());
    assert!(failure["action_outcome"]
        .as_str()
        .unwrap()
        .contains("not_sent"));

    let trace_file = q["run_summary"]["trace_file"].as_str().unwrap().to_string();
    let before = std::fs::read(&trace_file).unwrap();

    let out_dir = core.state_dir().join("diagnostics").join("test-export");
    std::fs::create_dir_all(&out_dir).unwrap();
    let exported = read(
        &core,
        &mut sess,
        "diagnosis.export",
        json!({"run_id": run_id, "out": out_dir.display().to_string()}),
    )
    .unwrap();
    assert_eq!(exported["redacted"], true);
    assert_eq!(exported["screenshot_pixels_included"], false);
    assert!(exported["file_count"].as_u64().unwrap() >= 8);
    let dir = PathBuf::from(exported["bundle_dir"].as_str().unwrap());
    assert!(
        dir.starts_with(std::fs::canonicalize(&out_dir).unwrap()),
        "{}",
        dir.display()
    );
    for name in [
        "status.json",
        "trace.query.json",
        "diagnostic_summary.json",
        "policy_decisions.json",
        "resource_hashes.json",
        "schema.json",
        "trace.jsonl",
        "logs-summary.txt",
        "roi-evidence.json",
        "manifest.json",
        "README.txt",
    ] {
        assert!(dir.join(name).is_file(), "missing {name}");
    }
    let mut all_text = String::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let p = entry.unwrap().path();
        assert_ne!(
            p.extension().and_then(|s| s.to_str()),
            Some("png"),
            "bundle must not contain screenshot pixels"
        );
        if let Ok(text) = std::fs::read_to_string(&p) {
            all_text.push_str(&text);
        }
    }
    assert!(
        !all_text.contains(TEST_KEY) && !all_text.contains(AI_KEY),
        "secret leaked into diagnostic bundle"
    );
    assert!(all_text.contains("***"), "redaction marker missing");

    // Bundled trace.jsonl equals the trace.query rows for the same run (seq/node/reason order).
    let bundled: Vec<Value> = std::fs::read_to_string(dir.join("trace.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let queried = q["traces"].as_array().unwrap();
    assert_eq!(bundled.len(), queried.len());
    for (a, b) in bundled.iter().zip(queried.iter()) {
        assert_eq!(a["seq"], b["seq"]);
        assert_eq!(a["node"], b["node"]);
        assert_eq!(a["decision"]["reason_code"], b["decision"]["reason_code"]);
    }
    // The source trace file is never rewritten by export.
    assert_eq!(before, std::fs::read(&trace_file).unwrap());

    // Export outside state_dir/diagnostics is rejected without creating directories.
    let outside = tempfile::tempdir().unwrap();
    let outside_target = outside.path().join("escape");
    let err_out = read(
        &core,
        &mut sess,
        "diagnosis.export",
        json!({"run_id": run_id, "out": outside_target.display().to_string()}),
    )
    .unwrap_err();
    assert_eq!(err_out["message"], "diagnostic_output_outside_state_dir");
    assert!(!outside_target.exists());

    // Export for a missing run is a structured error, not an empty bundle.
    let err = read(
        &core,
        &mut sess,
        "diagnosis.export",
        json!({"run_id":"run-missing"}),
    )
    .unwrap_err();
    assert_eq!(err["message"], "run_not_found");
}

#[test]
fn infrast_preview_local_schedule_and_test_webhook_enforce_boundaries() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let (core, ctrl, _res, _state) = connected_core(false);
    let mut sess = ConnSession::default();

    // 1. `infrast.preview_shift` is strictly read-only: works without lease and issues zero clicks.
    let sched = json!({
        "title": "Test 243",
        "buildingType": 243,
        "plans": [{
            "name": "Morning",
            "drones": { "room": "manufacture", "index": 1, "enable": true, "order": "post" },
            "rooms": {
                "manufacture": [{ "operators": ["Amiya"] }],
                "dormitory": [{ "autofill": true }]
            }
        }]
    });
    let preview = read(
        &core,
        &mut sess,
        "infrast.preview_shift",
        json!({ "schedule": sched, "use_drones": true }),
    )
    .unwrap();
    assert_eq!(preview["ok"], true);
    assert_eq!(preview["read_only"], true);
    assert_eq!(preview["clicks_dispatched"], 0);
    assert_eq!(preview["layout"], "243");
    assert_eq!(preview["drone_plan"]["room_id"], "mfg_1");
    assert!(preview["protected_rooms"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "training_1"));
    assert!(ctrl.clicks().is_empty());

    // 2. Grant config:write for automation.configure / automation.test_webhook.
    write_ok(
        &core,
        &mut sess,
        101,
        "policy.grant",
        json!({"capability":"config:write","subject":"gui","scope":"session","budget":{"count":6,"daily_limit":6}}),
    );

    // 3. Configure local-time InfrastShift schedule -> grants bounded infrast:collect & exposes next_shift.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            let n = stream.read(&mut tmp).unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            let s = String::from_utf8_lossy(&buf);
            if let Some((head, body)) = s.split_once("\r\n\r\n") {
                let cl = head
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("Content-Length: ")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                if body.len() >= cl {
                    break;
                }
            }
        }
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        String::from_utf8_lossy(&buf).to_string()
    });
    let hook_url = format!("http://127.0.0.1:{port}/hook");
    let saved = write_ok(
        &core,
        &mut sess,
        102,
        "automation.configure",
        json!({
            "config": {
                "notifications_enabled": true,
                "webhook_url": hook_url,
                "schedules": [{
                    "id": "shift-1",
                    "enabled": true,
                    "time_utc": "00:00",
                    "time_local": "09:15",
                    "task_type": "InfrastShift",
                    "params": { "layout": "243" }
                }]
            }
        }),
    );
    assert_eq!(saved["next_shift"]["task_type"], "InfrastShift");
    assert_eq!(saved["next_shift"]["timezone"], "local");
    assert_eq!(saved["next_shift"]["trigger_time"], "09:15");
    assert!(core.policy().status(200).grants.iter().any(|g| {
        !g.revoked
            && g.subject == "automation"
            && g.capability == "infrast:collect"
            && g.conditions.allowed_task_types == vec!["InfrastShift".to_string()]
    }));

    // 4. `automation.test_webhook` rejects public hosts and succeeds on loopback listener.
    let bad = write(
        &core,
        &mut sess,
        103,
        "automation.test_webhook",
        json!({ "webhook_url": "http://8.8.8.8/hook" }),
    )
    .unwrap_err();
    assert!(
        bad["message"].as_str().unwrap_or("").contains("loopback")
            || bad["message"].as_str().unwrap_or("").contains("private"),
        "{bad}"
    );
    let ok = write_ok(&core, &mut sess, 104, "automation.test_webhook", json!({}));
    assert_eq!(ok["ok"], true);
    let req = srv.join().unwrap();
    assert!(req.contains("\"event\":\"webhook.test\""), "{req}");

    // 5. Kill switch revokes automation infrast:collect grant too.
    core.kill_switch().unwrap();
    assert!(core
        .policy()
        .status(200)
        .grants
        .iter()
        .filter(|g| g.subject == "automation")
        .all(|g| g.revoked));
    assert!(ctrl.clicks().is_empty());
}
