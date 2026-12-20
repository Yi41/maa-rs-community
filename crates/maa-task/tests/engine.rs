//! M0 ProcessTask engine tests: fixture resource + scripted MockController frames, no device.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use maa_controller::{MockController, SurfaceRef};
use maa_resource::{ClientVariant, ResourceSet};
use maa_task::{run_chain, EngineContext, RunStatus};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_types::trace::NodeTrace;
use maa_vision::TemplateLibrary;
use serde_json::Value;

fn write_png(path: &Path, w: u32, h: u32, rgb: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    image::RgbImage::from_raw(w, h, rgb.to_vec())
        .unwrap()
        .save(path)
        .unwrap();
}

/// Deterministic, non-repeating RGB pattern (avoids ambiguous matches on flat colours).
fn pattern_rgb(w: u32, h: u32, seed: u32) -> Vec<u8> {
    let mut s = seed.wrapping_mul(2654435761).wrapping_add(12345);
    let mut out = Vec::with_capacity((w * h * 3) as usize);
    for _ in 0..(w * h) {
        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        let r = (s >> 24) as u8;
        let g = (s >> 16) as u8;
        let b = (s >> 8) as u8;
        out.push(r | 0x20);
        out.push(g ^ 0x5A);
        out.push(b.wrapping_add(0x33));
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

fn write_fixture_resource(root: &Path, tasks_json: &str, templates: &[(&str, u32, u32, &[u8])]) {
    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::write(root.join("tasks/fixture.json"), tasks_json).unwrap();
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

fn run(
    res: &ResourceSet,
    ctrl: &MockController,
    chain: &str,
) -> (maa_task::RunOutcome, Vec<NodeTrace>) {
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "run-fixture",
        task_id: 1,
        task_type: "Fixture",
        resources: res,
        surface: SurfaceRef::from_controller(ctrl),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 50,
        max_wall_ms: 0,
        boundary: None,
    };
    let mut traces = Vec::new();
    let outcome = run_chain(&ctx, chain, &mut |t| traces.push(t));
    (outcome, traces)
}

#[test]
fn three_node_chain_with_retry_and_clickself() {
    let dir = tempfile::tempdir().unwrap();
    let pat_a = pattern_rgb(36, 24, 1);
    let pat_b = pattern_rgb(30, 20, 2);
    write_fixture_resource(
        dir.path(),
        r#"{
          "Start": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["Middle"]},
          "Middle": {"algorithm": "MatchTemplate", "template": "b.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["Finish"]},
          "Finish": {"algorithm": "JustReturn", "action": "Stop"}
        }"#,
        &[("a.png", 36, 24, &pat_a), ("b.png", 30, 20, &pat_b)],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();

    let rect_a = Rect::new(600, 300, 36, 24);
    let rect_b = Rect::new(100, 100, 30, 20);
    // frame 1: A present → Start matched, next Middle
    // frame 2: B absent (only A) → Middle unmatched attempt 1
    // frame 3: B present → Middle matched attempt 2, next Finish
    // frame 4: any frame → Finish JustReturn + Stop
    let f1 = make_frame("f1", 1280, 720, &[(rect_a, &pat_a)]);
    let f2 = make_frame("f2", 1280, 720, &[(rect_a, &pat_a)]);
    let f3 = make_frame("f3", 1280, 720, &[(rect_a, &pat_a), (rect_b, &pat_b)]);
    let f4 = make_frame("f4", 1280, 720, &[(rect_a, &pat_a), (rect_b, &pat_b)]);
    let ctrl = MockController::new(vec![f1, f2, f3, f4]);

    let (outcome, traces) = run(&res, &ctrl, "Start");
    assert_eq!(
        outcome.status,
        RunStatus::Completed,
        "outcome: {:?}",
        outcome
    );
    assert_eq!(outcome.steps, 4);
    assert_eq!(traces.len(), 4);

    // trace 0: Start matched → ClickSelf at the centre of A
    let t0 = &traces[0];
    assert_eq!(t0.node, "Start");
    assert_eq!(t0.attempt, 1);
    assert_eq!(t0.decision.outcome, "matched");
    assert_eq!(t0.decision.next.as_deref(), Some("Middle"));
    assert!(t0.observation.result.matched);
    let score0 = t0.observation.result.score.unwrap();
    assert!(score0 >= 0.9, "score {score0}");
    assert_eq!(
        t0.observation.result.rect.unwrap().to_array(),
        [600, 300, 36, 24]
    );
    let act0 = t0.action.as_ref().unwrap();
    assert_eq!(act0.kind, "ClickSelf");
    assert!(act0.ok);
    assert_eq!(act0.point, Some([618.0, 312.0]));

    // trace 1: Middle unmatched attempt 1 → score_below_threshold → retry same node
    let t1 = &traces[1];
    assert_eq!(t1.node, "Middle");
    assert_eq!(t1.attempt, 1);
    assert_eq!(t1.decision.outcome, "unmatched");
    assert_eq!(t1.decision.reason_code, "score_below_threshold");
    assert_eq!(t1.decision.next.as_deref(), Some("Middle"));
    assert!(t1.action.is_none());
    assert!(t1.observation.result.score.unwrap() < 0.9);

    // trace 2: Middle unmatched? no — attempt 2 matched on frame 3
    let t2 = &traces[2];
    assert_eq!(t2.node, "Middle");
    assert_eq!(t2.attempt, 2);
    assert_eq!(t2.decision.outcome, "matched");
    assert_eq!(t2.decision.next.as_deref(), Some("Finish"));
    assert_eq!(t2.action.as_ref().unwrap().point, Some([115.0, 110.0]));

    // trace 3: Finish JustReturn + Stop → completed
    let t3 = &traces[3];
    assert_eq!(t3.node, "Finish");
    assert_eq!(t3.observation.algorithm, "JustReturn");
    assert_eq!(t3.action.as_ref().unwrap().kind, "Stop");
    assert!(t3.decision.next.is_none());

    // Click coordinates actually issued to the controller
    let clicks = ctrl.clicks();
    assert_eq!(clicks.len(), 2);
    assert_eq!(clicks[0], (618.0, 312.0));
    assert_eq!(clicks[1], (115.0, 110.0));

    // Trace is serialisable and carries all AI-facing fields
    let v = serde_json::to_value(&traces[1]).unwrap();
    assert_eq!(v["node"], Value::from("Middle"));
    assert_eq!(
        v["decision"]["reason_code"],
        Value::from("score_below_threshold")
    );
    assert!(v["observation"]["result"]["alternatives"].is_array());
    assert!(v["observation"]["roi"].is_null()); // no roi configured → full frame
}

#[test]
fn max_times_exceeded_follows_exceeded_next() {
    let dir = tempfile::tempdir().unwrap();
    let pat_missing = pattern_rgb(20, 16, 9);
    write_fixture_resource(
        dir.path(),
        r#"{
          "Retry": {"algorithm": "MatchTemplate", "template": "never.png", "templThreshold": 0.99, "maxTimes": 2, "exceededNext": ["Fallback"]},
          "Fallback": {"algorithm": "JustReturn", "action": "Stop"}
        }"#,
        &[("never.png", 20, 16, &pat_missing)],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let ctrl = MockController::new(vec![
        make_frame("g1", 1280, 720, &[]),
        make_frame("g2", 1280, 720, &[]),
        make_frame("g3", 1280, 720, &[]),
    ]);
    let (outcome, traces) = run(&res, &ctrl, "Retry");
    assert_eq!(
        outcome.status,
        RunStatus::Completed,
        "outcome: {:?}",
        outcome
    );
    assert_eq!(traces.len(), 3);
    assert_eq!(traces[0].decision.reason_code, "score_below_threshold");
    assert_eq!(traces[0].decision.next.as_deref(), Some("Retry"));
    assert_eq!(traces[1].attempt, 2);
    assert_eq!(traces[1].decision.reason_code, "max_times_exceeded");
    assert_eq!(traces[1].decision.next.as_deref(), Some("Fallback"));
    assert_eq!(traces[2].node, "Fallback");
    assert_eq!(traces[2].decision.outcome, "matched");
}

#[test]
fn max_times_without_exceeded_next_is_terminal_failure() {
    let dir = tempfile::tempdir().unwrap();
    let pat = pattern_rgb(20, 16, 9);
    write_fixture_resource(
        dir.path(),
        r#"{"Retry": {"algorithm": "MatchTemplate", "template": "never.png", "templThreshold": 0.99, "maxTimes": 2}}"#,
        &[("never.png", 20, 16, &pat)],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let ctrl = MockController::new(vec![
        make_frame("g1", 1280, 720, &[]),
        make_frame("g2", 1280, 720, &[]),
    ]);
    let (outcome, traces) = run(&res, &ctrl, "Retry");
    assert_eq!(outcome.status, RunStatus::Failed);
    assert_eq!(outcome.reason.as_deref(), Some("max_times_exceeded"));
    let err = outcome.error.as_ref().unwrap();
    assert_eq!(err.maa_code, maa_types::error::MaaCode::Timeout);
    assert_eq!(traces.len(), 2);
    assert_eq!(traces[1].decision.reason_code, "max_times_exceeded");
}

#[test]
fn unsupported_algorithm_is_reported_not_silently_ignored() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture_resource(
        dir.path(),
        r#"{"Fancy": {"algorithm": "FeatureMatch", "action": "Stop"}}"#,
        &[],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let ctrl = MockController::new(vec![make_frame("h1", 1280, 720, &[])]);
    let (outcome, traces) = run(&res, &ctrl, "Fancy");
    assert_eq!(outcome.status, RunStatus::Failed);
    assert_eq!(outcome.reason.as_deref(), Some("unsupported_algorithm"));
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].decision.outcome, "error");
    assert_eq!(traces[0].decision.reason_code, "unsupported_algorithm");
    assert_eq!(traces[0].decision.outcome, "error");
    assert!(traces[0]
        .observation
        .result
        .error
        .as_deref()
        .unwrap()
        .contains("FeatureMatch"));
}

#[test]
fn rois_are_scaled_from_the_1280x720_baseline() {
    let dir = tempfile::tempdir().unwrap();
    let pat_a = pattern_rgb(36, 24, 1);
    let pat_b = pattern_rgb(30, 20, 2);
    write_fixture_resource(
        dir.path(),
        r#"{
          "R": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "roi": [560, 260, 200, 120], "action": "Stop"},
          "B": {"algorithm": "MatchTemplate", "template": "b.png", "templThreshold": 0.9, "roi": [0, 0, 640, 360], "action": "Stop"}
        }"#,
        &[("a.png", 36, 24, &pat_a), ("b.png", 30, 20, &pat_b)],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    // 640x360 frame = half baseline scale; template A still matches at scaled coordinates
    let pat_a_half = {
        // the same template image is compared against a half-size frame; instead test ROI clamping math
        &pat_a
    };
    let f = make_frame(
        "r1",
        1280,
        720,
        &[(Rect::new(610, 300, 36, 24), pat_a_half)],
    );
    let ctrl = MockController::new(vec![f]);
    let (outcome, traces) = run(&res, &ctrl, "R");
    assert_eq!(outcome.status, RunStatus::Completed, "{:?}", outcome);
    let roi = traces[0].observation.roi.unwrap();
    assert_eq!(roi.to_array(), [560, 260, 200, 120]);
    assert!(traces[0].observation.result.matched);
    assert_eq!(
        traces[0].observation.result.rect.unwrap().to_array(),
        [610, 300, 36, 24]
    );

    // half-size frame: baseline ROI [0,0,640,360] scales to [0,0,320,180] (clamped to frame)
    let f2 = make_frame("r2", 640, 360, &[]);
    let ctrl2 = MockController::new(vec![f2]);
    let (_, traces2) = run(&res, &ctrl2, "B");
    assert_eq!(
        traces2[0].observation.roi.unwrap().to_array(),
        [0, 0, 320, 180]
    );
    assert!(!traces2[0].observation.result.matched);
}

