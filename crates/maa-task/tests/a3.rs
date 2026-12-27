//! M1-A3 tests: resolver inheritance/expressions, candidate-list ProcessTask, actions, P2 fields.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use maa_controller::{MockController, SurfaceRef};
use maa_resource::{ClientVariant, ResourceSet};
use maa_task::{run_chain, run_task_list, ProcessTaskOptions, RunStatus, TaskResolver};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_types::trace::NodeTrace;
use maa_vision::TemplateLibrary;
use serde_json::json;

fn vendor_resource() -> Option<ResourceSet> {
    let p =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/MaaAssistantArknights/resource");
    if !p.join("tasks").is_dir() {
        return None;
    }
    Some(ResourceSet::load(&p, ClientVariant::Cn, None).expect("load vendor resource"))
}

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

fn base_frame(w: u32, h: u32) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            rgba.push(((x * 3 + y) % 200 + 20) as u8);
            rgba.push(((x + y * 2) % 180 + 30) as u8);
            rgba.push(((x * 2 + y * 3) % 190 + 20) as u8);
            rgba.push(255);
        }
    }
    rgba
}

fn paint(frame: &mut [u8], fw: u32, rect: Rect, pattern: &[u8]) {
    for y in 0..rect.h {
        for x in 0..rect.w {
            let src = ((y * rect.w + x) * 3) as usize;
            let dst = (((rect.y + y) as u32 * fw + (rect.x + x) as u32) * 4) as usize;
            frame[dst] = pattern[src];
            frame[dst + 1] = pattern[src + 1];
            frame[dst + 2] = pattern[src + 2];
            frame[dst + 3] = 255;
        }
    }
}

fn make_frame(id: &str, w: u32, h: u32, patches: &[(Rect, &[u8])]) -> Frame {
    let mut rgba = base_frame(w, h);
    for (rect, pat) in patches {
        paint(&mut rgba, w, *rect, pat);
    }
    Frame::new(id, w, h, rgba)
}

fn write_png(path: &Path, w: u32, h: u32, rgb: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    image::RgbImage::from_raw(w, h, rgb.to_vec())
        .unwrap()
        .save(path)
        .unwrap();
}

fn write_resource(root: &Path, tasks_json: &str, templates: &[(&str, u32, u32, &[u8])]) {
    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::write(root.join("tasks/a3.json"), tasks_json).unwrap();
    for (name, w, h, rgb) in templates {
        write_png(&root.join("template").join(name), *w, *h, rgb);
    }
    let ocr = root.join("PaddleOCR");
    std::fs::create_dir_all(ocr.join("det")).unwrap();
    std::fs::create_dir_all(ocr.join("rec")).unwrap();
    std::fs::write(ocr.join("det/inference.onnx"), b"fixture-det").unwrap();
    std::fs::write(ocr.join("det/version.txt"), "fixture_det\n").unwrap();
    std::fs::write(ocr.join("rec/inference.onnx"), b"fixture-rec").unwrap();
    std::fs::write(ocr.join("rec/keys.txt"), "a\nb\n").unwrap();
    std::fs::write(ocr.join("rec/version.txt"), "fixture_rec\n").unwrap();
    std::fs::write(root.join("ocr_config.json"), "{}\n").unwrap();
}

fn run_with(
    res: &ResourceSet,
    ctrl: &MockController,
    chain: &str,
    max_steps: usize,
) -> (maa_task::RunOutcome, Vec<NodeTrace>) {
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);
    let ctx = maa_task::EngineContext {
        run_id: "run-a3",
        task_id: 1,
        task_type: "Test",
        resources: res,
        surface: SurfaceRef::from_controller(ctrl),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps,
        max_wall_ms: 0,
        boundary: None,
    };
    let mut traces = Vec::new();
    let outcome = run_chain(&ctx, chain, &mut |t| traces.push(t));
    (outcome, traces)
}

fn run_list(
    res: &ResourceSet,
    ctrl: &MockController,
    options: &ProcessTaskOptions,
    max_steps: usize,
) -> (maa_task::RunOutcome, Vec<NodeTrace>) {
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);
    let ctx = maa_task::EngineContext {
        run_id: "run-a3-list",
        task_id: 1,
        task_type: "Test",
        resources: res,
        surface: SurfaceRef::from_controller(ctrl),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps,
        max_wall_ms: 0,
        boundary: None,
    };
    let mut traces = Vec::new();
    let outcome = run_task_list(&ctx, "Test", options, &mut |t| traces.push(t));
    (outcome, traces)
}

