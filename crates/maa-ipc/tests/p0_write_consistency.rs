//! P0 write-consistency matrix (offline, MockController only): human lease rejection,
//! CoopGrant TTL/revoke/takeover/idempotency, stale epoch canonical code, hard redlines,
//! single DeviceWriteExecutor barrier/Unknown/kill/idempotency/concurrency, trace equality.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use maa_controller::{Controller, InputDispatchResult, MockController};
use maa_core::policy::PolicyStore;
use maa_core::{CoreService, DeviceWriteAction, DeviceWriteExecutor, DeviceWriteRequest};
use maa_ipc::server::{dispatch, ConnSession};
use maa_resource::{ClientVariant, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::frame::{Frame, FrameTimebase};
use maa_types::geometry::Rect;
use maa_types::policy::{GrantRequest, GrantScope, PolicyBudget, PolicyRequest};
use maa_types::task::{task_capability, task_policy_metadata};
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
    let frame = Frame::new(id, w, h, rgba);
    assert_eq!(frame.timebase, FrameTimebase::Monotonic);
    frame
}

fn fixture_core() -> (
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
    std::fs::write(
        root.join("tasks/fixture.json"),
        r#"{
          "StartUp": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["Finish"]},
          "Finish": {"algorithm": "MatchTemplate", "template":"a.png", "templThreshold":0.9, "action": "Stop"}
        }"#,
    )
    .unwrap();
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
    let ctrl = Arc::new(MockController::new(vec![
        frame_with_patch("f1", rect_a, &pat_a),
        frame_with_patch("f2", rect_a, &pat_a),
        frame_with_patch("f3", rect_a, &pat_a),
    ]));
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

fn proof_gui(command_id: &str) -> Value {
    json!({"lease_id":"test-lease","epoch":1,"command_id":command_id})
}

fn gui_write(
    core: &Arc<CoreService>,
    sess: &mut ConnSession,
    command_id: &str,
    method: &str,
    mut params: Value,
) -> Result<Value, Value> {
    params["_control"] = proof_gui(command_id);
    dispatch(core, sess, method, params)
        .0
        .map_err(|e| serde_json::to_value(e).unwrap())
}

fn gui_write_ok(
    core: &Arc<CoreService>,
    sess: &mut ConnSession,
    command_id: &str,
    method: &str,
    params: Value,
) -> Value {
    gui_write(core, sess, command_id, method, params)
        .unwrap_or_else(|e| panic!("{method} failed: {e}"))
}

fn raw_write(
    core: &Arc<CoreService>,
    sess: &mut ConnSession,
    method: &str,
    mut params: Value,
    control: Value,
) -> Result<Value, Value> {
    params["_control"] = control;
    dispatch(core, sess, method, params)
        .0
        .map_err(|e| serde_json::to_value(e).unwrap())
}