#[test]
fn traces_validate_against_trace_record_schema() {
    let schema_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas/trace-record.schema.json");
    let schema: Value =
        serde_json::from_str(&std::fs::read_to_string(&schema_path).expect("trace-record schema"))
            .unwrap();
    let validator = jsonschema::validator_for(&schema).expect("compile trace schema");

    // 4-node run: matched → unmatched (score_below_threshold) → matched → Stop
    let dir = tempfile::tempdir().unwrap();
    let pat_a = pattern_rgb(36, 24, 1);
    let pat_b = pattern_rgb(30, 20, 2);
    write_fixture_resource(
        dir.path(),
        r#"{
          "Start": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["Middle"]},
          "Middle": {"algorithm": "MatchTemplate", "template": "b.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["Finish"]},
          "Finish": {"algorithm": "JustReturn", "action": "Stop"}
        }"#,
        &[("a.png", 36, 24, &pat_a), ("b.png", 30, 20, &pat_b)],
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let rect_a = Rect::new(600, 300, 36, 24);
    let rect_b = Rect::new(100, 100, 30, 20);
    let ctrl = MockController::new(vec![
        make_frame("f1", 1280, 720, &[(rect_a, &pat_a)]),
        make_frame("f2", 1280, 720, &[(rect_a, &pat_a)]),
        make_frame("f3", 1280, 720, &[(rect_a, &pat_a), (rect_b, &pat_b)]),
        make_frame("f4", 1280, 720, &[(rect_a, &pat_a), (rect_b, &pat_b)]),
    ]);
    let (outcome, traces) = run(&res, &ctrl, "Start");
    assert_eq!(outcome.status, RunStatus::Completed);
    assert!(traces.len() >= 3);
    let mut saw_matched = false;
    let mut saw_fallback = false;
    for t in &traces {
        let v = serde_json::to_value(t).unwrap();
        if let Err(e) = validator.validate(&v) {
            panic!(
                "trace does not validate against trace-record schema: {e}\n{}",
                serde_json::to_string_pretty(&v).unwrap()
            );
        }
        saw_matched |= t.decision.outcome == "matched";
        saw_fallback |= t.decision.outcome == "unmatched" || t.decision.outcome == "error";
    }
    assert!(
        saw_matched && saw_fallback,
        "need both branch-hit and failure/fallback traces"
    );

    // error trace (unsupported algorithm) must also validate
    let dir2 = tempfile::tempdir().unwrap();
    write_fixture_resource(
        dir2.path(),
        r#"{"Fancy": {"algorithm": "FeatureMatch", "action": "Stop"}}"#,
        &[],
    );
    let res2 = ResourceSet::load(dir2.path(), ClientVariant::Cn, None).unwrap();
    let ctrl2 = MockController::new(vec![make_frame("h1", 1280, 720, &[])]);
    let (outcome2, traces2) = run(&res2, &ctrl2, "Fancy");
    assert_eq!(outcome2.status, RunStatus::Failed);
    let v2 = serde_json::to_value(&traces2[0]).unwrap();
    validator
        .validate(&v2)
        .expect("error trace must validate against trace-record schema");
    eprintln!("TRACE_SCHEMA traces_checked={} -> PASS", traces.len() + 1);
}
