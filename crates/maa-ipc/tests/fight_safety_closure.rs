//! Daily MVP safety closure (Fight): real Policy + RecordingSurface + FightStart chain.
//! Uses the vendored resource and MockController frames; no device or live traffic.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{Duration as ChronoDuration, Utc};
use maa_controller::{Controller, MockController};
use maa_core::CoreService;
use maa_ipc::server::{dispatch, ConnSession};
use maa_resource::{ClientVariant, ResourceLock, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::frame::Frame;
use serde_json::{json, Value};

const HUMAN_KEY: &str = "01234567890123456789012345678901";
const AI_KEY: &str = "abcdefghijklmnopqrstuvwxyz0123456789";
const PLAN: &str = "fight-plan-1-7";

static NEXT_CMD: AtomicU64 = AtomicU64::new(9000);

fn repo(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

fn vendor_resource() -> Option<PathBuf> {
    let root = repo("vendor/MaaAssistantArknights/resource");
    root.is_dir().then_some(root)
}

fn base_rgba() -> Vec<u8> {
    vec![[24u8, 26, 32, 255]; 1280 * 720]
        .into_iter()
        .flatten()
        .collect()
}

fn paste_rgb(rgba: &mut [u8], w: u32, image_path: &Path, x: u32, y: u32) {
    let img = image::open(image_path)
        .unwrap_or_else(|e| panic!("open {}: {e}", image_path.display()))
        .to_rgb8();
    let (iw, ih) = img.dimensions();
    for py in 0..ih {
        for px in 0..iw {
            let src = ((py * iw + px) * 3) as usize;
            let dst = (((y + py) * w + (x + px)) * 4) as usize;
            rgba[dst..dst + 3].copy_from_slice(&img.as_raw()[src..src + 3]);
            rgba[dst + 3] = 255;
        }
    }
}

fn paste_testdata(rgba: &mut [u8], w: u32, rel: &str, x: u32, y: u32) {
    paste_rgb(rgba, w, &repo("testdata").join(rel), x, y);
}

fn fight_frame(vendor: &Path, id: &str, start_text: bool, templates: &[(&str, u32, u32)]) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    if start_text {
        paste_testdata(&mut rgba, w, "fight_start_button1_roi.png", 1010, 625);
        paste_testdata(&mut rgba, w, "fight_stage_title_roi.png", 890, 65);
        paste_testdata(&mut rgba, w, "fight_sanity_roi.png", 1080, 15);
        paste_testdata(&mut rgba, w, "fight_sanity_cost_roi.png", 1180, 675);
    }
    for (rel, x, y) in templates {
        paste_rgb(&mut rgba, w, &vendor.join("template").join(rel), *x, *y);
    }
    Frame::new(id, w, 720, rgba)
}

fn detail_frame(vendor: &Path, id: &str) -> Frame {
    fight_frame(
        vendor,
        id,
        true,
        &[("Battle/UsePrts/UsePrtsSuccess.png", 985, 523)],
    )
}

fn start2_frame(vendor: &Path, id: &str) -> Frame {
    fight_frame(
        vendor,
        id,
        false,
        &[("Battle/StartButton/StartButton2.png", 1000, 350)],
    )
}

fn prts1_frame(vendor: &Path, id: &str) -> Frame {
    fight_frame(
        vendor,
        id,
        false,
        &[("Battle/BattleFlag/BattleOfficiallyBegin.png", 1165, 20)],
    )
}

fn end_action_frame(vendor: &Path, id: &str) -> Frame {
    fight_frame(
        vendor,
        id,
        false,
        &[("Battle/BattleFlag/EndOfAction.png", 0, 290)],
    )
}

fn check_level_up_frame(vendor: &Path, id: &str) -> Frame {
    fight_frame(
        vendor,
        id,
        false,
        &[("Battle/LevelUp/CheckLevelUp.png", 1000, 250)],
    )
}

fn blank_frame(vendor: &Path, id: &str) -> Frame {
    fight_frame(vendor, id, false, &[])
}

fn success_frames(vendor: &Path, prefix: &str) -> Vec<Frame> {
    vec![
        detail_frame(vendor, &format!("{prefix}-detail")),
        start2_frame(vendor, &format!("{prefix}-start2a")),
        start2_frame(vendor, &format!("{prefix}-start2b")),
        prts1_frame(vendor, &format!("{prefix}-prts")),
        end_action_frame(vendor, &format!("{prefix}-end1")),
        end_action_frame(vendor, &format!("{prefix}-end2")),
        check_level_up_frame(vendor, &format!("{prefix}-levelup")),
        blank_frame(vendor, &format!("{prefix}-blank")),
        detail_frame(vendor, &format!("{prefix}-return1")),
        detail_frame(vendor, &format!("{prefix}-return2")),
    ]
}

fn proof(lease_id: &str, epoch: u64, cmd: &str) -> Value {
    json!({"lease_id": lease_id, "epoch": epoch, "command_id": cmd})
}

fn human_proof(epoch: u64, cmd: &str) -> Value {
    json!({"epoch": epoch, "human_write_key": HUMAN_KEY, "command_id": cmd})
}

fn next_cmd(prefix: &str) -> String {
    format!("{prefix}-{}", NEXT_CMD.fetch_add(1, Ordering::SeqCst))
}

fn call(core: &Arc<CoreService>, method: &str, params: Value) -> Result<Value, Value> {
    let mut sess = ConnSession::default();
    dispatch(core, &mut sess, method, params)
        .0
        .map_err(|e| serde_json::to_value(e).unwrap())
}

struct Fixture {
    core: Arc<CoreService>,
    ctrl: Arc<MockController>,
    lease_id: String,
    epoch: u64,
    _state: tempfile::TempDir,
}

fn fixture(frames: Vec<Frame>) -> Option<Fixture> {
    fixture_opts(frames, false)
}

fn fixture_multi(frames: Vec<Frame>) -> Option<Fixture> {
    fixture_opts(frames, true)
}

fn fixture_opts(frames: Vec<Frame>, multi: bool) -> Option<Fixture> {
    let root = vendor_resource()?;
    let lock = ResourceLock::from_path(&repo("resource.lock")).ok();
    let report = maa_resource::validate(&root, ClientVariant::Cn, lock.as_ref());
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let set = ResourceSet::load(&root, ClientVariant::Cn, lock.as_ref()).expect("load resource");
    let state = tempfile::tempdir().unwrap();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(state.path().display().to_string());
    cfg.ocr.preload = false;
    let ctrl = Arc::new(MockController::new(frames));
    let ctrl_dyn: Arc<dyn Controller> = ctrl.clone();
    let core = CoreService::new_with_controller(cfg, set, report, lock, Some(ctrl_dyn));
    core.enable_control(HUMAN_KEY, Some(AI_KEY)).unwrap();
    core.set_ai_consuming_policy(true).unwrap();
    if multi {
        core.set_ai_multi_run_policy(true).unwrap();
    }
    let ai = core
        .acquire(&json!({"owner":"ai","write_key":AI_KEY}), "ai-lease".into())
        .unwrap();
    let lease_id = ai["lease_id"].as_str().unwrap().to_string();
    let epoch = ai["epoch"].as_u64().unwrap();
    core.connect(&json!({})).unwrap();
    Some(Fixture {
        core,
        ctrl,
        lease_id,
        epoch,
        _state: state,
    })
}

fn grant_request(count: u64, max_runs: Option<u32>, floor: u32) -> Value {
    let mut req = json!({
        "capability": "fight:start",
        "subject": "ai",
        "scope": "time_window",
        "ttl_seconds": 300,
        "budget": {"count": count},
        "conditions": {"allowed_task_types": ["FightStart"]},
        "plan_id": PLAN,
        "plan_hash": PLAN,
        "stage": "1-7",
        "sanity_cost": 6,
        "sanity_floor": floor,
        "reason": "fight safety closure test"
    });
    if let Some(max_runs) = max_runs {
        req["max_runs"] = json!(max_runs);
    }
    req
}

fn sign_grant(f: &Fixture, req: Value) -> Result<Value, Value> {
    let mut params = req;
    params["_control"] = human_proof(f.epoch, &next_cmd("grant"));
    call(&f.core, "policy.grant", params)
}

fn sign_valid_grant(f: &Fixture, count: u64, floor: u32) -> String {
    let req = if count > 1 {
        grant_request(count, Some(count as u32), floor)
    } else {
        grant_request(count, None, floor)
    };
    let signed = sign_grant(f, req).unwrap_or_else(|e| panic!("policy.grant failed: {e}"));
    signed["id"].as_str().unwrap().to_string()
}

fn append_task(f: &Fixture, ty: &str, params: Value) -> Result<Value, Value> {
    let mut p = json!({"type": ty, "params": params});
    p["_control"] = proof(&f.lease_id, f.epoch, &next_cmd("append"));
    call(&f.core, "task.append", p)
}

fn start_task(f: &Fixture, ty: &str, params: Value) -> Result<String, Value> {
    append_task(f, ty, params)?;
    // A failed task leaves the session in error state; reconnect before the next independent run.
    let _ = f.core.connect(&json!({}));
    let mut p = json!({});
    p["_control"] = proof(&f.lease_id, f.epoch, &next_cmd("start"));
    let started = call(&f.core, "task.start", p)?;
    Ok(started["run_id"].as_str().unwrap().to_string())
}

fn run_task(f: &Fixture, ty: &str, params: Value) -> Result<(String, Value), Value> {
    let run_id = start_task(f, ty, params)?;
    assert!(f.core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = call(&f.core, "trace.query", json!({"run_id": run_id}))?;
    Ok((run_id, q))
}

fn inspect(f: &Fixture, plan_id: &str, plan_hash: &str) -> String {
    let (run_id, q) = run_task(
        f,
        "SanityInspect",
        json!({"plan_id": plan_id, "plan_hash": plan_hash}),
    )
    .unwrap_or_else(|e| panic!("SanityInspect failed: {e}"));
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "sanity_inspected", "{q}");
    run_id
}

fn fight_params(checkpoint: Option<&str>, floor: u32) -> Value {
    let mut p = json!({
        "max_runs": 1,
        "plan_id": PLAN,
        "plan_hash": PLAN,
        "stage": "1-7",
        "sanity_cost": 6,
        "sanity_floor": floor,
    });
    if let Some(cp) = checkpoint {
        p["checkpoint_run_id"] = json!(cp);
    }
    p
}

fn last_fight_audit(f: &Fixture) -> maa_types::policy::PolicyAudit {
    f.core
        .policy()
        .status(500)
        .recent_audit
        .into_iter()
        .find(|a| a.capability == "fight:start")
        .expect("fight:start policy audit")
}

fn fight_used(f: &Fixture, grant_id: &str) -> u64 {
    f.core
        .policy()
        .status(500)
        .grants
        .iter()
        .find(|g| g.id == grant_id)
        .map(|g| g.used_count)
        .unwrap_or(0)
}

#[test]
fn cross_layer_success_records_checkpoint_and_charges_one_run() {
    let Some(root) = vendor_resource() else {
        return;
    };
    let mut frames = vec![detail_frame(&root, "inspect")];
    frames.extend(success_frames(&root, "f1"));
    let Some(f) = fixture(frames) else { return };
    let gid = sign_valid_grant(&f, 1, 20);
    let cp = inspect(&f, PLAN, PLAN);
    assert_eq!(f.core.policy().sanity_checkpoint_current(&cp), Some(55));
    let (run_id, q) = run_task(&f, "FightStart", fight_params(Some(&cp), 20)).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "fight_completed", "{q}");
    assert!(!run_id.is_empty());
    assert_eq!(f.core.policy().sanity_checkpoint_current(&cp), Some(55));
    assert_eq!(
        fight_used(&f, &gid),
        1,
        "one accepted run costs exactly one run"
    );
    assert!(
        f.ctrl.clicks().len() >= 2,
        "real StartButton clicks happened"
    );
    let audit = last_fight_audit(&f);
    assert_eq!(audit.decision, "allowed", "{audit:?}");
}

