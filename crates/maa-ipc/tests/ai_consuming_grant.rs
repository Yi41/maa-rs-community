//! ADR-008 experimental AI-consuming grant path (offline).
//! Default off: a human CLI cannot mint an AI-lease-bound grant. With the daemon start flag:
//! human CLI signs a short-TTL grant bound to the active AI lease/epoch without rotating it;
//! AI cannot self-grant; stale epoch/human takeover, budget exhaustion and kill switch fail closed.

use std::sync::Arc;

use maa_controller::{Controller, MockController};
use maa_core::CoreService;
use maa_ipc::server::{dispatch, ConnSession};
use maa_resource::{ClientVariant, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::policy::PolicyRequest;
use serde_json::{json, Value};

const HUMAN_KEY: &str = "01234567890123456789012345678901";
const AI_KEY: &str = "abcdefghijklmnopqrstuvwxyz0123456789";

fn fixture_core() -> (Arc<CoreService>, tempfile::TempDir, tempfile::TempDir) {
    let resource_tmp = tempfile::tempdir().unwrap();
    let root = resource_tmp.path().join("resource");
    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::create_dir_all(root.join("template")).unwrap();
    let img = image::RgbImage::from_raw(4, 4, vec![128u8; 4 * 4 * 3]).unwrap();
    img.save(root.join("template/a.png")).unwrap();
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
    let ctrl = Arc::new(MockController::new(vec![]));
    let state = tempfile::tempdir().unwrap();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(state.path().display().to_string());
    cfg.ocr.preload = false;
    let core =
        CoreService::new_with_controller(cfg, set, report, None, Some(ctrl as Arc<dyn Controller>));
    core.enable_control(HUMAN_KEY, Some(AI_KEY)).unwrap();
    core.set_ai_policy(false, false).unwrap();
    (core, resource_tmp, state)
}

fn raw(
    core: &Arc<CoreService>,
    method: &str,
    mut params: Value,
    control: Value,
) -> Result<Value, Value> {
    let mut sess = ConnSession::default();
    params["_control"] = control;
    dispatch(core, &mut sess, method, params)
        .0
        .map_err(|e| serde_json::to_value(e).unwrap())
}

const TEST_PLAN: &str = "plan-hash-test";

fn grant_request(subject: &str, count: u64) -> Value {
    json!({
        "capability": "fight:start",
        "subject": subject,
        "scope": "time_window",
        "ttl_seconds": 300,
        "budget": {"count": count},
        "conditions": {"allowed_task_types": ["FightStart"]},
        "plan_id": TEST_PLAN,
        "plan_hash": TEST_PLAN,
        "stage": "1-7",
        "sanity_cost": 6,
        "sanity_floor": 20,
        "reason": "ai_consuming_grant test"
    })
}

fn record_cp(core: &Arc<CoreService>, epoch: u64, run_id: &str, current: u32) {
    core.policy().record_sanity_checkpoint(
        &format!("cp-{run_id}"),
        TEST_PLAN,
        TEST_PLAN,
        current,
        "ai",
        epoch,
    );
}

fn human_ai_proof(epoch: u64, command: &str) -> Value {
    json!({"epoch": epoch, "human_write_key": HUMAN_KEY, "command_id": command})
}

fn ai_request(epoch: u64) -> PolicyRequest {
    ai_request_for_run(epoch, "run-1", 1)
}

fn ai_request_for_run(epoch: u64, run_id: &str, task_id: i32) -> PolicyRequest {
    PolicyRequest {
        capability: "fight:start".into(),
        actor: "ai".into(),
        source: "task_engine".into(),
        run_id: Some(run_id.into()),
        task_id: Some(task_id),
        task_type: Some("FightStart".into()),
        resource_kind: Some("fight_run".into()),
        fight_phase: Some("start".into()),
        plan_id: Some(TEST_PLAN.into()),
        plan_hash: Some(TEST_PLAN.into()),
        stage: Some("1-7".into()),
        sanity_cost: Some(6),
        sanity_floor: Some(20),
        sanity_current: Some(30),
        checkpoint_run_id: Some(format!("cp-{run_id}")),
        lease_holder: Some("ai".into()),
        epoch: Some(epoch),
        ..PolicyRequest::default()
    }
}

#[test]
fn default_off_rejects_human_grant_under_active_ai_lease() {
    let (core, _res, _state) = fixture_core();
    let ai = core
        .acquire(&json!({"owner":"ai","write_key":AI_KEY}), "ai-lease".into())
        .unwrap();
    assert_eq!(ai["epoch"], 1);
    assert_eq!(core.control_status().unwrap()["allow_ai_consuming"], false);

    let err = raw(
        &core,
        "policy.grant",
        grant_request("ai", 1),
        human_ai_proof(1, "g-default-off"),
    )
    .unwrap_err();
    let reason = err["data"]["reason_code"].as_str().unwrap_or("");
    assert!(
        matches!(reason, "stale_or_missing_lease" | "write_denied"),
        "{err}"
    );
    assert!(core.policy().status(10).grants.is_empty());
}

#[test]
fn experimental_human_grant_binds_ai_lease_epoch_and_single_use() {
    let (core, _res, _state) = fixture_core();
    core.set_ai_consuming_policy(true).unwrap();
    let ai = core
        .acquire(&json!({"owner":"ai","write_key":AI_KEY}), "ai-lease".into())
        .unwrap();
    let epoch = ai["epoch"].as_u64().unwrap();
    assert_eq!(core.control_status().unwrap()["allow_ai_consuming"], true);

    // AI cannot self-grant even with the experiment on.
    let err = raw(
        &core,
        "policy.grant",
        grant_request("ai", 1),
        json!({"lease_id": ai["lease_id"], "epoch": epoch, "command_id": "ai-self"}),
    )
    .unwrap_err();
    assert_eq!(err["data"]["reason_code"], "write_denied");
    assert!(core.policy().status(10).grants.is_empty());

    // Wrong human key / wrong subject / stale epoch are rejected.
    let err = raw(
        &core,
        "policy.grant",
        grant_request("ai", 1),
        json!({"epoch": epoch, "human_write_key": AI_KEY, "command_id": "wrong-key"}),
    )
    .unwrap_err();
    assert!(err["data"]["reason_code"].is_string());
    let err = raw(
        &core,
        "policy.grant",
        grant_request("human", 1),
        human_ai_proof(epoch, "wrong-subject"),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("subject=ai"),
        "subject mismatch must be rejected: {err}"
    );
    assert!(core.policy().status(10).grants.is_empty());

    // Human CLI signs a single-use grant under the active AI lease without rotating it.
    let g = raw(
        &core,
        "policy.grant",
        grant_request("ai", 1),
        human_ai_proof(epoch, "human-grant-1"),
    )
    .unwrap();
    let gid = g["id"].as_str().unwrap().to_string();
    assert_eq!(g["authorized_by"], "cli");
    assert_eq!(g["subject"], "ai");
    assert_eq!(g["lease_holder"], "ai");
    assert_eq!(g["epoch"], epoch);
    let st = core.policy().status(10);
    assert_eq!(st.grants.len(), 1);
    assert_eq!(core.control_status().unwrap()["epoch"], epoch);

    // Bound to actor ai + lease holder ai + current epoch and charged once per task run.
    // A grant+run permits at most one effective phase=start; repeated starts inside the same
    // run are denied (even with another task_id) instead of being treated as covered clicks.
    record_cp(&core, epoch, "run-1", 30);
    let d1 = core
        .policy()
        .authorize(&ai_request_for_run(epoch, "run-1", 1));
    assert!(d1.allowed, "{}", d1.reason_code);
    assert_eq!(d1.grant_id.as_deref(), Some(gid.as_str()));
    assert_eq!(d1.used_count, Some(1));
    for click in 0..3 {
        let mut same = ai_request_for_run(epoch, "run-1", 1 + click);
        same.fight_phase = Some("prepare".into());
        let prep = core.policy().authorize(&same);
        assert!(
            prep.allowed,
            "same-run prepare {click} must stay allowed: {}",
            prep.reason_code
        );
        let dup = core
            .policy()
            .authorize(&ai_request_for_run(epoch, "run-1", 1 + click));
        assert!(
            !dup.allowed,
            "same-run second phase=start {click} must be denied"
        );
        assert_eq!(dup.reason_code, "fight_run_already_started");
        assert_eq!(dup.grant_id.as_deref(), Some(gid.as_str()));
        assert_eq!(
            dup.used_count,
            Some(1),
            "denied start must not charge count again"
        );
    }
    let st_after = core.policy().status(10);
    let row = st_after.grants.iter().find(|g| g.id == gid).unwrap();
    assert_eq!(row.used_count, 1, "one run = one committed count");
    assert_eq!(st_after.remaining[&gid].count, Some(0));
    // A second run is a second run authorization and must be refused with count=1.
    record_cp(&core, epoch, "run-2", 30);
    let d2 = core
        .policy()
        .authorize(&ai_request_for_run(epoch, "run-2", 2));
    assert!(!d2.allowed, "second run must be refused");
    assert_eq!(d2.reason_code, "policy_budget_exhausted");

    // Missing run/task binding fails closed for AI-bound consuming grants.
    let mut unbound = ai_request(epoch);
    unbound.run_id = None;
    unbound.task_id = None;
    let d_unbound = core.policy().authorize(&unbound);
    assert!(!d_unbound.allowed);
    assert_eq!(d_unbound.reason_code, "policy_condition_failed");

    // A fresh grant can be revoked by the human CLI under the same AI lease.
    let g2 = raw(
        &core,
        "policy.grant",
        grant_request("ai", 1),
        human_ai_proof(epoch, "human-grant-2"),
    )
    .unwrap();
    let gid2 = g2["id"].as_str().unwrap();
    let revoked = raw(
        &core,
        "policy.revoke",
        json!({"grant_id": gid2}),
        human_ai_proof(epoch, "human-revoke-2"),
    )
    .unwrap();
    assert_eq!(revoked["revoked"], true);
    assert!(
        !core
            .policy()
            .authorize(&ai_request_for_run(epoch, "run-revoked", 9))
            .allowed
    );
    let g2_row = core
        .policy()
        .status(10)
        .grants
        .into_iter()
        .find(|g| g.id == gid2)
        .unwrap();
    assert!(g2_row.revoked, "revoked grant must not remain active");
}

#[test]
fn revoking_mid_run_grant_invalidates_following_clicks() {
    let (core, _res, _state) = fixture_core();
    core.set_ai_consuming_policy(true).unwrap();
    let ai = core
        .acquire(&json!({"owner":"ai","write_key":AI_KEY}), "ai-lease".into())
        .unwrap();
    let epoch = ai["epoch"].as_u64().unwrap();
    let g = raw(
        &core,
        "policy.grant",
        grant_request("ai", 1),
        human_ai_proof(epoch, "mid-run-grant"),
    )
    .unwrap();
    let gid = g["id"].as_str().unwrap().to_string();
    record_cp(&core, epoch, "run-mid", 30);
    assert!(
        core.policy()
            .authorize(&ai_request_for_run(epoch, "run-mid", 3))
            .allowed
    );
    raw(
        &core,
        "policy.revoke",
        json!({"grant_id": gid}),
        human_ai_proof(epoch, "mid-run-revoke"),
    )
    .unwrap();
    let after = core
        .policy()
        .authorize(&ai_request_for_run(epoch, "run-mid", 3));
    assert!(
        !after.allowed,
        "revoked grant must stop remaining clicks in the same run"
    );
    assert_eq!(after.reason_code, "policy_approval_required");
}

#[test]
fn human_priority_takeover_rotates_epoch_and_invalidates_ai_grant() {
    let (core, _res, _state) = fixture_core();
    core.set_ai_consuming_policy(true).unwrap();
    let ai = core
        .acquire(&json!({"owner":"ai","write_key":AI_KEY}), "ai-lease".into())
        .unwrap();
    let epoch = ai["epoch"].as_u64().unwrap();
    raw(
        &core,
        "policy.grant",
        grant_request("ai", 1),
        human_ai_proof(epoch, "grant-before-takeover"),
    )
    .unwrap();

    // Independent multi-run opt-in is off: count > 1 is rejected even with consuming enabled.
    let over = raw(
        &core,
        "policy.grant",
        grant_request("ai", 2),
        human_ai_proof(epoch, "grant-over-budget"),
    )
    .unwrap_err();
    assert!(over.to_string().contains("multi_run_disabled"), "{over}");
    // Human takes over with expected_epoch: human wins, epoch rotates and clears AI lease.
    let human = core
        .acquire(
            &json!({"owner":"cli","write_key":HUMAN_KEY,"expected_epoch":epoch}),
            "human-lease".into(),
        )
        .unwrap();
    assert_eq!(human["epoch"], epoch + 1);
    let err = core
        .acquire(
            &json!({"owner":"ai","write_key":AI_KEY}),
            "ai-lease-2".into(),
        )
        .unwrap_err();
    assert_eq!(err, "lease_held", "human active lease always wins");

    // Human releases, AI acquires a new epoch; the old AI-bound grant is unusable.
    raw(
        &core,
        "control.release",
        json!({}),
        json!({"lease_id": human["lease_id"], "epoch": human["epoch"], "command_id": "human-release"}),
    )
    .unwrap();
    let ai2 = core
        .acquire(
            &json!({"owner":"ai","write_key":AI_KEY}),
            "ai-lease-2".into(),
        )
        .unwrap();
    assert_eq!(ai2["epoch"], epoch + 2);
    let d = core
        .policy()
        .authorize(&ai_request(ai2["epoch"].as_u64().unwrap()));
    assert!(
        !d.allowed,
        "old-epoch grant must not match the new AI lease"
    );
}

#[test]
fn kill_switch_invalidates_ai_grant_and_refuses_ai_lease() {
    let (core, _res, _state) = fixture_core();
    core.set_ai_consuming_policy(true).unwrap();
    let ai = core
        .acquire(&json!({"owner":"ai","write_key":AI_KEY}), "ai-lease".into())
        .unwrap();
    let epoch = ai["epoch"].as_u64().unwrap();
    raw(
        &core,
        "policy.grant",
        grant_request("ai", 1),
        human_ai_proof(epoch, "grant-before-kill"),
    )
    .unwrap();
    record_cp(&core, epoch, "run-1", 30);
    assert!(core.policy().authorize(&ai_request(epoch)).allowed);

    let killed = core.kill_switch().unwrap();
    assert_eq!(killed["kill_switch"], true);
    assert!(!core.policy().authorize(&ai_request(epoch)).allowed);
    let err = core
        .acquire(
            &json!({"owner":"ai","write_key":AI_KEY}),
            "ai-lease-2".into(),
        )
        .unwrap_err();
    assert_eq!(err, "kill_switch_engaged");
    assert_eq!(core.control_status().unwrap()["allow_ai_consuming"], false);
}

#[test]
fn multi_run_grant_rpc_requires_independent_flag_metadata_and_bounds_runs() {
    let (core, _res, _state) = fixture_core();
    core.set_ai_consuming_policy(true).unwrap();
    core.set_ai_multi_run_policy(true).unwrap();
    let ai = core
        .acquire(&json!({"owner":"ai","write_key":AI_KEY}), "ai-lease".into())
        .unwrap();
    let epoch = ai["epoch"].as_u64().unwrap();
    assert_eq!(core.control_status().unwrap()["allow_ai_multi_run"], true);

    // A multi-run grant needs explicit plan/stage/cost/floor metadata.
    let mut missing = grant_request("ai", 2);
    missing.as_object_mut().unwrap().remove("plan_hash");
    let missing = raw(
        &core,
        "policy.grant",
        missing,
        human_ai_proof(epoch, "grant-missing-meta"),
    )
    .unwrap_err();
    assert!(
        missing.to_string().contains("multi_run_metadata_required"),
        "{missing}"
    );
    let mut too_many = grant_request("ai", 2);
    too_many["budget"]["count"] = json!(6);
    too_many["max_runs"] = json!(6);
    let err = raw(
        &core,
        "policy.grant",
        too_many,
        human_ai_proof(epoch, "grant-too-many"),
    )
    .unwrap_err();
    assert!(err.to_string().contains("invalid_budget"), "{err}");

    // AI cannot self-grant multi-run either.
    let mut multi = grant_request("ai", 2);
    multi["max_runs"] = json!(2);
    let self_grant = raw(
        &core,
        "policy.grant",
        multi.clone(),
        json!({"lease_id": ai["lease_id"], "epoch": epoch, "command_id": "ai-self-multi"}),
    )
    .unwrap_err();
    assert_eq!(self_grant["data"]["reason_code"], "write_denied");

    let signed = raw(
        &core,
        "policy.grant",
        multi,
        human_ai_proof(epoch, "grant-multi-ok"),
    )
    .unwrap();
    let mgid = signed["id"].as_str().unwrap().to_string();
    record_cp(&core, epoch, "run-m1", 30);
    let r1 = core
        .policy()
        .authorize(&ai_request_for_run(epoch, "run-m1", 1));
    assert!(r1.allowed, "{}", r1.reason_code);
    assert_eq!(r1.grant_id.as_deref(), Some(mgid.as_str()));
    // Same run with another task_id must not start again; the first start stays the only one.
    let r1b = core
        .policy()
        .authorize(&ai_request_for_run(epoch, "run-m1", 2));
    assert!(!r1b.allowed, "same-run second start must be denied");
    assert_eq!(r1b.reason_code, "fight_run_already_started");
    assert_eq!(r1b.used_count, Some(1));
    record_cp(&core, epoch, "run-m2", 30);
    let r2 = core
        .policy()
        .authorize(&ai_request_for_run(epoch, "run-m2", 3));
    assert!(r2.allowed, "{}", r2.reason_code);
    record_cp(&core, epoch, "run-m3", 30);
    let r3 = core
        .policy()
        .authorize(&ai_request_for_run(epoch, "run-m3", 4));
    assert!(!r3.allowed, "third run exceeds count=2");
    let st = core.policy().status(10);
    let row = st.grants.iter().find(|g| g.id == mgid).unwrap();
    assert_eq!(row.used_count, 2);
    assert_eq!(st.remaining[&mgid].count, Some(0));
    // Revoking the multi-run grant ends remaining authorization immediately.
    raw(
        &core,
        "policy.revoke",
        json!({"grant_id": mgid}),
        human_ai_proof(epoch, "revoke-multi"),
    )
    .unwrap();
    assert!(
        !core
            .policy()
            .authorize(&ai_request_for_run(epoch, "run-m4", 5))
            .allowed
    );
}