fn reason(err: &Value) -> String {
    err["data"]["reason_code"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

fn error_code(err: &Value) -> String {
    err["data"]["error_code"].as_str().unwrap_or("").to_string()
}

fn gui_core(
    direct: bool,
) -> (
    Arc<CoreService>,
    Arc<MockController>,
    tempfile::TempDir,
    tempfile::TempDir,
) {
    let (core, ctrl, res, state) = fixture_core();
    core.enable_control(TEST_KEY, Some(AI_KEY)).unwrap();
    core.set_ai_policy(direct, false).unwrap();
    core.acquire(
        &json!({"owner":"gui","write_key":TEST_KEY}),
        "test-lease".into(),
    )
    .unwrap();
    let mut sess = ConnSession::default();
    gui_write_ok(&core, &mut sess, "connect-1", "core.connect", json!({}));
    (core, ctrl, res, state)
}

fn grant_ai_tap(core: &Arc<CoreService>, sess: &mut ConnSession, id: &str, count: u64) {
    let g = gui_write_ok(
        core,
        sess,
        id,
        "policy.grant",
        json!({
            "capability":"input:tap",
            "subject":"ai",
            "scope":"session",
            "budget":{"count":count,"daily_limit":count}
        }),
    );
    assert_eq!(g["capability"], "input:tap");
}

fn coop_tap(
    core: &Arc<CoreService>,
    sess: &mut ConnSession,
    command_id: &str,
    coop_id: &str,
    epoch: u64,
    x: i64,
    y: i64,
) -> Result<Value, Value> {
    raw_write(
        core,
        sess,
        "input.tap",
        json!({"x":x,"y":y}),
        json!({
            "lease_id":"test-lease",
            "epoch":epoch,
            "command_id":command_id,
            "coop_grant":coop_id,
            "grantee":"ai"
        }),
    )
}

#[test]
fn human_lease_rejects_non_human_direct_write_without_queueing() {
    let (core, ctrl, _res, _state) = gui_core(true);
    let mut sess = ConnSession::default();
    grant_ai_tap(&core, &mut sess, "grant-ai", 2);

    // AI cannot acquire while human GUI holds the lease.
    let err = core
        .acquire(&json!({"owner":"ai","write_key":AI_KEY}), "ai-lease".into())
        .unwrap_err();
    assert_eq!(err, "lease_held");

    // A non-human direct write using a stale/non-matching lease is rejected immediately with
    // ERR_HUMAN_LEASE_ACTIVE (not queued behind the human holder).
    let err = raw_write(
        &core,
        &mut sess,
        "input.tap",
        json!({"x":640,"y":360}),
        json!({"lease_id":"ai-lease","epoch":1,"command_id":"ai-blocked-1"}),
    )
    .unwrap_err();
    assert_eq!(reason(&err), "ERR_HUMAN_LEASE_ACTIVE");
    assert_eq!(error_code(&err), "ERR_HUMAN_LEASE_ACTIVE");
    assert!(ctrl.clicks().is_empty(), "no tap may be dispatched");
    assert!(core.status().current_run.is_none());
    assert_eq!(core.status().queue.len(), 0);
}

#[test]
fn coop_grant_is_single_use_expiring_revocable_and_idempotent() {
    let (core, ctrl, _res, _state) = gui_core(true);
    let mut sess = ConnSession::default();
    grant_ai_tap(&core, &mut sess, "grant-ai", 10);

    // Invalid TTL > 30 minutes is rejected.
    let err = gui_write(
        &core,
        &mut sess,
        "coop-bad-ttl",
        "control.coop_grant",
        json!({"grantee":"ai","ttl_seconds":1801}),
    )
    .unwrap_err();
    assert_eq!(reason(&err), "invalid_coop_grant");

    let g = gui_write_ok(
        &core,
        &mut sess,
        "coop-create-1",
        "control.coop_grant",
        json!({
            "grantee":"ai",
            "allowed_caps":["input:tap"],
            "max_actions":1,
            "ttl_seconds":30
        }),
    );
    let coop_id = g["grant_id"].as_str().unwrap().to_string();
    assert_eq!(g["remaining"], 1);

    // One real dispatch consumes the grant.
    let r = coop_tap(&core, &mut sess, "coop-tap-1", &coop_id, 1, 640, 360).unwrap();
    assert_eq!(r["dispatch_status"], "accepted");
    assert_eq!(r["verification"], "unknown");
    assert_eq!(r["actor_kind"], "ai");
    assert_eq!(r["lease_holder"], "gui");
    assert_eq!(r["coop_grant_id"], coop_id);
    assert_eq!(ctrl.clicks().len(), 1);
    let st = dispatch(&core, &mut sess, "control.status", json!({}))
        .0
        .unwrap();
    assert!(st["coop_grant"].is_null(), "single-use grant is consumed");
    assert!(st["write_executor"]["recent"]
        .as_array()
        .unwrap()
        .iter()
        .any(|o| {
            o["actor_kind"] == "ai"
                && o["lease_holder"] == "gui"
                && o["command_id"] == "coop-tap-1"
                && o["policy_rule_id"].is_string()
                && o["used_count"].is_number()
                && o["remaining"].is_object()
        }));

    // Exact command_id replay returns the cached result without dispatching again or requiring
    // the already-consumed grant to remain active.
    let replay = coop_tap(&core, &mut sess, "coop-tap-1", &coop_id, 1, 640, 360).unwrap();
    assert_eq!(replay["dispatch_status"], "accepted");
    assert_eq!(ctrl.clicks().len(), 1);

    // Same command_id with a different payload is a conflict, never a second dispatch.
    let err = coop_tap(&core, &mut sess, "coop-tap-1", &coop_id, 1, 700, 360).unwrap_err();
    assert_eq!(reason(&err), "command_id_conflict");
    assert_eq!(error_code(&err), "ERR_COMMAND_ID_CONFLICT");
    assert_eq!(ctrl.clicks().len(), 1);

    // Expired CoopGrant is rejected.
    let g2 = gui_write_ok(
        &core,
        &mut sess,
        "coop-create-2",
        "control.coop_grant",
        json!({"grantee":"ai","allowed_caps":["input:tap"],"max_actions":1,"ttl_seconds":1}),
    );
    let coop2 = g2["grant_id"].as_str().unwrap().to_string();
    std::thread::sleep(Duration::from_millis(1200));
    let err = coop_tap(&core, &mut sess, "coop-tap-2", &coop2, 1, 640, 360).unwrap_err();
    assert_eq!(reason(&err), "coop_grant_expired_or_missing");
    assert_eq!(error_code(&err), "ERR_COOP_GRANT_INVALID");
    assert_eq!(ctrl.clicks().len(), 1);

    // Revoke (no lease needed) invalidates immediately.
    let g3 = gui_write_ok(
        &core,
        &mut sess,
        "coop-create-3",
        "control.coop_grant",
        json!({"grantee":"ai","allowed_caps":["input:tap"],"max_actions":1,"ttl_seconds":60}),
    );
    let coop3 = g3["grant_id"].as_str().unwrap().to_string();
    let revoked = dispatch(&core, &mut sess, "control.coop_revoke", json!({}))
        .0
        .unwrap();
    assert_eq!(revoked["revoked"], true);
    let err = coop_tap(&core, &mut sess, "coop-tap-3", &coop3, 1, 640, 360).unwrap_err();
    assert_eq!(reason(&err), "coop_grant_revoked");
    assert_eq!(error_code(&err), "ERR_COOP_GRANT_INVALID");
    assert_eq!(ctrl.clicks().len(), 1);

    // Human takeover / epoch rotation clears the grant as well.
    let g4 = gui_write_ok(
        &core,
        &mut sess,
        "coop-create-4",
        "control.coop_grant",
        json!({"grantee":"ai","allowed_caps":["input:tap"],"max_actions":1,"ttl_seconds":60}),
    );
    let coop4 = g4["grant_id"].as_str().unwrap().to_string();
    let lease = core
        .acquire(
            &json!({"owner":"cli","write_key":TEST_KEY,"expected_epoch":1}),
            "cli-lease".into(),
        )
        .unwrap();
    assert_eq!(lease["epoch"], 2);
    let st = dispatch(&core, &mut sess, "control.status", json!({}))
        .0
        .unwrap();
    assert!(st["coop_grant"].is_null());
    let err = coop_tap(&core, &mut sess, "coop-tap-4", &coop4, 1, 640, 360).unwrap_err();
    assert!(matches!(
        reason(&err).as_str(),
        "stale_or_missing_lease" | "ERR_HUMAN_LEASE_ACTIVE"
    ));
    assert_eq!(ctrl.clicks().len(), 1);
}

#[test]
fn old_epoch_replay_is_rejected_with_canonical_error_code() {
    let (core, _ctrl, _res, _state) = gui_core(false);
    let mut sess = ConnSession::default();
    let err = raw_write(
        &core,
        &mut sess,
        "task.append",
        json!({"type":"Award","params":{}}),
        json!({"lease_id":"test-lease","epoch":99,"command_id":"old-epoch-1"}),
    )
    .unwrap_err();
    assert_eq!(reason(&err), "stale_or_missing_lease");
    assert_eq!(error_code(&err), "ERR_STALE_EPOCH");
}

#[test]
fn policy_hard_redlines_cannot_be_auto_allowed() {
    let (core, _ctrl, _res, _state) = gui_core(false);
    let mut sess = ConnSession::default();
    // task:consuming grant is refused outright.
    let err = gui_write(
        &core,
        &mut sess,
        "grant-redline-1",
        "policy.grant",
        json!({"capability":"task:consuming","subject":"gui","scope":"once"}),
    )
    .unwrap_err();
    assert_eq!(reason(&err), "ERR_POLICY_DENY_HARD_REDLINE");
    assert_eq!(error_code(&err), "ERR_POLICY_DENY_HARD_REDLINE");
    // Unknown task types map to the consuming capability upstream.
    assert!(task_policy_metadata("Fight").is_none());
    assert_eq!(task_capability("Fight"), "task:consuming");
    assert_eq!(task_capability("Recruit"), "task:consuming");

    // Even a configured input:tap auto_allow grant cannot override a redline marker
    // (resource_kind or task_type).
    let state = tempfile::tempdir().unwrap();
    let policy = PolicyStore::load(&state.path().join("state"), true);
    let mut grant = GrantRequest {
        capability: "input:tap".into(),
        subject: "gui".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(5),
            daily_limit: Some(5),
            ..PolicyBudget::default()
        },
        ..GrantRequest::default()
    };
    grant.scope = GrantScope::Session;
    policy.grant(grant, "gui", None).unwrap();
    let req = PolicyRequest {
        capability: "input:tap".into(),
        actor: "gui".into(),
        source: "json_rpc".into(),
        resource_kind: Some("orundum".into()),
        ..PolicyRequest::default()
    };
    let (decision, ticket) = policy.reserve(&req, None).unwrap();
    assert!(!decision.allowed);
    assert_eq!(decision.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
    assert!(ticket.is_none());

    let req2 = PolicyRequest {
        capability: "input:tap".into(),
        actor: "gui".into(),
        source: "json_rpc".into(),
        task_type: Some("Recruit".into()),
        ..PolicyRequest::default()
    };
    let (decision2, _) = policy.reserve(&req2, None).unwrap();
    assert!(!decision2.allowed);
    assert_eq!(decision2.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");

    // Unclassified/empty capabilities fail closed.
    let req3 = PolicyRequest {
        capability: String::new(),
        actor: "gui".into(),
        source: "json_rpc".into(),
        ..PolicyRequest::default()
    };
    let (decision3, _) = policy.reserve(&req3, None).unwrap();
    assert!(!decision3.allowed);
    assert_eq!(decision3.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");

    // task:consuming can never be authorized, even with actor matching.
    let decision4 = policy.authorize(&PolicyRequest {
        capability: "task:consuming".into(),
        actor: "gui".into(),
        source: "task_engine".into(),
        task_type: Some("Fight".into()),
        ..PolicyRequest::default()
    });
    assert!(!decision4.allowed);
    assert_eq!(decision4.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
}

fn policy_request(capability: &str, version: u64) -> PolicyRequest {
    PolicyRequest {
        capability: capability.into(),
        actor: "gui".into(),
        source: "json_rpc".into(),
        actor_kind: Some("human_gui".into()),
        lease_holder: Some("gui".into()),
        epoch: Some(1),
        policy_version: Some(version),
        ..PolicyRequest::default()
    }
}

fn tap_request(
    capability: &str,
    command_id: &str,
    x: f64,
    y: f64,
    version: u64,
    cancel: Option<Arc<AtomicBool>>,
    run_barrier: Option<u64>,
) -> DeviceWriteRequest {
    DeviceWriteRequest {
        actor_kind: "human_gui".into(),
        lease_holder: "gui".into(),
        epoch: 1,
        command_id: command_id.into(),
        capability: capability.into(),
        action: DeviceWriteAction::Tap { x, y },
        policy: policy_request(capability, version),
        expected_policy_version: Some(version),
        cancel,
        run_barrier,
        coop_grant_id: None,
    }
}

#[test]
fn executor_stop_barrier_unknown_idempotency_and_kill_latch() {
    let state = tempfile::tempdir().unwrap();
    let policy = Arc::new(PolicyStore::load(&state.path().join("state"), true));
    let grant = GrantRequest {
        capability: "input:tap".into(),
        subject: "gui".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(10),
            daily_limit: Some(10),
            ..PolicyBudget::default()
        },
        ..GrantRequest::default()
    };
    policy.grant(grant, "gui", None).unwrap();
    let version = policy.version();
    let executor = Arc::new(DeviceWriteExecutor::new(policy.clone()));

    // Action crosses stop barrier while dispatched -> Unknown, never success, counted.
    let cancel = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let req = tap_request(
        "input:tap",
        "exec-cmd-1",
        100.0,
        120.0,
        version,
        Some(cancel.clone()),
        None,
    );
    let calls_cl = calls.clone();
    let cancel_cl = cancel.clone();
    let outcome = executor.execute_input(req.clone(), move |_| {
        calls_cl.fetch_add(1, Ordering::SeqCst);
        cancel_cl.store(true, Ordering::SeqCst);
        InputDispatchResult::accepted()
    });
    assert_eq!(outcome.status, maa_controller::InputDispatchStatus::Unknown);
    assert_eq!(outcome.reason_code, "action_outcome_unknown");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(executor.in_flight_unknown(), 1);
    // Unknown commits the reserved budget (not rolled back).
    assert_eq!(policy.status(1).grants[0].used_count, 1);

    // Idempotent replay of the Unknown command returns cached Unknown and never dispatches.
    let replay = executor.execute_input(req.clone(), |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        InputDispatchResult::accepted()
    });
    assert_eq!(replay.status, maa_controller::InputDispatchStatus::Unknown);
    assert!(replay.replayed);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Same command_id with a changed payload is a conflict and never dispatches.
    let mut conflict = req.clone();
    conflict.action = DeviceWriteAction::Tap { x: 200.0, y: 120.0 };
    let outcome = executor.execute_input(conflict, |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        InputDispatchResult::accepted()
    });
    assert_eq!(
        outcome.status,
        maa_controller::InputDispatchStatus::PermissionDenied
    );
    assert_eq!(outcome.reason_code, "command_id_conflict");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Stop barrier before dispatch -> Dropped, dispatch closure never invoked.
    let barrier = executor.stop_generation();
    executor.request_stop_barrier();
    let req2 = tap_request(
        "input:tap",
        "exec-cmd-2",
        100.0,
        120.0,
        version,
        None,
        Some(barrier),
    );
    let outcome = executor.execute_input(req2, |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        InputDispatchResult::accepted()
    });
    assert_eq!(outcome.status, maa_controller::InputDispatchStatus::Dropped);
    assert_eq!(outcome.reason_code, "stop_barrier");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Kill latch rejects all subsequent writes; no second dispatch.
    executor.latch_kill();
    assert!(executor.is_killed());
    let req3 = tap_request("input:tap", "exec-cmd-3", 100.0, 120.0, version, None, None);
    let outcome = executor.execute_input(req3, |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        InputDispatchResult::accepted()
    });
    assert_eq!(
        outcome.status,
        maa_controller::InputDispatchStatus::PermissionDenied
    );
    assert_eq!(outcome.reason_code, "kill_switch_engaged");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let snap = executor.snapshot();
    assert_eq!(snap["kill_switch_latched"], true);
    assert_eq!(snap["in_flight_unknown"], 1);
}