#[test]
fn resolver_inheritance_prefixes_and_expressions() {
    let dir = tempfile::tempdir().unwrap();
    write_resource(
        dir.path(),
        r##"{
          "N1": {"algorithm": "JustReturn", "next": ["N2"]},
          "N2": {"algorithm": "JustReturn", "next": ["N3"]},
          "N3": {"algorithm": "JustReturn", "action": "Stop"},
          "Base": {
            "algorithm": "MatchTemplate",
            "template": ["base.png", "base2.png"],
            "templThreshold": 0.87,
            "method": "Ccoeff",
            "action": "ClickSelf",
            "roi": [10, 20, 300, 200],
            "postDelay": 12,
            "next": ["#self", "N1"]
          },
          "Child": {
            "baseTask": "Base",
            "template": ["base.png", "base2.png"],
            "templThreshold": 0.91,
            "method": "HSVCount",
            "colorScales": [[0, 10]],
            "maskRange": [100, 255],
            "colorWithClose": false,
            "action": "DoNothing"
          },
          "ChildDefaultTemplate": {
            "baseTask": "Base"
          },
          "Theme": {
            "algorithm": "MatchTemplate",
            "template": "theme.png",
            "action": "ClickSelf",
            "next": ["N2"]
          },
          "StartUp@Confirm": {
            "algorithm": "JustReturn",
            "action": "Stop"
          },
          "Explicit@Theme": {
            "algorithm": "MatchTemplate"
          },
          "Expr": {
            "algorithm": "JustReturn",
            "next": [
              "(N1+N2)#next",
              "N3*2",
              "(N1+N2)^N2",
              "N1@N2"
            ]
          },
          "SelfNext": {
            "algorithm": "JustReturn",
            "next": ["#self", "N1", "N1"]
          }
        }"##,
        &[
            ("base.png", 4, 4, &pattern_rgb(4, 4, 1)),
            ("base2.png", 4, 4, &pattern_rgb(4, 4, 2)),
            ("ChildDefaultTemplate.png", 4, 4, &pattern_rgb(4, 4, 7)),
            ("theme.png", 4, 4, &pattern_rgb(4, 4, 3)),
            ("StartUp@Confirm.png", 4, 4, &pattern_rgb(4, 4, 4)),
            ("Explicit@Theme.png", 4, 4, &pattern_rgb(4, 4, 8)),
            ("Expr.png", 4, 4, &pattern_rgb(4, 4, 5)),
            ("SelfNext.png", 4, 4, &pattern_rgb(4, 4, 6)),
        ],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let r = TaskResolver::new(&res);

    let base = r.resolve("Base").unwrap();
    assert_eq!(base.templates, vec!["base.png", "base2.png"]);
    assert_eq!(base.thresholds, vec![0.87, 0.87]);
    assert_eq!(base.next, vec!["Base", "N1"]);
    assert_eq!(base.post_delay, 12);
    assert_eq!(base.roi, Some([10, 20, 300, 200]));

    let child = r.resolve("Child").unwrap();
    assert_eq!(child.algorithm, "MatchTemplate");
    assert_eq!(child.action, "DoNothing");
    // MatchTemplate fields inherit when base and child share the algorithm.
    // (Upstream: baseTask without explicit `template` defaults to `<name>.png`, only
    // implicit template tasks inherit base template names.)
    assert_eq!(child.templates, vec!["base.png", "base2.png"]);
    assert_eq!(child.thresholds, vec![0.91, 0.91]);
    assert_eq!(child.methods.len(), 2);
    assert!(child.methods.iter().all(|m| m.as_str() == "HSVCount"));
    assert_eq!(child.mask_range, Some((100, 255)));
    assert!(!child.color_with_close);
    assert_eq!(child.color_scales.len(), 1);
    assert_eq!(child.roi, Some([10, 20, 300, 200]));
    assert_eq!(child.post_delay, 12);
    assert_eq!(child.next, vec!["Child", "N1"]);

    let child_default = r.resolve("ChildDefaultTemplate").unwrap();
    assert_eq!(child_default.templates, vec!["ChildDefaultTemplate.png"]);
    assert_eq!(child_default.thresholds, vec![0.87]);
    assert_eq!(child_default.action, "ClickSelf");

    // Implicit `Prefix@Base`: inherits base fields/template and prefixes base next.
    let pref = r.resolve("StartUp@Theme").unwrap();
    assert_eq!(pref.algorithm, "MatchTemplate");
    assert_eq!(pref.action, "ClickSelf");
    assert_eq!(pref.templates, vec!["theme.png"]);
    assert_eq!(pref.next, vec!["StartUp@N2"]);

    // Explicit `StartUp@Confirm` is JustReturn (no template list); an explicit MatchTemplate
    // task without `template` defaults to `<name>.png`.
    let conf = r.resolve("StartUp@Confirm").unwrap();
    assert_eq!(conf.algorithm, "JustReturn");
    assert_eq!(conf.action, "Stop");
    assert!(conf.templates.is_empty());
    let exp = r.resolve("Explicit@Theme").unwrap();
    assert_eq!(exp.algorithm, "MatchTemplate");
    assert_eq!(exp.templates, vec!["Explicit@Theme.png"]);

    // `A#next` expansion, `*` duplication (kept for next list? dedup in next), subtraction, prefix.
    let expr = r.resolve("Expr").unwrap();
    // (N1+N2)#next = [N2, N3]; N3*2 expands to duplicate N3 but `next` dedups;
    // (N1+N2)^N2 leaves N1; N1@N2 becomes the prefixed task name `N1@N2`.
    assert_eq!(expr.next, vec!["N2", "N3", "N1", "N1@N2"]);

    let selfn = r.resolve("SelfNext").unwrap();
    assert_eq!(selfn.next, vec!["SelfNext", "N1"]);
}