#[test]
fn cross_layer_invalid_plan_floor_checkpoint_requests_are_zero_click() {
    let Some(root) = vendor_resource() else {
        return;
    };
    // All rejection tasks need only the detail frame; they stop before any clickable write.
    let frames = vec![
        detail_frame(&root, "i0"),
        detail_frame(&root, "i1"),
        detail_frame(&root, "i2"),
    ];
    let Some(f) = fixture_multi(frames) else {
        return;
    };
    let gid = sign_valid_grant(&f, 5, 20);
    let cp = inspect(&f, PLAN, PLAN);
    let other = inspect(&f, "other-plan", "other-plan");
    // Record a stale checkpoint through the daemon Policy clock seam.
    f.core.policy().record_sanity_checkpoint_at(
        "stale-cp",
        PLAN,
        PLAN,
        55,
        "ai",
        f.epoch,
        Utc::now() - ChronoDuration::seconds(600),
    );

    let valid = fight_params(Some(&cp), 20);
    let mut cases: Vec<(&str, Value, &str)> = Vec::new();
    let mut p = valid.clone();
    p["plan_id"] = json!("other-plan");
    cases.push(("wrong plan_id", p, "fight_plan_mismatch"));
    let mut p = valid.clone();
    p["plan_hash"] = json!("other-hash");
    cases.push(("wrong plan_hash", p, "fight_plan_hash_mismatch"));
    let mut p = valid.clone();
    p.as_object_mut().unwrap().remove("plan_id");
    cases.push(("missing plan_id", p, "fight_plan_mismatch"));
    let mut p = valid.clone();
    p.as_object_mut().unwrap().remove("plan_hash");
    cases.push(("missing plan_hash", p, "fight_plan_hash_mismatch"));
    let mut p = valid.clone();
    p["sanity_floor"] = json!(21);
    cases.push(("tampered floor", p, "fight_plan_metadata_mismatch"));
    let mut p = valid.clone();
    p.as_object_mut().unwrap().remove("sanity_floor");
    cases.push(("missing floor", p, "fight_plan_metadata_mismatch"));
    let mut p = valid.clone();
    p["stage"] = json!("1-8");
    cases.push(("stage not 1-7", p, "fight_plan_metadata_mismatch"));
    let mut p = valid.clone();
    p.as_object_mut().unwrap().remove("stage");
    cases.push(("missing stage", p, "fight_plan_metadata_mismatch"));
    let mut p = valid.clone();
    p["sanity_cost"] = json!(5);
    cases.push(("sanity cost not 6", p, "fight_plan_metadata_mismatch"));
    let mut p = valid.clone();
    p.as_object_mut().unwrap().remove("sanity_cost");
    cases.push(("missing sanity cost", p, "fight_plan_metadata_mismatch"));
    let mut p = valid.clone();
    p.as_object_mut().unwrap().remove("checkpoint_run_id");
    cases.push(("missing checkpoint", p, "fight_checkpoint_missing"));
    cases.push((
        "unknown checkpoint",
        fight_params(Some("missing-checkpoint"), 20),
        "fight_checkpoint_missing",
    ));
    cases.push((
        "checkpoint from another plan",
        fight_params(Some(&other), 20),
        "fight_checkpoint_plan_mismatch",
    ));
    cases.push((
        "stale checkpoint",
        fight_params(Some("stale-cp"), 20),
        "fight_checkpoint_stale",
    ));

    for (name, params, expected) in cases {
        let clicks_before = f.ctrl.clicks().len();
        let (_run_id, q) =
            run_task(&f, "FightStart", params).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_ne!(q["run_summary"]["status"], "completed", "{name}: {q}");
        assert_eq!(f.ctrl.clicks().len(), clicks_before, "{name}: zero clicks");
        let audit = last_fight_audit(&f);
        assert_eq!(audit.decision, "denied", "{name}: {audit:?}");
        assert_eq!(audit.reason_code, expected, "{name}: {audit:?}");
        assert_eq!(fight_used(&f, &gid), 0, "{name}: no run charged");
    }
    // One-frame detail residual is fine; none of the invalid cases consumed the grant.
    let _ = gid;
}

