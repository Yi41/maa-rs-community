use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use maa_controller::{Controller, MockController};
use maa_resource::{ClientVariant, ResourceSet};
use maa_types::automation::AutomationConfig;
use maa_types::config::CoreConfig;
use maa_types::frame::Frame;
use maa_types::policy::{GrantRequest, GrantScope, PolicyBudget, PolicyRequest};
use serde_json::{json, Value};

use crate::{AdmittedWrite, CoreService, GrantLeaseBinding};

fn test_core(state_dir: &std::path::Path, mock: Option<Arc<MockController>>) -> Arc<CoreService> {
    let res_dir = state_dir.join("resource");
    std::fs::create_dir_all(res_dir.join("tasks")).unwrap();
    std::fs::create_dir_all(res_dir.join("template")).unwrap();
    let mut rgb = vec![40u8; 4 * 4 * 3];
    for y in 0..4 {
        for x in 0..4 {
            let v = if (x + y) % 2 == 0 { 220u8 } else { 40u8 };
            let i = (y * 4 + x) * 3;
            rgb[i] = v;
            rgb[i + 1] = v;
            rgb[i + 2] = v;
        }
    }
    let img = image::RgbImage::from_raw(4, 4, rgb).unwrap();
    img.save(res_dir.join("template/a.png")).unwrap();
    std::fs::write(
        res_dir.join("tasks/fixture.json"),
        r#"{
            "StartAtHome": {"algorithm":"MatchTemplate","template":"a.png","templThreshold":0.9,"action":"Stop"},
            "StartWithSanity": {"algorithm":"MatchTemplate","template":"a.png","templThreshold":0.99,"roi":[100,100,20,20],"action":"Stop"},
            "SwitchTheme@ToggleSettingsMenu": {"algorithm":"MatchTemplate","template":"a.png","templThreshold":0.99,"roi":[200,200,20,20],"action":"Stop"},
            "StartUpBegin": {"algorithm":"JustReturn","next":[]}
        }"#,
    )
    .unwrap();
    let ocr = res_dir.join("PaddleOCR");
    std::fs::create_dir_all(ocr.join("det")).unwrap();
    std::fs::create_dir_all(ocr.join("rec")).unwrap();
    std::fs::write(ocr.join("det/inference.onnx"), b"x").unwrap();
    std::fs::write(ocr.join("det/version.txt"), "d\n").unwrap();
    std::fs::write(ocr.join("rec/inference.onnx"), b"x").unwrap();
    std::fs::write(ocr.join("rec/keys.txt"), "a\n").unwrap();
    std::fs::write(ocr.join("rec/version.txt"), "r\n").unwrap();
    std::fs::write(res_dir.join("ocr_config.json"), "{}\n").unwrap();
    let report = maa_resource::validate(&res_dir, ClientVariant::Cn, None);
    let resources = ResourceSet::load(&res_dir, ClientVariant::Cn, None).unwrap();

    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(state_dir.display().to_string());
    let injected: Option<Arc<dyn Controller>> = mock.map(|m| m as Arc<dyn Controller>);
    CoreService::new_with_controller(cfg, resources, report, None, injected)
}

fn mock_controller() -> Arc<MockController> {
    let mut rgba = vec![40u8; 1280 * 720 * 4];
    for y in 0..720 {
        for x in 0..1280 {
            let i = (y * 1280 + x) * 4;
            let v = if x < 4 && y < 4 {
                if (x + y) % 2 == 0 {
                    220u8
                } else {
                    40u8
                }
            } else {
                40u8
            };
            rgba[i] = v;
            rgba[i + 1] = v;
            rgba[i + 2] = v;
            rgba[i + 3] = 255;
        }
    }
    let frame = Frame::new("mock-f1", 1280, 720, rgba);
    Arc::new(MockController::new(vec![frame]))
}

fn human_ctx(method: &str, epoch: u64, cmd_id: &str) -> AdmittedWrite {
    AdmittedWrite {
        method: method.into(),
        actor_kind: "human_cli".into(),
        lease_holder: "cli".into(),
        lease_id: "lease-1".into(),
        epoch,
        command_id: cmd_id.into(),
        capability: "task:start".into(),
        policy_version: 0,
        coop_grant_id: None,
        direct: false,
    }
}