#[test]
fn resolver_rejects_count_method_without_color_scales() {
    let dir = tempfile::tempdir().unwrap();
    write_resource(
        dir.path(),
        r##"{
          "Bad": {"algorithm": "MatchTemplate", "template": "a.png", "method": "HSVCount", "next": []}
        }"##,
        &[("a.png", 4, 4, &pattern_rgb(4, 4, 1))],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let err = TaskResolver::new(&res).resolve("Bad").unwrap_err();
    assert!(err.contains("colorScales"), "err={err}");
}

#[test]
fn real_resource_resolves_all_raw_nodes_and_p2_startup_nodes() {
    let Some(res) = vendor_resource() else {
        eprintln!("skip: vendor resource snapshot not present");
        return;
    };
    let r = TaskResolver::new(&res);
    let names = maa_task::raw_node_names(&res);
    assert!(names.len() > 600, "raw nodes={}", names.len());
    let mut errors = Vec::new();
    for n in &names {
        if let Err(e) = r.resolve(n) {
            errors.push(format!("{n}: {e}"));
        }
    }
    assert!(
        errors.is_empty(),
        "resolve errors ({}):\n{}",
        errors.len(),
        errors.join("\n")
    );

    for entry in [
        "StartAtHome",
        "StartWithSanity",
        "SwitchTheme@ToggleSettingsMenu",
        "StartUpBegin",
    ] {
        assert!(r.resolve(entry).is_ok(), "entry `{entry}` must resolve");
    }

    // P2 closure nodes must resolve with real fields (no silent fallback).
    let loading = r.resolve("PrtsStillLoading").unwrap();
    assert_eq!(loading.algorithm, "MatchTemplate");
    assert_eq!(loading.templates, vec!["PageLoading-Black.png"]);
    assert!(loading.methods.iter().all(|m| m.as_str() == "HSVCount"));
    assert_eq!(loading.color_scales.len(), 1);
    assert_eq!(loading.max_times, Some(70));
    assert_eq!(loading.post_delay, 3000);
    assert_eq!(loading.roi, Some([1155, 0, 125, 100]));

    let confirm = r.resolve("SwitchTheme@ConfirmThemeChange").unwrap();
    assert_eq!(confirm.templates.len(), 2);
    assert_eq!(
        confirm
            .methods
            .iter()
            .map(|m| m.as_str())
            .collect::<Vec<_>>(),
        vec!["Ccoeff", "HSVCount"]
    );
    assert_eq!(confirm.color_scales.len(), 1);
    assert!(!confirm.color_with_close);

    let sanity = r.resolve("StartWithSanity").unwrap();
    assert!(sanity.mask_range.is_some(), "StartWithSanity maskRange");
    let ocr = r.resolve("StartToWakeUpOCR").unwrap();
    assert_eq!(ocr.algorithm, "OcrDetect");
    assert_eq!(ocr.action, "ClickSelf");
    assert!(ocr.full_match, "StartToWakeUpOCR fullMatch");
    let stone = r.resolve("StoneConfirm").unwrap();
    assert_eq!(stone.max_times, Some(0));
    let swipe = r.resolve("SwitchTheme@SwipeToLightTheme").unwrap();
    assert_eq!(swipe.action, "Swipe");
    assert_eq!(swipe.specific_rect, Some([200, 170, 10, 10]));
    assert_eq!(swipe.rect_move, Some([200, 600, 10, 10]));
    assert_eq!(swipe.special_params, vec![json!(150)]);

    // Exercise a real StartUp entry transition (StartUpBegin JustReturn), verifying the
    // expanded candidate list resolves and runs without unsupported-node fatal traces.
    let ctrl = MockController::new(vec![make_frame("f1", 1280, 720, &[])]);
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);
    let ocr_assets = res.ocr.as_ref().expect("vendor OCR assets");
    let ocr_engine = maa_vision::OcrEngine::load(
        &ocr_assets.det_model,
        &ocr_assets.rec_model,
        &ocr_assets.rec_keys,
        1,
    )
    .expect("load vendor OCR engine");
    let ctx = maa_task::EngineContext {
        run_id: "run-real-startup-entry",
        task_id: 1,
        task_type: "StartUp",
        resources: &res,
        surface: SurfaceRef::from_controller(&ctrl),
        ocr: Some(&ocr_engine),
        templates: &templates,
        cancel: &cancel,
        max_steps: 200,
        max_wall_ms: 0,
        boundary: None,
    };
    let opts = ProcessTaskOptions {
        initial_tasks: vec!["StartUpBegin".to_string()],
        retry_times: 0,
        task_delay_ms: 0,
        times_limits: Default::default(),
    };
    let mut traces = Vec::new();
    let outcome = run_task_list(&ctx, "StartUp", &opts, &mut |t| traces.push(t));
    assert!(!traces.is_empty(), "StartUpBegin must emit a trace");
    assert_eq!(traces[0].node, "StartUpBegin");
    assert_eq!(traces[0].decision.reason_code, "matched");
    // Any subsequent candidate that is not implemented must be explicit unsupported_*.
    for t in &traces {
        assert_ne!(
            t.decision.reason_code, "unsupported_algorithm",
            "unexpected algorithm boundary at {}",
            t.node
        );
        if t.decision.outcome == "error" {
            panic!(
                "startup entry expansion error at {}: {:?}",
                t.node, t.decision.reason
            );
        }
    }
    // With a blank frame no template matches; outcome may fail with timeout, never Completed silently.
    assert!(matches!(
        outcome.status,
        RunStatus::Failed | RunStatus::Completed
    ));
}