#[test]
fn concurrent_twenty_writes_never_overspend_budget_three() {
    let state = tempfile::tempdir().unwrap();
    let policy = Arc::new(PolicyStore::load(&state.path().join("state"), true));
    let grant = GrantRequest {
        capability: "input:tap".into(),
        subject: "gui".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(3),
            daily_limit: Some(3),
            ..PolicyBudget::default()
        },
        ..GrantRequest::default()
    };
    policy.grant(grant, "gui", None).unwrap();
    let version = policy.version();
    let executor = Arc::new(DeviceWriteExecutor::new(policy.clone()));
    let dispatch_calls = Arc::new(AtomicUsize::new(0));
    let barrier = Arc::new(Barrier::new(20));
    let mut handles = Vec::new();
    for i in 0..20u64 {
        let executor = executor.clone();
        let dispatch_calls = dispatch_calls.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let req = tap_request(
                "input:tap",
                &format!("concurrent-{i}"),
                100.0 + i as f64,
                120.0,
                version,
                None,
                None,
            );
            barrier.wait();
            executor.execute_input(req, |_| {
                dispatch_calls.fetch_add(1, Ordering::SeqCst);
                InputDispatchResult::accepted()
            })
        }));
    }
    let mut accepted = 0;
    let mut denied_budget = 0;
    for h in handles {
        let outcome = h.join().unwrap();
        match outcome.status {
            maa_controller::InputDispatchStatus::Accepted => accepted += 1,
            maa_controller::InputDispatchStatus::PermissionDenied
                if outcome.reason_code == "policy_budget_exhausted" =>
            {
                denied_budget += 1;
            }
            other => panic!(
                "unexpected outcome {other:?} reason {}",
                outcome.reason_code
            ),
        }
    }
    assert_eq!(accepted, 3);
    assert_eq!(denied_budget, 17);
    assert_eq!(dispatch_calls.load(Ordering::SeqCst), 3);
    assert_eq!(policy.status(1).grants[0].used_count, 3);
}