#[test]
fn cross_layer_sanity_below_floor_plus_six_is_zero_click() {
    let Some(root) = vendor_resource() else {
        return;
    };
    let frames = vec![
        detail_frame(&root, "inspect"),
        detail_frame(&root, "fight"),
        detail_frame(&root, "extra"),
    ];
    let Some(f) = fixture(frames) else { return };
    let gid = sign_valid_grant(&f, 1, 50);
    let cp = inspect(&f, PLAN, PLAN);
    assert_eq!(f.core.policy().sanity_checkpoint_current(&cp), Some(55));
    let clicks_before = f.ctrl.clicks().len();
    let appended = append_task(&f, "FightStart", fight_params(Some(&cp), 50)).unwrap();
    assert_eq!(appended["task_type"], "FightStart");
    let started = start_task(&f, "FightStart", fight_params(Some(&cp), 50));
    if let Ok(run_id) = started {
        assert!(f.core.wait_for_run_finish(&run_id, Duration::from_secs(10)));
    }
    assert_eq!(
        f.ctrl.clicks().len(),
        clicks_before,
        "55 < floor 50 + cost 6 must reject at the daemon boundary"
    );
    let audit = last_fight_audit(&f);
    assert_eq!(audit.reason_code, "fight_insufficient_sanity", "{audit:?}");
    assert_eq!(fight_used(&f, &gid), 0);
}