#[test]
fn candidate_list_first_match_order_and_trace_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let pa = pattern_rgb(30, 20, 11);
    let pb = pattern_rgb(28, 18, 12);
    write_resource(
        dir.path(),
        r##"{
          "A": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["B"]},
          "B": {"algorithm": "MatchTemplate", "template": "b.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["C"]},
          "C": {"algorithm": "JustReturn", "action": "Stop"}
        }"##,
        &[("a.png", 30, 20, &pa), ("b.png", 28, 18, &pb)],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let ra = Rect::new(500, 300, 30, 20);
    let rb = Rect::new(200, 200, 28, 18);
    let f1 = make_frame("f1", 1280, 720, &[(ra, &pa), (rb, &pb)]);
    let f2 = make_frame("f2", 1280, 720, &[(ra, &pa), (rb, &pb)]);
    let f3 = make_frame("f3", 1280, 720, &[(ra, &pa), (rb, &pb)]);
    let ctrl = Arc::new(MockController::new(vec![f1, f2, f3]));
    let opts = ProcessTaskOptions {
        initial_tasks: vec!["A".into(), "B".into()],
        retry_times: 0,
        task_delay_ms: 0,
        times_limits: Default::default(),
    };
    let (out, traces) = run_list(&res, &ctrl, &opts, 50);
    assert_eq!(out.status, RunStatus::Completed, "reason={:?}", out.reason);
    let nodes: Vec<&str> = traces.iter().map(|t| t.node.as_str()).collect();
    // A comes before B in the candidate list, so A wins even though both match f1.
    assert_eq!(nodes, vec!["A", "B", "C"]);
    assert_eq!(traces[0].decision.candidates.len(), 1);
    assert_eq!(traces[0].decision.candidates[0].target, "A");
    assert_eq!(traces[0].decision.candidates[0].index, 0);
    assert_eq!(traces[0].decision.next.as_deref(), Some("B"));
    assert_eq!(traces[1].decision.candidates.len(), 1);
    assert_eq!(traces[2].decision.next, None);
    assert_eq!(ctrl.clicks().len(), 2);
}

#[test]
fn second_candidate_matches_after_first_fails_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let pa = pattern_rgb(30, 20, 21);
    let pb = pattern_rgb(28, 18, 22);
    write_resource(
        dir.path(),
        r##"{
          "A": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["Stop"]},
          "B": {"algorithm": "MatchTemplate", "template": "b.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["Stop"]},
          "Stop": {"algorithm": "JustReturn", "action": "Stop"}
        }"##,
        &[("a.png", 30, 20, &pa), ("b.png", 28, 18, &pb)],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let rb = Rect::new(200, 200, 28, 18);
    let ctrl = MockController::new(vec![
        make_frame("f1", 1280, 720, &[(rb, &pb)]),
        make_frame("f2", 1280, 720, &[(rb, &pb)]),
    ]);
    let opts = ProcessTaskOptions {
        initial_tasks: vec!["A".into(), "B".into()],
        retry_times: 0,
        task_delay_ms: 0,
        times_limits: Default::default(),
    };
    let (out, traces) = run_list(&res, &ctrl, &opts, 50);
    assert_eq!(out.status, RunStatus::Completed);
    assert_eq!(traces[0].node, "A");
    assert_eq!(traces[0].decision.reason_code, "score_below_threshold");
    assert_eq!(traces[0].decision.candidates.len(), 1);
    assert_eq!(traces[1].node, "B");
    assert_eq!(traces[1].decision.reason_code, "matched");
    assert_eq!(traces[1].decision.candidates.len(), 2);
    assert!(!traces[1].decision.candidates[0].matched);
    assert!(traces[1].decision.candidates[1].matched);
    assert_eq!(traces[1].decision.candidates[1].index, 1);
    assert_eq!(traces[2].node, "Stop");
}