#[test]
fn trace_jsonl_matches_trace_query_after_surface_writes() {
    let (core, ctrl, _res, _state) = gui_core(false);
    let mut sess = ConnSession::default();
    // StartUp under the safe task engine path uses RecordingSurface/DeviceWriteExecutor.
    let _ = gui_write_ok(
        &core,
        &mut sess,
        "append-1",
        "task.append",
        json!({"type":"StartUp","params":{"start_game_enabled":false}}),
    );
    let started = gui_write_ok(&core, &mut sess, "start-1", "task.start", json!({}));
    let run_id = started["run_id"].as_str().unwrap().to_string();
    assert!(
        core.wait_for_run_finish(&run_id, Duration::from_secs(10)),
        "run did not finish"
    );
    assert_eq!(ctrl.clicks().len(), 1, "StartUp ClickSelf dispatched once");
    let q = dispatch(
        &core,
        &mut sess,
        "trace.query",
        json!({"run_id": run_id, "limit": 2000}),
    )
    .0
    .unwrap();
    let file = q["run_summary"]["trace_file"].as_str().expect("trace_file");
    let disk: Vec<Value> = std::fs::read_to_string(file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let mem = q["traces"].as_array().unwrap().clone();
    assert!(!mem.is_empty());
    assert_eq!(disk.len(), mem.len());
    for (d, m) in disk.iter().zip(mem.iter()) {
        assert_eq!(d["seq"], m["seq"]);
        assert_eq!(d["node"], m["node"]);
        assert_eq!(d["decision"]["outcome"], m["decision"]["outcome"]);
        assert_eq!(
            d["action"]["dispatch_status"],
            m["action"]["dispatch_status"]
        );
        assert_eq!(
            d["stages"]["dispatch_status"],
            m["stages"]["dispatch_status"]
        );
    }
    // StartUp click trace must record dispatch_status=accepted through the Surface dispatcher.
    assert!(mem.iter().any(|t| t["action"]["kind"] == "ClickSelf"
        && t["action"]["dispatch_status"] == "accepted"
        && t["stages"]["dispatch_status"] == "accepted"));
    // Ensure fixtures stay referenced (path is tempdir; exists while in test).
    let _ = PathBuf::from(file);
}

#[test]
fn unknown_dispatch_commits_budget_conservatively_and_never_redispatches() {
    let state = tempfile::tempdir().unwrap();
    let policy = Arc::new(PolicyStore::load(&state.path().join("state"), true));
    let grant = GrantRequest {
        capability: "input:tap".into(),
        subject: "gui".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(2),
            daily_limit: Some(2),
            ..PolicyBudget::default()
        },
        ..GrantRequest::default()
    };
    policy.grant(grant, "gui", None).unwrap();
    let version = policy.version();
    let executor = Arc::new(DeviceWriteExecutor::new(policy.clone()));
    let calls = Arc::new(AtomicUsize::new(0));
    let req = tap_request(
        "input:tap",
        "unknown-budget-1",
        100.0,
        120.0,
        version,
        None,
        None,
    );
    let calls_cl = calls.clone();
    let outcome = executor.execute_input(req.clone(), move |_| {
        calls_cl.fetch_add(1, Ordering::SeqCst);
        InputDispatchResult::unknown("adb_input_tap_timeout_after_spawn: 2500ms")
    });
    assert_eq!(outcome.status, maa_controller::InputDispatchStatus::Unknown);
    assert_eq!(outcome.reason_code, "dispatch_unknown");
    assert!(!outcome.replayed);
    assert_eq!(outcome.used_count, Some(1));
    assert_eq!(outcome.remaining.as_ref().unwrap().count, Some(1));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(policy.status(1).grants[0].used_count, 1);
    assert_eq!(executor.in_flight_unknown(), 1);

    // Replay of an Unknown command only reads the cached outcome and never invokes InputSink.
    let replay = executor.execute_input(req, |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        InputDispatchResult::accepted()
    });
    assert!(replay.replayed);
    assert_eq!(replay.status, maa_controller::InputDispatchStatus::Unknown);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(policy.status(1).grants[0].used_count, 1);
}