#[test]
fn cross_layer_multi_run_requires_fresh_checkpoint_each_run_and_bound_count() {
    let Some(root) = vendor_resource() else {
        return;
    };
    // Two full run sequences with a fresh inspection frame between them.
    let mut frames = vec![detail_frame(&root, "i1")];
    frames.extend(success_frames(&root, "r1"));
    frames.push(detail_frame(&root, "i2"));
    frames.extend(success_frames(&root, "r2"));
    frames.push(detail_frame(&root, "i3"));
    frames.push(detail_frame(&root, "reject"));
    let Some(f) = fixture_multi(frames) else {
        return;
    };
    let gid = sign_valid_grant(&f, 2, 20);
    let cp1 = inspect(&f, PLAN, PLAN);

    // Run 1 succeeds and claims cp1.
    let (_r1, q1) = run_task(&f, "FightStart", fight_params(Some(&cp1), 20)).unwrap();
    assert_eq!(q1["run_summary"]["status"], "completed", "{q1}");
    assert_eq!(fight_used(&f, &gid), 1);

    // Run 2 must not reuse cp1: same checkpoint is rejected with zero click.
    let clicks_before = f.ctrl.clicks().len();
    let (r_reuse, q_reuse) = run_task(&f, "FightStart", fight_params(Some(&cp1), 20)).unwrap();
    assert_ne!(
        q_reuse["run_summary"]["status"], "completed",
        "{r_reuse}: {q_reuse}"
    );
    assert_eq!(f.ctrl.clicks().len(), clicks_before);
    assert_eq!(last_fight_audit(&f).reason_code, "fight_checkpoint_reused");
    assert_eq!(fight_used(&f, &gid), 1);

    // Run 2 with its own fresh SanityInspect checkpoint succeeds.
    let cp2 = inspect(&f, PLAN, PLAN);
    assert_ne!(cp1, cp2);
    let (_r2, q2) = run_task(&f, "FightStart", fight_params(Some(&cp2), 20)).unwrap();
    assert_eq!(q2["run_summary"]["status"], "completed", "{q2}");
    assert_eq!(fight_used(&f, &gid), 2);

    // Third run exceeds count=2 even with a fresh checkpoint.
    let cp3 = inspect(&f, PLAN, PLAN);
    let clicks_before = f.ctrl.clicks().len();
    let (_r3, q3) = run_task(&f, "FightStart", fight_params(Some(&cp3), 20)).unwrap();
    assert_ne!(q3["run_summary"]["status"], "completed", "{q3}");
    assert_eq!(f.ctrl.clicks().len(), clicks_before);
    assert_eq!(last_fight_audit(&f).reason_code, "policy_budget_exhausted");
    assert_eq!(fight_used(&f, &gid), 2);
}