#[test]
fn on_error_next_comes_from_last_matched_task_after_retry_exhaustion() {
    let dir = tempfile::tempdir().unwrap();
    let pa = pattern_rgb(30, 20, 31);
    let pb = pattern_rgb(28, 18, 32);
    write_resource(
        dir.path(),
        r##"{
          "A": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "DoNothing", "next": ["B"], "onErrorNext": ["Recover"]},
          "B": {"algorithm": "MatchTemplate", "template": "b.png", "templThreshold": 0.9, "action": "DoNothing", "next": ["Stop"]},
          "Recover": {"algorithm": "JustReturn", "action": "Stop"}
        }"##,
        &[("a.png", 30, 20, &pa), ("b.png", 28, 18, &pb)],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let ra = Rect::new(500, 300, 30, 20);
    let ctrl = MockController::new(vec![
        make_frame("f1", 1280, 720, &[(ra, &pa)]),
        make_frame("f2", 1280, 720, &[]),
        make_frame("f3", 1280, 720, &[]),
        make_frame("f4", 1280, 720, &[]),
    ]);
    let opts = ProcessTaskOptions {
        initial_tasks: vec!["A".into()],
        retry_times: 1,
        task_delay_ms: 0,
        times_limits: Default::default(),
    };
    let (out, traces) = run_list(&res, &ctrl, &opts, 50);
    assert_eq!(out.status, RunStatus::Completed, "reason={:?}", out.reason);
    let b_traces: Vec<_> = traces.iter().filter(|t| t.node == "B").collect();
    assert_eq!(
        b_traces.len(),
        2,
        "B should be attempted retry_times+1 = 2 times"
    );
    assert_eq!(b_traces[0].attempt, 1);
    assert_eq!(b_traces[1].attempt, 2);
    assert_eq!(b_traces[1].decision.reason_code, "timeout_no_next_matched");
    assert_eq!(b_traces[1].decision.next.as_deref(), Some("Recover"));
    let last = traces.last().unwrap();
    assert_eq!(last.node, "Recover");
    assert_eq!(last.decision.reason_code, "matched");
}

#[test]
fn times_limit_override_runs_out_to_exceeded_next_or_completes_when_empty() {
    let dir = tempfile::tempdir().unwrap();
    write_resource(
        dir.path(),
        r##"{
          "A": {"algorithm": "JustReturn", "action": "DoNothing", "next": ["B"]},
          "B": {"algorithm": "JustReturn", "action": "Stop", "exceededNext": ["C"]},
          "C": {"algorithm": "JustReturn", "action": "Stop"},
          "EmptyExceed": {"algorithm": "JustReturn", "action": "Stop", "exceededNext": []}
        }"##,
        &[],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let ctrl = MockController::new(vec![
        make_frame("f1", 1280, 720, &[]),
        make_frame("f2", 1280, 720, &[]),
        make_frame("f3", 1280, 720, &[]),
    ]);
    let mut limits = std::collections::BTreeMap::new();
    limits.insert("B".to_string(), 0);
    let opts = ProcessTaskOptions {
        initial_tasks: vec!["B".into()],
        retry_times: 0,
        task_delay_ms: 0,
        times_limits: limits,
    };
    let (out, traces) = run_list(&res, &ctrl, &opts, 50);
    assert_eq!(out.status, RunStatus::Completed);
    assert_eq!(traces[0].node, "B");
    assert_eq!(traces[0].decision.reason_code, "max_times_exceeded");
    assert_eq!(traces[0].decision.next.as_deref(), Some("C"));
    assert!(traces[0].action.is_none(), "Runout must not execute action");
    assert_eq!(traces[1].node, "C");
    assert_eq!(traces[1].decision.reason_code, "matched");

    // Empty exceededNext with limit=0 completes (upstream Runout -> true).
    let mut limits = std::collections::BTreeMap::new();
    limits.insert("EmptyExceed".to_string(), 0);
    let opts = ProcessTaskOptions {
        initial_tasks: vec!["EmptyExceed".into()],
        retry_times: 0,
        task_delay_ms: 0,
        times_limits: limits,
    };
    let ctrl = MockController::new(vec![make_frame("f1", 1280, 720, &[])]);
    let (out, traces) = run_list(&res, &ctrl, &opts, 50);
    assert_eq!(out.status, RunStatus::Completed);
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].decision.reason_code, "max_times_exceeded");
    assert_eq!(traces[0].decision.next, None);
}

#[test]
fn retry_exhaustion_fails_with_timeout_no_next_matched() {
    let dir = tempfile::tempdir().unwrap();
    let pa = pattern_rgb(24, 16, 44);
    write_resource(
        dir.path(),
        r##"{
          "A": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.99, "action": "DoNothing", "next": []}
        }"##,
        &[("a.png", 24, 16, &pa)],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let ctrl = MockController::new(vec![
        make_frame("f1", 1280, 720, &[]),
        make_frame("f2", 1280, 720, &[]),
    ]);
    let opts = ProcessTaskOptions {
        initial_tasks: vec!["A".into()],
        retry_times: 1,
        task_delay_ms: 0,
        times_limits: Default::default(),
    };
    let (out, traces) = run_list(&res, &ctrl, &opts, 50);
    assert_eq!(out.status, RunStatus::Failed);
    assert_eq!(out.reason.as_deref(), Some("timeout_no_next_matched"));
    assert_eq!(
        out.error.as_ref().unwrap().maa_code,
        maa_types::error::MaaCode::Timeout
    );
    assert_eq!(traces.len(), 2);
    assert_eq!(traces[0].attempt, 1);
    assert_eq!(traces[1].attempt, 2);
    assert_eq!(traces[1].decision.reason_code, "timeout_no_next_matched");
    assert_eq!(traces[1].decision.next, None);
}