#[test]
fn dropped_dispatch_rolls_back_reservation_budget() {
    let state = tempfile::tempdir().unwrap();
    let policy = Arc::new(PolicyStore::load(&state.path().join("state"), true));
    let grant = GrantRequest {
        capability: "input:tap".into(),
        subject: "gui".into(),
        scope: GrantScope::Session,
        budget: PolicyBudget {
            count: Some(2),
            daily_limit: Some(2),
            ..PolicyBudget::default()
        },
        ..GrantRequest::default()
    };
    policy.grant(grant, "gui", None).unwrap();
    let version = policy.version();
    let executor = Arc::new(DeviceWriteExecutor::new(policy.clone()));
    let req = tap_request(
        "input:tap",
        "dropped-budget-1",
        100.0,
        120.0,
        version,
        None,
        None,
    );
    let outcome = executor.execute_input(req, |_| InputDispatchResult::dropped("not_connected"));
    assert_eq!(outcome.status, maa_controller::InputDispatchStatus::Dropped);
    assert_eq!(outcome.reason_code, "dispatch_dropped");
    assert_eq!(outcome.used_count, Some(0));
    assert_eq!(outcome.remaining.as_ref().unwrap().count, Some(2));
    assert_eq!(policy.status(1).grants[0].used_count, 0);
    assert_eq!(executor.in_flight_unknown(), 0);

    let req2 = tap_request(
        "input:tap",
        "dropped-budget-2",
        100.0,
        120.0,
        version,
        None,
        None,
    );
    let outcome2 = executor.execute_input(req2, |_| InputDispatchResult::accepted());
    assert_eq!(
        outcome2.status,
        maa_controller::InputDispatchStatus::Accepted
    );
    assert_eq!(outcome2.used_count, Some(1));
    assert_eq!(outcome2.remaining.as_ref().unwrap().count, Some(1));
    assert_eq!(policy.status(1).grants[0].used_count, 1);
}