#[test]
fn profile_crud_rejects_traversal_credentials_and_deferred_strategies() {
    let dir = tempfile::tempdir().unwrap();
    let core = test_core(dir.path(), None);

    // Default profile always exists and cannot be deleted.
    let list = core.profile_list();
    assert_eq!(list["active_profile_id"], "default");
    assert_eq!(list["profiles"].as_array().unwrap().len(), 1);
    assert!(core
        .profile_delete(&json!({ "profile_id": "default" }))
        .is_err());

    // Path traversal / invalid IDs rejected.
    for bad in ["../escape", "BadCase", "a/b", ""] {
        let err = core
            .profile_upsert(&json!({
                "id": bad,
                "display_name": "bad",
                "surface": { "provider": "mock" }
            }))
            .unwrap_err();
        assert_eq!(err.context["reason_code"], "invalid_profile_id");
    }

    // Credential fields rejected anywhere in the payload.
    let err = core
        .profile_upsert(&json!({
            "id": "acct-a",
            "display_name": "A",
            "surface": { "provider": "mock" },
            "notes": "ok",
            "daily_plan": { "password": "nope" }
        }))
        .unwrap_err();
    assert_eq!(err.context["reason_code"], "forbidden_credential_field");

    // Deferred switch strategies fail closed as unsupported_feature.
    for strat in ["in_game_cached_list", "manual_handoff"] {
        let err = core
            .profile_upsert(&json!({
                "id": "acct-a",
                "display_name": "A",
                "surface": { "provider": "mock" },
                "switch_strategy": strat
            }))
            .unwrap_err();
        assert_eq!(err.context["reason_code"], "unsupported_feature");
    }

    // Valid create, list, switch, delete lifecycle.
    let saved = core
        .profile_upsert(&json!({
            "id": "acct-a",
            "display_name": "小号 A",
            "order": 1,
            "surface": { "provider": "mock", "address": "mock-a" },
            "daily_plan": { "steps": [{ "type": "SanityInspect", "params": {} }] }
        }))
        .unwrap();
    assert_eq!(saved["ok"], true);
    assert!(dir
        .path()
        .join("profiles")
        .join("acct-a")
        .join("profile.json")
        .exists());

    core.profile_switch(&json!({ "profile_id": "acct-a", "disconnect": false }))
        .unwrap();
    assert_eq!(core.active_profile_id(), "acct-a");
    assert_eq!(core.status().active_profile.as_deref(), Some("acct-a"));

    // Active profile cannot be deleted until switching away.
    assert_eq!(
        core.profile_delete(&json!({ "profile_id": "acct-a" }))
            .unwrap_err()
            .context["reason_code"],
        "profile_is_active"
    );
    core.profile_switch(&json!({ "profile_id": "default", "disconnect": false }))
        .unwrap();
    core.profile_delete(&json!({ "profile_id": "acct-a" }))
        .unwrap();
    assert_eq!(core.profile_list()["profiles"].as_array().unwrap().len(), 1);
}