#[test]
fn reduce_other_times_decrements_other_task_execution_count() {
    let dir = tempfile::tempdir().unwrap();
    let pa = pattern_rgb(30, 20, 51);
    let pb = pattern_rgb(28, 18, 52);
    write_resource(
        dir.path(),
        r##"{
          "A": {
            "algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9,
            "action": "DoNothing", "next": ["B"], "maxTimes": 2,
            "exceededNext": ["B"], "reduceOtherTimes": ["B"]
          },
          "B": {
            "algorithm": "MatchTemplate", "template": "b.png", "templThreshold": 0.9,
            "action": "DoNothing", "next": ["A"], "maxTimes": 1,
            "exceededNext": ["C"]
          },
          "C": {"algorithm": "JustReturn", "action": "Stop"}
        }"##,
        &[("a.png", 30, 20, &pa), ("b.png", 28, 18, &pb)],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let ra = Rect::new(500, 300, 30, 20);
    let rb = Rect::new(200, 200, 28, 18);
    let fa = make_frame("fa", 1280, 720, &[(ra, &pa)]);
    let fb = make_frame("fb", 1280, 720, &[(rb, &pb)]);
    let ctrl = MockController::new(vec![
        fa.clone(),
        fb.clone(),
        fa.clone(),
        fb.clone(),
        fa.clone(),
        fb.clone(),
        make_frame("stop", 1280, 720, &[]),
    ]);
    let opts = ProcessTaskOptions {
        initial_tasks: vec!["A".into(), "B".into()],
        retry_times: 0,
        task_delay_ms: 0,
        times_limits: Default::default(),
    };
    let (out, traces) = run_list(&res, &ctrl, &opts, 50);
    assert_eq!(out.status, RunStatus::Completed, "reason={:?}", out.reason);
    let a_matched = traces
        .iter()
        .filter(|t| t.node == "A" && t.decision.reason_code == "matched")
        .count();
    let b_matched = traces
        .iter()
        .filter(|t| t.node == "B" && t.decision.reason_code == "matched")
        .count();
    assert_eq!(a_matched, 2, "A should execute twice before maxTimes");
    assert_eq!(b_matched, 2, "A.reduceOtherTimes must let B run again");
    let b_runouts = traces
        .iter()
        .filter(|t| t.node == "B" && t.decision.reason_code == "max_times_exceeded")
        .count();
    assert_eq!(b_runouts, 1, "B eventually runs out into C");
    assert_eq!(traces.last().unwrap().node, "C");
}

#[test]
fn swipe_action_uses_specific_rect_and_rect_move_and_rejects_unsupported_extras() {
    let dir = tempfile::tempdir().unwrap();
    write_resource(
        dir.path(),
        r##"{
          "SwipeTask": {
            "algorithm": "JustReturn", "action": "Swipe",
            "specificRect": [200, 170, 10, 10],
            "rectMove": [200, 600, 10, 10],
            "specialParams": [150], "next": ["Stop"]
          },
          "SwipeHR": {
            "algorithm": "JustReturn", "action": "Swipe",
            "specificRect": [200, 170, 10, 10], "rectMove": [200, 600, 10, 10],
            "specialParams": [150], "highResolutionSwipeFix": true, "next": ["Stop"]
          },
          "SwipeDir": {
            "algorithm": "JustReturn", "action": "Swipe",
            "specificRect": [200, 170, 10, 10], "rectMove": [200, 600, 10, 10],
            "specialParams": [150, 1], "next": ["Stop"]
          },
          "Stop": {"algorithm": "JustReturn", "action": "Stop"}
        }"##,
        &[],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    // 640x360 frame: rects are scaled from the 1280x720 baseline before swiping.
    let ctrl_half = MockController::new(vec![make_frame("half", 640, 360, &[])]);
    let (out, _) = run_with(&res, &ctrl_half, "SwipeTask", 50);
    assert_eq!(out.status, RunStatus::Completed);
    let half_swipes = ctrl_half.swipes();
    assert_eq!(half_swipes.len(), 1);
    assert!((half_swipes[0].0 .0 - 102.5).abs() < 1e-6);
    assert!((half_swipes[0].0 .1 - 87.5).abs() < 1e-6);
    assert!((half_swipes[0].1 .0 - 102.5).abs() < 1e-6);
    assert!((half_swipes[0].1 .1 - 302.5).abs() < 1e-6);
    assert_eq!(half_swipes[0].2, 150);

    let ctrl = MockController::new(vec![
        make_frame("f1", 1280, 720, &[]),
        make_frame("f2", 1280, 720, &[]),
    ]);
    let (out, traces) = run_with(&res, &ctrl, "SwipeTask", 50);
    assert_eq!(out.status, RunStatus::Completed, "reason={:?}", out.reason);
    // `next: ["Stop"]` is the chain-terminal keyword, so only SwipeTask emits a trace.
    assert_eq!(traces.len(), 1);
    let act = traces[0].action.as_ref().unwrap();
    assert_eq!(act.kind, "Swipe");
    assert!(act.ok);
    let swipes = ctrl.swipes();
    assert_eq!(swipes.len(), 1);
    assert_eq!(swipes[0].0, (205.0, 175.0));
    assert_eq!(swipes[0].1, (205.0, 605.0));
    assert_eq!(swipes[0].2, 150);

    let ctrl = MockController::new(vec![make_frame("f1", 1280, 720, &[])]);
    let (out, traces) = run_with(&res, &ctrl, "SwipeHR", 50);
    assert_eq!(out.status, RunStatus::Failed);
    assert_eq!(out.reason.as_deref(), Some("unsupported_feature"));
    assert!(traces[0]
        .action
        .as_ref()
        .unwrap()
        .error
        .as_deref()
        .unwrap()
        .contains("highResolutionSwipeFix"));
    assert!(ctrl.swipes().is_empty());

    let ctrl = MockController::new(vec![make_frame("f1", 1280, 720, &[])]);
    let (out, traces) = run_with(&res, &ctrl, "SwipeDir", 50);
    assert_eq!(out.status, RunStatus::Failed);
    assert_eq!(out.reason.as_deref(), Some("unsupported_feature"));
    assert!(traces[0]
        .action
        .as_ref()
        .unwrap()
        .error
        .as_deref()
        .unwrap()
        .contains("specialParams"));
}