#[test]
fn coop_grant_is_not_consumed_on_dropped_but_is_consumed_on_unknown() {
    let (core, ctrl, _res, _state) = gui_core(true);
    let mut sess = ConnSession::default();
    grant_ai_tap(&core, &mut sess, "grant-ai", 10);

    // Dropped: the action never reached the input sink, so the grant remains available.
    ctrl.set_fail_click(true);
    ctrl.set_fail_click_reason_code(None);
    let g1 = gui_write_ok(
        &core,
        &mut sess,
        "coop-dropped-create",
        "control.coop_grant",
        json!({"grantee":"ai","allowed_caps":["input:tap"],"max_actions":1,"ttl_seconds":60}),
    );
    let coop1 = g1["grant_id"].as_str().unwrap().to_string();
    let err = coop_tap(&core, &mut sess, "coop-dropped-1", &coop1, 1, 640, 360).unwrap_err();
    assert!(!err.is_null());
    assert!(ctrl.clicks().is_empty());
    let st = dispatch(&core, &mut sess, "control.status", json!({}))
        .0
        .unwrap();
    assert_eq!(st["coop_grant"]["grant_id"], coop1.as_str());
    assert_eq!(st["coop_grant"]["remaining"], 1);

    // The same grant still works on a later dispatch after the transient failure.
    ctrl.set_fail_click(false);
    ctrl.set_fail_click_reason_code(None);
    let ok = coop_tap(&core, &mut sess, "coop-dropped-2", &coop1, 1, 640, 360).unwrap();
    assert_eq!(ok["dispatch_status"], "accepted");
    assert_eq!(ctrl.clicks().len(), 1);
    let st = dispatch(&core, &mut sess, "control.status", json!({}))
        .0
        .unwrap();
    assert!(st["coop_grant"].is_null());

    // Unknown: the action may have reached the sink, so the grant is conservatively consumed.
    ctrl.set_fail_click(true);
    ctrl.set_fail_click_reason_code(Some("action_outcome_unknown"));
    let g2 = gui_write_ok(
        &core,
        &mut sess,
        "coop-unknown-create",
        "control.coop_grant",
        json!({"grantee":"ai","allowed_caps":["input:tap"],"max_actions":1,"ttl_seconds":60}),
    );
    let coop2 = g2["grant_id"].as_str().unwrap().to_string();
    let r2 = coop_tap(&core, &mut sess, "coop-unknown-1", &coop2, 1, 640, 360).unwrap();
    assert_eq!(r2["dispatch_status"], "unknown");
    assert_eq!(r2["coop_grant_id"], coop2);
    assert_eq!(ctrl.clicks().len(), 1);
    let st = dispatch(&core, &mut sess, "control.status", json!({}))
        .0
        .unwrap();
    assert!(st["coop_grant"].is_null(), "Unknown must consume the grant");
    assert!(st["write_executor"]["in_flight_unknown"].as_u64().unwrap() >= 1);
}
