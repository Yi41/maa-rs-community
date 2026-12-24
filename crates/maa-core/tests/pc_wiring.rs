//! Integration tests verifying that `PcWindowSurface` and the PC-first live tasks
//! (`GenericFight`, `InfrastShift`, `DailyRun`) are wired cleanly into `CoreService`.

use std::sync::Arc;

use maa_controller::{
    InputDispatchResult, MappedPcPoint, PcClientRect, PcInputMode, PcWindowBackend,
    PcWindowMetrics, SurfaceTarget, WindowFocus, WindowState, WindowVisibility,
};
use maa_core::pc_tasks::validate_pc_task_params;
use maa_core::CoreService;
use maa_resource::{ClientVariant, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::status::CoreState;
use maa_types::task::task_policy_metadata;
use serde_json::{json, Map, Value};

struct StubPcBackend;

impl PcWindowBackend for StubPcBackend {
    fn discover_windows(&self) -> Result<Vec<SurfaceTarget>, MaaError> {
        Ok(vec![SurfaceTarget {
            surface_id: "Arknights-PC".to_string(),
            provider: "pc_window".to_string(),
            address: Some("Arknights-PC".to_string()),
            label: Some("Arknights PC".to_string()),
        }])
    }

    fn query_metrics(&self, window_id: &str) -> Result<PcWindowMetrics, MaaError> {
        Ok(PcWindowMetrics {
            window_id: window_id.to_string(),
            title: "Arknights PC".to_string(),
            client_rect: PcClientRect::new(0, 0, 1920, 1080, 96),
            window_state: WindowState {
                visibility: WindowVisibility::Visible,
                focus: WindowFocus::Focused,
                minimized: Some(false),
            },
            input_mode: PcInputMode::ForegroundOnly,
            key_input_supported: true,
        })
    }

    fn capture_client_rgba(&self, _window_id: &str) -> Result<Frame, MaaError> {
        let rgba = [48u8, 96, 144, 255].repeat(1920 * 1080);
        Ok(Frame::new("pc-stub-1", 1920, 1080, rgba))
    }

    fn send_tap(&self, _window_id: &str, _point: MappedPcPoint) -> InputDispatchResult {
        InputDispatchResult::accepted()
    }

    fn send_swipe(
        &self,
        _window_id: &str,
        _from: MappedPcPoint,
        _to: MappedPcPoint,
        _duration_ms: u64,
    ) -> InputDispatchResult {
        InputDispatchResult::accepted()
    }

    fn send_key(&self, _window_id: &str, _key: &str) -> InputDispatchResult {
        InputDispatchResult::accepted()
    }
}

fn minimal_core_with_pc_backend() -> (tempfile::TempDir, Arc<CoreService>) {
    let dir = tempfile::tempdir().unwrap();
    let res_root = dir.path().join("resource");
    std::fs::create_dir_all(res_root.join("tasks")).unwrap();
    std::fs::write(res_root.join("tasks/tasks.json"), "{}").unwrap();
    let ocr = res_root.join("PaddleOCR");
    std::fs::create_dir_all(ocr.join("det")).unwrap();
    std::fs::create_dir_all(ocr.join("rec")).unwrap();
    std::fs::write(ocr.join("det/inference.onnx"), b"fixture-det").unwrap();
    std::fs::write(ocr.join("det/version.txt"), "fixture_det\n").unwrap();
    std::fs::write(ocr.join("rec/inference.onnx"), b"fixture-rec").unwrap();
    std::fs::write(ocr.join("rec/keys.txt"), "a\nb\n").unwrap();
    std::fs::write(ocr.join("rec/version.txt"), "fixture_rec\n").unwrap();
    std::fs::write(res_root.join("ocr_config.json"), "{}\n").unwrap();
    let validation = maa_resource::validate(&res_root, ClientVariant::Cn, None);
    let resources = ResourceSet::load(&res_root, ClientVariant::Cn, None).unwrap();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(dir.path().join("state").display().to_string());
    cfg.ocr.preload = false;
    let svc = CoreService::new_with_pc_window_backend(
        cfg,
        resources,
        validation,
        None,
        "Arknights-PC",
        Arc::new(StubPcBackend),
    );
    (dir, svc)
}

#[test]
fn core_service_connects_and_disconnects_via_pc_window_backend() {
    let (_dir, svc) = minimal_core_with_pc_backend();
    let conn = svc
        .connect(&json!({}))
        .expect("pc window connect should succeed");
    assert_eq!(conn["state"], "connected");
    assert_eq!(svc.status().state, CoreState::Connected);

    let disc = svc
        .disconnect()
        .expect("pc window disconnect should succeed");
    assert_eq!(disc["state"], "disconnected");
    assert_eq!(svc.status().state, CoreState::Idle);
}

#[test]
fn pc_task_param_validation_enforces_fail_closed_rules() {
    let as_map = |v: Value| -> Map<String, Value> { v.as_object().cloned().unwrap() };

    // GenericFight: valid stage_code + max_runs
    assert!(validate_pc_task_params(
        "GenericFight",
        &as_map(json!({"stage_code": "1-7", "max_runs": 3, "max_ticks": 50}))
    )
    .is_ok());
    // GenericFight: missing stage_code / zero max_runs rejected
    assert_eq!(
        validate_pc_task_params("GenericFight", &as_map(json!({"max_runs": 3})))
            .unwrap_err()
            .code,
        MaaCode::InvalidParams
    );
    assert_eq!(
        validate_pc_task_params(
            "GenericFight",
            &as_map(json!({"stage_code": "1-7", "max_runs": 0}))
        )
        .unwrap_err()
        .code,
        MaaCode::InvalidParams
    );

    // InfrastShift: default empty config valid; out-of-range max_ticks rejected
    assert!(validate_pc_task_params("InfrastShift", &as_map(json!({}))).is_ok());
    assert_eq!(
        validate_pc_task_params("InfrastShift", &as_map(json!({"max_ticks": 99999})))
            .unwrap_err()
            .code,
        MaaCode::InvalidParams
    );

    // DailyRun: empty params rejected fail-closed; path-traversal checkpoint_id rejected
    assert_eq!(
        validate_pc_task_params("DailyRun", &as_map(json!({})))
            .unwrap_err()
            .code,
        MaaCode::InvalidParams
    );
    let valid_daily = json!({
        "plan": {
            "steps": [
                { "kind": "start_up", "enabled": true, "on_failure": { "policy": "abort_all" } },
                { "kind": "award", "enabled": true, "on_failure": { "policy": "skip_and_continue" } }
            ],
            "fight_plan": null,
            "infrast_shift_config": null
        },
        "checkpoint_id": "daily-2026-12-24"
    });
    assert!(validate_pc_task_params("DailyRun", &as_map(valid_daily)).is_ok());

    let traversal_daily = json!({
        "plan": {
            "steps": [
                { "kind": "start_up", "enabled": true, "on_failure": { "policy": "abort_all" } }
            ],
            "fight_plan": null,
            "infrast_shift_config": null
        },
        "checkpoint_id": "../escape"
    });
    let traversal_err = validate_pc_task_params("DailyRun", &as_map(traversal_daily)).unwrap_err();
    assert_eq!(traversal_err.code, MaaCode::InvalidParams);
    assert_eq!(
        traversal_err
            .context
            .get("reason_code")
            .and_then(Value::as_str),
        Some("invalid_checkpoint_id")
    );
}

#[test]
fn pc_tasks_are_registered_with_fail_closed_policy_metadata() {
    let gf = task_policy_metadata("GenericFight").expect("GenericFight registered");
    assert_eq!(gf.capability, "fight:start");
    assert!(gf.consuming);
    assert!(gf.irreversible);

    let shift = task_policy_metadata("InfrastShift").expect("InfrastShift registered");
    assert_eq!(shift.capability, "infrast:collect");
    assert!(!shift.consuming);

    let daily = task_policy_metadata("DailyRun").expect("DailyRun registered");
    assert_eq!(daily.capability, "task:consuming");
    assert!(daily.consuming);
    assert!(daily.irreversible);
}