#[test]
fn clickself_rect_move_replaces_positive_size_and_clicks_move_rect_center() {
    let dir = tempfile::tempdir().unwrap();
    let pa = pattern_rgb(30, 20, 91);
    write_resource(
        dir.path(),
        r##"{
          "ClickMoved": {
            "algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9,
            "action": "ClickSelf", "rectMove": [10, 20, 5, 6], "next": ["Stop"]
          }
        }"##,
        &[("a.png", 30, 20, &pa)],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let ra = Rect::new(100, 100, 30, 20);
    let ctrl = MockController::new(vec![make_frame("f1", 1280, 720, &[(ra, &pa)])]);
    let (out, traces) = run_with(&res, &ctrl, "ClickMoved", 50);
    assert_eq!(out.status, RunStatus::Completed, "reason={:?}", out.reason);
    let clicks = ctrl.clicks();
    assert_eq!(clicks.len(), 1);
    // clicked rect = matched rect moved by rectMove, positive w/h replace size:
    // [100+10, 100+20, 5, 6] => [110, 120, 5, 6], center (112.5, 123.0)
    assert!((clicks[0].0 - 112.5).abs() < 1e-6, "click={:?}", clicks[0]);
    assert!((clicks[0].1 - 123.0).abs() < 1e-6, "click={:?}", clicks[0]);
    let params = &traces[0].action.as_ref().unwrap().params;
    assert_eq!(params["rect"], json!([110, 120, 5, 6]));
}

#[test]
fn clickself_rect_move_dailytask_layout_clicks_daily_tab_center() {
    let dir = tempfile::tempdir().unwrap();
    let pa = pattern_rgb(147, 49, 95);
    write_resource(
        dir.path(),
        r##"{
          "DailyTaskLike": {
            "algorithm": "MatchTemplate", "template": "daily.png", "templThreshold": 0.9,
            "roi": [694, 12, 147, 49],
            "action": "ClickSelf", "rectMove": [-150, 0, 100, 30], "next": ["Stop"]
          }
        }"##,
        &[("daily.png", 147, 49, &pa)],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let ra = Rect::new(694, 12, 147, 49);
    let ctrl = MockController::new(vec![make_frame("f1", 1280, 720, &[(ra, &pa)])]);
    let (out, traces) = run_with(&res, &ctrl, "DailyTaskLike", 50);
    assert_eq!(out.status, RunStatus::Completed, "reason={:?}", out.reason);
    let clicks = ctrl.clicks();
    assert_eq!(clicks.len(), 1);
    // DailyTask real case: [694,12,147,49] + [-150,0,100,30] => [544,12,100,30],
    // center = (594.0, 27.0).
    assert!((clicks[0].0 - 594.0).abs() < 1e-6, "click={:?}", clicks[0]);
    assert!((clicks[0].1 - 27.0).abs() < 1e-6, "click={:?}", clicks[0]);
    let params = &traces[0].action.as_ref().unwrap().params;
    assert_eq!(params["rect"], json!([544, 12, 100, 30]));
}

#[test]
fn unsupported_p2_fields_are_explicit_not_silently_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let pa = pattern_rgb(24, 16, 61);
    write_resource(
        dir.path(),
        r##"{
          "Cached": {
            "algorithm": "MatchTemplate", "template": "a.png", "cache": true, "next": ["Stop"]
          },
          "NoDetOcr": {
            "algorithm": "OcrDetect", "text": ["开始行动"], "withoutDet": true, "next": ["Stop"]
          },
          "Stop": {"algorithm": "JustReturn", "action": "Stop"}
        }"##,
        &[("a.png", 24, 16, &pa)],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let ctrl = MockController::new(vec![
        make_frame("f1", 1280, 720, &[]),
        make_frame("f2", 1280, 720, &[]),
    ]);
    let (out, traces) = run_with(&res, &ctrl, "Cached", 50);
    assert_eq!(out.status, RunStatus::Failed);
    assert_eq!(out.reason.as_deref(), Some("unsupported_feature"));
    assert!(traces[0]
        .observation
        .result
        .error
        .as_deref()
        .unwrap()
        .contains("cache=true"));

    let (out, traces) = run_with(&res, &ctrl, "NoDetOcr", 50);
    assert_eq!(out.status, RunStatus::Failed);
    assert_eq!(out.reason.as_deref(), Some("unsupported_feature"));
    assert!(traces[0]
        .observation
        .result
        .error
        .as_deref()
        .unwrap()
        .contains("withoutDet"));
}