#[test]
fn cross_layer_single_run_count_one_rejects_second_run() {
    let Some(root) = vendor_resource() else {
        return;
    };
    let mut frames = vec![detail_frame(&root, "i1")];
    frames.extend(success_frames(&root, "r1"));
    frames.push(detail_frame(&root, "i2"));
    frames.push(detail_frame(&root, "reject"));
    let Some(f) = fixture(frames) else { return };
    let gid = sign_valid_grant(&f, 1, 20);
    let cp1 = inspect(&f, PLAN, PLAN);
    let (_r1, q1) = run_task(&f, "FightStart", fight_params(Some(&cp1), 20)).unwrap();
    assert_eq!(q1["run_summary"]["status"], "completed", "{q1}");
    assert_eq!(fight_used(&f, &gid), 1);
    let cp2 = inspect(&f, PLAN, PLAN);
    let clicks_before = f.ctrl.clicks().len();
    let (_r2, q2) = run_task(&f, "FightStart", fight_params(Some(&cp2), 20)).unwrap();
    assert_ne!(q2["run_summary"]["status"], "completed", "{q2}");
    assert_eq!(f.ctrl.clicks().len(), clicks_before);
    assert_eq!(fight_used(&f, &gid), 1);
}

#[test]
fn cross_layer_grant_rpc_rejects_bad_metadata_and_multi_flag_off() {
    let Some(root) = vendor_resource() else {
        return;
    };
    {
        let frames = vec![detail_frame(&root, "inspect")];
        let Some(f) = fixture(frames) else { return };
        // Multi-run flag is off by default.
        let err = sign_grant(&f, grant_request(2, Some(2), 20)).unwrap_err();
        assert!(
            err["data"]["reason_code"]
                .as_str()
                .is_some_and(|c| c.contains("multi_run_disabled"))
                || err.to_string().contains("multi_run"),
            "{err}"
        );
    }
    let frames = vec![detail_frame(&root, "inspect2")];
    let Some(f) = fixture_multi(frames) else {
        return;
    };
    // Non-1-7 stage, non-6 cost, invalid floor/missing metadata are rejected by grant_bound.
    let mut bad_stage = grant_request(1, None, 20);
    bad_stage["stage"] = json!("1-8");
    assert!(
        sign_grant(&f, bad_stage).is_err(),
        "stage must be fixed 1-7"
    );
    let mut bad_cost = grant_request(1, None, 20);
    bad_cost["sanity_cost"] = json!(5);
    assert!(sign_grant(&f, bad_cost).is_err(), "sanity cost must be 6");
    let mut too_many = grant_request(6, Some(6), 20);
    too_many["budget"]["count"] = json!(6);
    assert!(sign_grant(&f, too_many).is_err(), "N>5 rejected");
    let mut missing_floor = grant_request(1, None, 20);
    missing_floor
        .as_object_mut()
        .unwrap()
        .remove("sanity_floor");
    assert!(sign_grant(&f, missing_floor).is_err(), "floor required");
}