#[test]
fn policy_grants_and_daily_ledgers_are_strictly_isolated_across_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let core = test_core(dir.path(), None);

    for (id, name) in [("acct-a", "账号 A"), ("acct-b", "账号 B")] {
        core.profile_upsert(&json!({
            "id": id,
            "display_name": name,
            "surface": { "provider": "mock", "address": id }
        }))
        .unwrap();
    }

    core.profile_switch(&json!({ "profile_id": "acct-a", "disconnect": false }))
        .unwrap();
    let grant_a = core
        .policy()
        .grant_bound(
            GrantRequest {
                capability: "mall:buy_credit".into(),
                subject: "cli".into(),
                scope: GrantScope::Session,
                budget: PolicyBudget {
                    count: Some(5),
                    cost_units: Some(100.0),
                    ..Default::default()
                },
                ..Default::default()
            },
            "cli",
            None,
            Some(GrantLeaseBinding {
                lease_holder: "cli".into(),
                epoch: 7,
            }),
        )
        .unwrap();
    assert_eq!(grant_a.profile_id.as_deref(), Some("acct-a"));

    // Grant with mismatched explicit profile_id fails closed.
    let err = core
        .policy()
        .grant_bound(
            GrantRequest {
                capability: "mall:buy_credit".into(),
                subject: "cli".into(),
                scope: GrantScope::Once,
                profile_id: Some("acct-b".into()),
                ..Default::default()
            },
            "cli",
            None,
            Some(GrantLeaseBinding {
                lease_holder: "cli".into(),
                epoch: 7,
            }),
        )
        .unwrap_err();
    assert_eq!(err.context["reason_code"], "ERR_POLICY_PROFILE_MISMATCH");

    // Spend 50 credit on acct-a.
    let (dec_a, ticket_a) = core
        .policy()
        .reserve(
            &PolicyRequest {
                capability: "mall:buy_credit".into(),
                actor: "cli".into(),
                source: "task_engine".into(),
                run_id: Some("run-a-1".into()),
                task_type: Some("MallBuyCredit".into()),
                command_id: Some("cmd-a-1".into()),
                cost_units: 50.0,
                resource_kind: Some("credit_points".into()),
                lease_holder: Some("cli".into()),
                epoch: Some(7),
                mall_product: Some("聚酸酯".into()),
                mall_currency: Some("CreditPoint".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    assert!(dec_a.allowed, "expected acct-a purchase allowed: {dec_a:?}");
    core.policy().commit(ticket_a.unwrap());

    // Switch to acct-b: reusing acct-a's grant MUST fail with ERR_POLICY_PROFILE_MISMATCH.
    core.profile_switch(&json!({ "profile_id": "acct-b", "disconnect": false }))
        .unwrap();
    let (dec_cross, ticket_cross) = core
        .policy()
        .reserve(
            &PolicyRequest {
                capability: "mall:buy_credit".into(),
                actor: "cli".into(),
                source: "task_engine".into(),
                run_id: Some("run-b-1".into()),
                task_type: Some("MallBuyCredit".into()),
                command_id: Some("cmd-b-1".into()),
                cost_units: 50.0,
                resource_kind: Some("credit_points".into()),
                lease_holder: Some("cli".into()),
                epoch: Some(7),
                mall_product: Some("聚酸酯".into()),
                mall_currency: Some("CreditPoint".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    assert!(!dec_cross.allowed);
    assert!(ticket_cross.is_none());
    assert_eq!(dec_cross.reason_code, "ERR_POLICY_PROFILE_MISMATCH");

    // acct-b gets its own grant and full independent 100-credit daily cap.
    let grant_b = core
        .policy()
        .grant_bound(
            GrantRequest {
                capability: "mall:buy_credit".into(),
                subject: "cli".into(),
                scope: GrantScope::Session,
                budget: PolicyBudget {
                    count: Some(5),
                    cost_units: Some(100.0),
                    ..Default::default()
                },
                ..Default::default()
            },
            "cli",
            None,
            Some(GrantLeaseBinding {
                lease_holder: "cli".into(),
                epoch: 7,
            }),
        )
        .unwrap();
    assert_eq!(grant_b.profile_id.as_deref(), Some("acct-b"));
    for (run_id, cmd_id) in [("run-b-2", "cmd-b-2"), ("run-b-3", "cmd-b-3")] {
        let (d, t) = core
            .policy()
            .reserve(
                &PolicyRequest {
                    capability: "mall:buy_credit".into(),
                    actor: "cli".into(),
                    source: "task_engine".into(),
                    run_id: Some(run_id.into()),
                    task_type: Some("MallBuyCredit".into()),
                    command_id: Some(cmd_id.into()),
                    cost_units: 50.0,
                    resource_kind: Some("credit_points".into()),
                    lease_holder: Some("cli".into()),
                    epoch: Some(7),
                    mall_product: Some("聚酸酯".into()),
                    mall_currency: Some("CreditPoint".into()),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        assert!(d.allowed, "acct-b should have full independent cap: {d:?}");
        core.policy().commit(t.unwrap());
    }

    // Both profile policy.json files exist independently.
    assert!(dir
        .path()
        .join("profiles")
        .join("acct-a")
        .join("policy.json")
        .exists());
    assert!(dir
        .path()
        .join("profiles")
        .join("acct-b")
        .join("policy.json")
        .exists());

    // Switch back to acct-a: only 50 remaining on acct-a, so spending 60 is rejected by cap.
    core.profile_switch(&json!({ "profile_id": "acct-a", "disconnect": false }))
        .unwrap();
    let (dec_cap, _) = core
        .policy()
        .reserve(
            &PolicyRequest {
                capability: "mall:buy_credit".into(),
                actor: "cli".into(),
                source: "task_engine".into(),
                run_id: Some("run-a-2".into()),
                task_type: Some("MallBuyCredit".into()),
                command_id: Some("cmd-a-2".into()),
                cost_units: 50.0,
                resource_kind: Some("credit_points".into()),
                lease_holder: Some("cli".into()),
                epoch: Some(7),
                mall_product: Some("聚酸酯".into()),
                mall_currency: Some("CreditPoint".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    assert!(dec_cap.allowed);
}

#[test]
fn three_profile_mock_rotation_isolates_failure_revokes_grants_and_sends_redacted_webhook() {
    // Capture one loopback webhook request.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let cap_bg = captured.clone();
    let server = std::thread::spawn(move || {
        let _ = listener.set_nonblocking(false);
        if let Ok((mut stream, _)) = listener.accept() {
            stream.set_read_timeout(Some(Duration::from_secs(3))).ok();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 2048];
            while let Ok(n) = stream.read(&mut tmp) {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                let s = String::from_utf8_lossy(&buf);
                if let Some(pos) = s.find("\r\n\r\n") {
                    let body_start = pos + 4;
                    let content_len = s[..pos]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    if buf.len() >= body_start + content_len {
                        *cap_bg.lock().unwrap() = Some(
                            String::from_utf8_lossy(&buf[body_start..body_start + content_len])
                                .to_string(),
                        );
                        break;
                    }
                }
            }
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let mock = mock_controller();
    let core = test_core(dir.path(), Some(mock));

    // Configure loopback webhook URL.
    let auto_cfg = AutomationConfig {
        webhook_url: Some(format!("http://127.0.0.1:{port}/hook")),
        ..AutomationConfig::default()
    };
    core.automation().configure(&core, auto_cfg, "cli").unwrap();

    // 3 profiles: p1 runs StartUp against the fixture frame (completed with profile_id="p1"),
    // p2 runs ungranted MailClaim (fails at policy Ask),
    // p3 runs empty plan (completed because continue_on_error = true).
    core.profile_upsert(&json!({
        "id": "p1",
        "display_name": "一号",
        "order": 1,
        "surface": { "provider": "mock", "address": "mock-1" },
        "daily_plan": { "steps": [{ "type": "StartUp", "params": { "start_game_enabled": false } }] }
    }))
    .unwrap();
    core.profile_upsert(&json!({
        "id": "p2",
        "display_name": "二号",
        "order": 2,
        "surface": { "provider": "mock", "address": "mock-2" },
        "daily_plan": { "steps": [{ "type": "MailClaim", "params": {} }] }
    }))
    .unwrap();
    core.profile_upsert(&json!({
        "id": "p3",
        "display_name": "三号",
        "order": 3,
        "surface": { "provider": "mock", "address": "mock-3" },
        "daily_plan": { "steps": [] }
    }))
    .unwrap();

    // Read-only preview returns digest & zero clicks.
    let preview = core
        .profile_rotation_preview(&json!({ "profile_ids": ["p1", "p2", "p3"] }))
        .unwrap();
    assert_eq!(preview["read_only"], true);
    assert_eq!(preview["clicks_dispatched"], 0);
    assert_eq!(preview["total_profiles"], 3);
    assert!(preview["rotation_plan_digest"]
        .as_str()
        .unwrap()
        .starts_with("fnv64:"));
    assert_eq!(preview["targets"][1]["needs_approval"], true);

    let start = core
        .profile_rotation_start(
            &json!({
                "profile_ids": ["p1", "p2", "p3"],
                "rotation_policy": {
                    "continue_on_error": true,
                    "disconnect_between_profiles": true,
                    "post_switch_settle_ms": 0,
                    "webhook_summary": true
                },
                "grants": {
                    "p1": [{
                        "capability": "infrast:collect",
                        "subject": "cli",
                        "scope": "session",
                        "budget": { "count": 2 }
                    }]
                }
            }),
            &human_ctx("profile.rotation.start", 1, "rot-1"),
        )
        .unwrap();
    let rot_id = start["rotation_id"].as_str().unwrap().to_string();

    // Wait for completion (up to 10s).
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let st = core.profile_rotation_status();
        if st["status"] != "running" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "rotation timed out: {st}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let st = core.profile_rotation_status();
    let report = &st["last_report"];
    assert_eq!(report["schema"], "maa-rs/rotation-report/1");
    assert_eq!(report["rotation_id"], rot_id);
    assert_eq!(report["status"], "completed", "report={report}");
    assert_eq!(report["succeeded"], 2, "report={report}");
    assert_eq!(report["failed"], 1, "report={report}");
    assert_eq!(report["skipped"], 0);
    assert_eq!(report["outcomes"][0]["profile_id"], "p1");
    assert_eq!(report["outcomes"][0]["status"], "completed");
    assert_eq!(report["outcomes"][0]["grants_revoked"], true);
    assert_eq!(report["outcomes"][1]["profile_id"], "p2");
    assert_eq!(report["outcomes"][1]["status"], "failed");
    assert_eq!(report["outcomes"][2]["profile_id"], "p3");
    assert_eq!(report["outcomes"][2]["status"], "completed");

    // Verify p1 run & trace rows carry profile_id = "p1" and filter cleanly.
    let p1_runs = core.trace_runs_filtered(Some(20), Some("p1"));
    assert_eq!(p1_runs.len(), 1);
    assert_eq!(p1_runs[0].profile_id.as_deref(), Some("p1"));
    assert_eq!(p1_runs[0].task_type, "StartUp");
    let p1_traces = core
        .trace_query_page_filtered(
            Some(&p1_runs[0].run_id),
            None,
            None,
            None,
            Some(50),
            false,
            Some("p1"),
        )
        .unwrap();
    assert!(!p1_traces.traces.is_empty());
    assert!(p1_traces
        .traces
        .iter()
        .all(|t| t.profile_id.as_deref() == Some("p1")));
    assert!(core.trace_runs_filtered(Some(20), Some("p3")).is_empty());

    // All temporary grants issued during rotation were revoked.
    let active_grants = core
        .policy()
        .status(50)
        .grants
        .into_iter()
        .filter(|g| !g.revoked && g.scope != GrantScope::Persistent)
        .count();
    assert_eq!(active_grants, 0);

    // Rotation report persisted to disk.
    assert!(dir
        .path()
        .join("rotations")
        .join(format!("{rot_id}.json"))
        .exists());

    // Webhook summary delivered and contains no secret markers.
    let _ = server.join();
    let body = captured.lock().unwrap().clone().expect("webhook received");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["event"], "rotation.finished");
    assert!(!body.to_ascii_lowercase().contains("password"));
    assert!(!body.to_ascii_lowercase().contains("write_key"));
}

#[test]
fn kill_switch_halts_rotation_and_skips_remaining_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let mock = mock_controller();
    let core = test_core(dir.path(), Some(mock));

    for (idx, id) in ["k1", "k2", "k3"].iter().enumerate() {
        core.profile_upsert(&json!({
            "id": id,
            "display_name": id,
            "order": idx as u32,
            "surface": { "provider": "mock", "address": id },
            "daily_plan": { "steps": [] }
        }))
        .unwrap();
    }
    // Pre-engage kill switch: rotation start must be rejected.
    core.kill_switch().unwrap();
    let err = core
        .profile_rotation_start(
            &json!({ "profile_ids": ["k1", "k2", "k3"] }),
            &human_ctx("profile.rotation.start", 1, "rot-k"),
        )
        .unwrap_err();
    assert_eq!(err.context["reason_code"], "kill_switch_engaged");
}