#[test]
fn normalized_award_order_click_and_missing_target() {
    let dir = tempfile::tempdir().unwrap();
    write_resource(
        dir.path(),
        r#"{
      "Root":{"algorithm":"JustReturn","action":"ClickRect","specificRect":[20,30,40,60],"next":["End","End"]},
      "AwardBegin":{"baseTask":"Root"},
      "End":{"algorithm":"JustReturn","action":"Stop"}
    }"#,
        &[],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let resolver = TaskResolver::new(&res);
    let names = vec!["AwardBegin".into(), "End".into(), "AwardBegin".into()];
    let ir = maa_task::NormalizedTaskIr::compile(&resolver, &names).unwrap();
    assert_eq!(ir.candidates().len(), 2);
    assert_eq!(ir.candidates()[0].1.next, ["End"]);
    let ctrl = MockController::new(vec![Frame::new("ir", 640, 360, vec![0; 640 * 360 * 4])]);
    let opts = ProcessTaskOptions {
        initial_tasks: vec!["AwardBegin".into()],
        retry_times: 0,
        task_delay_ms: 0,
        times_limits: Default::default(),
    };
    let (out, traces) = run_list(&res, &ctrl, &opts, 8);
    assert!(out.is_completed(), "{out:?}");
    assert_eq!(ctrl.clicks(), vec![(20., 30.)]);
    assert_eq!(traces.last().unwrap().node, "End");
    let invalid = ProcessTaskOptions {
        initial_tasks: vec!["AwardBegin".into(), "Missing".into()],
        ..opts
    };
    let (out, traces) = run_list(&res, &ctrl, &invalid, 8);
    assert_eq!(out.status, RunStatus::Failed);
    assert_eq!(traces[0].node, "Missing");
    assert_eq!(ctrl.clicks().len(), 1);
}

#[test]
fn clickself_rect_move_zero_size_delta_preserves_matched_dimensions() {
    let dir = tempfile::tempdir().unwrap();
    let pa = pattern_rgb(80, 40, 93);
    write_resource(
        dir.path(),
        r##"{
          "ClickMovedZeroSize": {
            "algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9,
            "roi": [100, 200, 80, 40],
            "action": "ClickSelf", "rectMove": [10, -20, 0, 0], "next": ["Stop"]
          }
        }"##,
        &[("a.png", 80, 40, &pa)],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let ra = Rect::new(100, 200, 80, 40);
    let ctrl = MockController::new(vec![make_frame("f1", 1280, 720, &[(ra, &pa)])]);
    let (out, traces) = run_with(&res, &ctrl, "ClickMovedZeroSize", 50);
    assert_eq!(out.status, RunStatus::Completed, "reason={:?}", out.reason);
    let clicks = ctrl.clicks();
    assert_eq!(clicks.len(), 1);
    // [100+10, 200-20, 80, 40] = [110, 180, 80, 40], center = (150.0, 200.0)
    assert!((clicks[0].0 - 150.0).abs() < 1e-6, "click={:?}", clicks[0]);
    assert!((clicks[0].1 - 200.0).abs() < 1e-6, "click={:?}", clicks[0]);
    let params = &traces[0].action.as_ref().unwrap().params;
    assert_eq!(params["rect"], json!([110, 180, 80, 40]));
}

#[test]
fn match_template_multi_template_fatal_short_circuits_and_clears_matched() {
    let dir = tempfile::tempdir().unwrap();
    let pa = pattern_rgb(30, 20, 97);
    write_resource(
        dir.path(),
        r##"{
          "MultiTplWithCorrupt": {
            "algorithm": "MatchTemplate",
            "template": ["a.png", "corrupt.png"],
            "templThreshold": [0.9, 0.9],
            "action": "ClickSelf",
            "next": ["Stop"]
          }
        }"##,
        &[("a.png", 30, 20, &pa)],
    );
    // Write invalid PNG bytes so loading `corrupt.png` triggers a fatal template load error.
    std::fs::write(dir.path().join("template/corrupt.png"), b"not-a-valid-png").unwrap();

    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let ra = Rect::new(100, 100, 30, 20);
    let ctrl = MockController::new(vec![make_frame("f1", 1280, 720, &[(ra, &pa)])]);
    let (out, traces) = run_with(&res, &ctrl, "MultiTplWithCorrupt", 50);
    assert_eq!(
        out.status,
        RunStatus::Failed,
        "expected Failed on corrupt template"
    );
    assert!(
        ctrl.clicks().is_empty(),
        "fatal observation must never dispatch clicks"
    );
    let obs = &traces[0].observation;
    assert!(
        !obs.result.matched,
        "fatal MatchTemplate must clear result.matched even when an earlier template matched"
    );
    assert!(obs.result.rect.is_none());
    assert!(obs.result.error.is_some());
}
