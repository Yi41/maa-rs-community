use super::*;
use maa_controller::Controller;
use maa_resource::{ClientVariant, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::frame::Frame;
use std::sync::atomic::AtomicUsize;

fn test_resources() -> (
    tempfile::TempDir,
    ResourceSet,
    maa_types::status::ValidationReport,
) {
    let dir = tempfile::tempdir().unwrap();
    let res_dir = dir.path().join("resource");
    std::fs::create_dir_all(res_dir.join("tasks")).unwrap();
    std::fs::create_dir_all(res_dir.join("template")).unwrap();
    let img = image::RgbImage::from_raw(4, 4, vec![128u8; 4 * 4 * 3]).unwrap();
    img.save(res_dir.join("template/a.png")).unwrap();
    std::fs::write(
        res_dir.join("tasks/fixture.json"),
        r#"{"StartUp":{"algorithm":"MatchTemplate","template":"a.png","templThreshold":0.9,"action":"Stop"}}"#,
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
    let validation = maa_resource::validate(&res_dir, ClientVariant::Cn, None);
    let resources = ResourceSet::load(&res_dir, ClientVariant::Cn, None).unwrap();
    (dir, resources, validation)
}

struct PanickingController {
    connected: std::sync::atomic::AtomicBool,
}

impl Controller for PanickingController {
    fn connect(&self) -> Result<(), MaaError> {
        self.connected.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn disconnect(&self) {
        self.connected.store(false, Ordering::SeqCst);
    }
    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }
    fn capture(&self) -> Result<Frame, MaaError> {
        panic!("simulated controller/vision panic");
    }
    fn click(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
        Ok(())
    }
    fn swipe(&self, _from: (f64, f64), _to: (f64, f64), _duration_ms: u64) -> Result<(), MaaError> {
        Ok(())
    }
}

struct CountingController {
    connected: std::sync::atomic::AtomicBool,
    taps: AtomicUsize,
    swipes: AtomicUsize,
}

impl Controller for CountingController {
    fn connect(&self) -> Result<(), MaaError> {
        self.connected.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn disconnect(&self) {
        self.connected.store(false, Ordering::SeqCst);
    }
    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }
    fn capture(&self) -> Result<Frame, MaaError> {
        Ok(Frame::new("f-1", 1280, 720, vec![0u8; 1280 * 720 * 4]))
    }
    fn click(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
        self.taps.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn swipe(&self, _from: (f64, f64), _to: (f64, f64), _duration_ms: u64) -> Result<(), MaaError> {
        self.swipes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn f_p1_19_condvar_waits_recover_from_poisoned_mutex() {
    let (dir, resources, validation) = test_resources();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
    let core = CoreService::new(cfg, resources, validation, None);

    // Poison core.inner mutex
    let core_bg = Arc::clone(&core);
    let _ = std::thread::spawn(move || {
        let _guard = core_bg.inner.lock().unwrap();
        panic!("poison core.inner");
    })
    .join();
    assert!(core.inner.is_poisoned());
    // Must recover without panicking both when predicate is false (hits wait_timeout) and true.
    assert!(!core.wait_for_state(CoreState::Running, Duration::from_millis(15)));
    assert!(core.wait_for_state(CoreState::Idle, Duration::from_millis(15)));

    // Poison RunControl::state mutex and verify boundary_check recovers through control.cv.wait
    let control = Arc::new(RunControl::default());
    let ctrl_poison = Arc::clone(&control);
    let _ = std::thread::spawn(move || {
        let mut st = ctrl_poison.state.lock().unwrap();
        st.pause_requested = true;
        st.paused = true;
        panic!("poison control.state");
    })
    .join();
    assert!(control.state.is_poisoned());

    let ctrl_wake = Arc::clone(&control);
    let waker = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        ctrl_wake.request_stop();
    });
    let action = core.boundary_check("run-poison", &control);
    waker.join().unwrap();
    assert_eq!(action, BoundaryAction::Stop);
}

#[test]
fn f_p1_20_finish_run_transitions_matching_task_id_from_running() {
    let (dir, resources, validation) = test_resources();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
    let core = CoreService::new(cfg, resources, validation, None);

    let task_id = 42i32;
    let run_id = "run-spawn-fail".to_string();
    let control = Arc::new(RunControl::default());
    {
        let mut inner = core.inner.lock().unwrap();
        inner.state = CoreState::Running;
        inner.queue.push(TaskEntry {
            task_id,
            task_type: "StartUp".to_string(),
            params: json!({}),
            state: "running".to_string(),
        });
        inner.current_run = Some(CurrentRun {
            run_id: run_id.clone(),
            task_id,
            task_type: "StartUp".to_string(),
            node: None,
            paused: false,
        });
        inner.run_control = Some(Arc::clone(&control));
    }
    let outcome = RunOutcome {
        status: RunStatus::Failed,
        last_node: None,
        steps: 0,
        traces: 0,
        error: Some(MaaError::new(MaaCode::Internal, "cannot spawn run thread").data()),
        reason: Some("spawn_failed".to_string()),
    };
    core.finish_run(&run_id, task_id, "StartUp", control, outcome);

    let inner = core.inner.lock().unwrap();
    let entry = inner.queue.iter().find(|t| t.task_id == task_id).unwrap();
    assert_eq!(entry.state, "failed");
    assert!(inner
        .events
        .iter()
        .any(|ev| { ev.kind == EventKind::TaskFinished && ev.task_id == Some(task_id) }));
}

#[test]
fn f_p1_21_execute_run_catches_panic_and_releases_running_state() {
    let (dir, resources, validation) = test_resources();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
    let ctl = Arc::new(PanickingController {
        connected: std::sync::atomic::AtomicBool::new(false),
    });
    let core = CoreService::new_with_controller(cfg, resources, validation, None, Some(ctl));
    core.connect(&json!({})).unwrap();
    let entry = core
        .task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    let started = core.task_start().unwrap();
    let run_id = started["run_id"].as_str().unwrap().to_string();

    assert!(
        core.wait_for_run_finish(&run_id, Duration::from_secs(5)),
        "CoreService deadlocked after worker thread panic"
    );
    assert_eq!(core.status().state, CoreState::Connected);
    let summary = core
        .inner
        .lock()
        .unwrap()
        .runs
        .get(&run_id)
        .cloned()
        .unwrap();
    assert_eq!(summary.status, "failed");
    assert_eq!(summary.reason.as_deref(), Some("run_panicked"));
    let list = core.task_list();
    let item = list.iter().find(|t| t.task_id == entry.task_id).unwrap();
    assert_eq!(item.state, "failed");
}

#[test]
fn f_p1_22_local_input_tap_and_swipe_use_monotonic_command_ids() {
    let (dir, resources, validation) = test_resources();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
    let ctl = Arc::new(CountingController {
        connected: std::sync::atomic::AtomicBool::new(false),
        taps: AtomicUsize::new(0),
        swipes: AtomicUsize::new(0),
    });
    let core = CoreService::new_with_controller(
        cfg,
        resources,
        validation,
        None,
        Some(Arc::clone(&ctl) as Arc<dyn Controller>),
    );
    core.connect(&json!({})).unwrap();
    core.set_ai_policy(true, false).unwrap();
    for cap in ["input:tap", "input:swipe"] {
        core.policy
            .grant(
                maa_types::policy::GrantRequest {
                    capability: cap.into(),
                    subject: "human".into(),
                    scope: maa_types::policy::GrantScope::Session,
                    budget: maa_types::policy::PolicyBudget {
                        count: Some(10),
                        cooldown_ms: None,
                        ..maa_types::policy::PolicyBudget::default()
                    },
                    ..maa_types::policy::GrantRequest::default()
                },
                "human",
                None,
            )
            .unwrap();
    }

    let t1 = core.input_tap(100, 100).unwrap();
    let t2 = core.input_tap(200, 200).unwrap();
    let s1 = core.input_swipe((10, 20), (30, 40), 100).unwrap();
    let s2 = core.input_swipe((50, 60), (70, 80), 100).unwrap();

    let ids: Vec<&str> = [&t1, &t2, &s1, &s2]
        .iter()
        .map(|v| v["command_id"].as_str().unwrap())
        .collect();
    let unique: std::collections::HashSet<&str> = ids.iter().copied().collect();
    assert_eq!(unique.len(), 4, "command_ids must be distinct: {ids:?}");
    assert_eq!(ctl.taps.load(Ordering::SeqCst), 2);
    assert_eq!(ctl.swipes.load(Ordering::SeqCst), 2);
}

#[test]
fn f_p2_100_execute_run_fails_closed_on_unknown_task_type() {
    let (dir, resources, validation) = test_resources();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
    let ctl = Arc::new(CountingController {
        connected: AtomicBool::new(false),
        taps: AtomicUsize::new(0),
        swipes: AtomicUsize::new(0),
    });
    let core = CoreService::new_with_controller(
        cfg,
        resources,
        validation,
        None,
        Some(Arc::clone(&ctl) as Arc<dyn Controller>),
    );
    core.connect(&json!({})).unwrap();
    let surface = core.inner.lock().unwrap().active_surface.clone().unwrap();
    let run_id = "run-unknown-type".to_string();
    let entry = TaskEntry {
        task_id: 99,
        task_type: "NonExistentTask".to_string(),
        params: json!({}),
        state: "running".to_string(),
    };
    let control = Arc::new(RunControl::default());
    {
        let mut inner = core.inner.lock().unwrap();
        inner.state = CoreState::Running;
        inner.queue.push(entry.clone());
        inner.current_run = Some(CurrentRun {
            run_id: run_id.clone(),
            task_id: entry.task_id,
            task_type: entry.task_type.clone(),
            node: None,
            paused: false,
        });
        inner.run_control = Some(Arc::clone(&control));
    }
    let barrier = core.write_executor.stop_generation();
    Arc::clone(&core).execute_run(
        entry,
        surface,
        run_id.clone(),
        control,
        "human".into(),
        "human".into(),
        "human".into(),
        0,
        barrier,
    );
    let summary = core
        .inner
        .lock()
        .unwrap()
        .runs
        .get(&run_id)
        .cloned()
        .unwrap();
    assert_eq!(summary.status, "failed");
    assert_eq!(summary.reason.as_deref(), Some("unsupported_capability"));
    assert_eq!(ctl.taps.load(Ordering::SeqCst), 0);
    assert_eq!(ctl.swipes.load(Ordering::SeqCst), 0);
}

#[test]
fn f_p2_104_validate_task_params_hint_lists_pc_tasks_and_task_stop_preserves_queue_when_idle() {
    let err = CoreService::validate_task_params("UnknownTaskX", &json!({})).unwrap_err();
    assert_eq!(err.code, MaaCode::InvalidParams);
    for name in ["GenericFight", "InfrastShift", "DailyRun"] {
        assert!(
            err.message.contains(name),
            "expected `{name}` in unsupported hint: {}",
            err.message
        );
    }

    let (dir, resources, validation) = test_resources();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
    let core = CoreService::new(cfg, resources, validation, None);
    let entry = core
        .task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    let stop_err = core.task_stop().unwrap_err();
    assert_eq!(stop_err.code, MaaCode::InvalidState);
    let list = core.task_list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].task_id, entry.task_id);
    assert_eq!(list[0].state, "pending");
}
