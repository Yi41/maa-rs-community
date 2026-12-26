//! Replay golden samples (offline, fixture resource, no vendor/, no device).
//! Status: written without a Rust toolchain; run `cargo test -p maa-replay`.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use maa_controller::{MockController, SurfaceRef};
use maa_replay::{capture_order, diff, lint, load_frames, replay, ReplaySpec};
use maa_resource::{ClientVariant, ResourceSet};
use maa_task::{run_award, run_startup, EngineContext};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_types::trace::NodeTrace;
use maa_vision::TemplateLibrary;

const W: u32 = 1280;
const H: u32 = 720;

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
    let mut rgba = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H {
        for x in 0..W {
            rgba.push(((x * 3 + y) % 200 + 20) as u8);
            rgba.push(((x + y * 2) % 180 + 30) as u8);
            rgba.push(((x * 2 + y * 3) % 190 + 20) as u8);
            rgba.push(255);
        }
    }
    for y in 0..rect.h {
        for x in 0..rect.w {
            let src = ((y * rect.w + x) * 3) as usize;
            let dst = (((rect.y + y) as u32 * W + (rect.x + x) as u32) * 4) as usize;
            rgba[dst..dst + 3].copy_from_slice(&pat[src..src + 3]);
        }
    }
    Frame::new(id, W, H, rgba)
}

/// tasks JSON + a.png (on screen) + b.png (never on screen) + stub OCR assets.
fn resource(dir: &Path, tasks: &str) -> ResourceSet {
    let root = dir.join("resource");
    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::create_dir_all(root.join("template")).unwrap();
    image::RgbImage::from_raw(36, 24, pattern_rgb(36, 24, 3))
        .unwrap()
        .save(root.join("template/a.png"))
        .unwrap();
    image::RgbImage::from_raw(36, 24, pattern_rgb(36, 24, 77))
        .unwrap()
        .save(root.join("template/b.png"))
        .unwrap();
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
    ResourceSet::load(&root, ClientVariant::Cn, None).unwrap()
}

const STARTUP: &str = r#"{
  "StartUp": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["Finish"]},
  "Finish": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "Stop"}
}"#;
const STARTUP_MUTATED: &str = r#"{
  "StartUp": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["Finish"]},
  "Finish": {"algorithm": "MatchTemplate", "template": "b.png", "templThreshold": 0.9, "action": "Stop"}
}"#;
const AWARD: &str = r#"{
  "AwardBegin": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["AwardDone"]},
  "AwardDone": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "Stop"}
}"#;

/// Distinct ids per capture, like daemon-recorded frames.
fn frames(n: usize) -> Vec<Frame> {
    let pat = pattern_rgb(36, 24, 3);
    (0..n)
        .map(|i| frame_with_patch(&format!("f{i:03}"), Rect::new(600, 300, 36, 24), &pat))
        .collect()
}

/// Live run on a MockController; returns traces, the recorded frames on disk, and clicks.
fn live(
    res: &ResourceSet,
    task_type: &str,
    dir: &Path,
) -> (Vec<NodeTrace>, std::path::PathBuf, Vec<(f64, f64)>) {
    let all = frames(24);
    let frames_dir = dir.join("frames");
    std::fs::create_dir_all(&frames_dir).unwrap();
    for f in &all {
        image::RgbaImage::from_raw(f.width, f.height, f.rgba.clone())
            .unwrap()
            .save(frames_dir.join(format!("{}.png", f.id)))
            .unwrap();
    }
    let ctrl = MockController::new(all);
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "run-golden",
        task_id: 1,
        task_type,
        resources: res,
        surface: SurfaceRef::from_controller(&ctrl),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 60,
        max_wall_ms: 0,
        boundary: None,
    };
    let mut traces = Vec::new();
    match task_type {
        "StartUp" => run_startup(&ctx, &mut |t| traces.push(t)),
        _ => run_award(&ctx, &mut |t| traces.push(t)),
    };
    assert!(!traces.is_empty());
    (traces, frames_dir, ctrl.clicks())
}

fn replay_from_disk(
    res: &ResourceSet,
    task_type: &str,
    original: &[NodeTrace],
    frames_dir: &Path,
) -> maa_replay::ReplayRun {
    let ids = capture_order(original);
    let frames = load_frames(frames_dir, &ids).unwrap();
    let templates = TemplateLibrary::new();
    replay(
        &ReplaySpec {
            resources: res,
            templates: &templates,
            ocr: None,
            task_type,
            chain: task_type,
            run_id: "run-golden",
            task_id: 1,
            max_steps: 60,
        },
        frames,
    )
}

#[test]
fn startup_replay_is_identical_and_matches_golden() {
    let dir = tempfile::tempdir().unwrap();
    let res = resource(dir.path(), STARTUP);
    let (orig, frames_dir, live_clicks) = live(&res, "StartUp", dir.path());
    // Golden decision stream for this fixture.
    let nodes: Vec<&str> = orig.iter().map(|t| t.node.as_str()).collect();
    assert_eq!(nodes, vec!["StartUp", "Finish"], "golden node sequence");
    assert!(orig.iter().all(|t| t.decision.outcome == "matched"));
    assert_eq!(
        orig[0].action.as_ref().map(|a| a.kind.as_str()),
        Some("ClickSelf")
    );

    let run = replay_from_disk(&res, "StartUp", &orig, &frames_dir);
    let report = diff(&orig, &run.traces);
    assert!(
        report.identical,
        "{}",
        serde_json::to_string_pretty(&report).unwrap()
    );
    assert!(run.outcome.is_completed());
    // The replay "would have clicked" exactly where the live run clicked; nothing was sent anywhere.
    assert_eq!(run.clicks, live_clicks);
    assert_eq!(
        run.frames_left, 0,
        "replay consumed exactly the recorded captures"
    );
}

#[test]
fn award_replay_is_identical() {
    let dir = tempfile::tempdir().unwrap();
    let res = resource(dir.path(), AWARD);
    let (orig, frames_dir, _) = live(&res, "Award", dir.path());
    assert_eq!(orig[0].node, "AwardBegin");
    let run = replay_from_disk(&res, "Award", &orig, &frames_dir);
    let report = diff(&orig, &run.traces);
    assert!(
        report.identical,
        "{}",
        serde_json::to_string_pretty(&report).unwrap()
    );
}

#[test]
fn resource_change_is_reported_at_first_divergent_decision() {
    let dir = tempfile::tempdir().unwrap();
    let res = resource(dir.path(), STARTUP);
    let (orig, frames_dir, _) = live(&res, "StartUp", dir.path());
    let mutated_dir = tempfile::tempdir().unwrap();
    let mutated = resource(mutated_dir.path(), STARTUP_MUTATED);
    let run = replay_from_disk(&mutated, "StartUp", &orig, &frames_dir);
    let report = diff(&orig, &run.traces);
    assert!(!report.identical);
    let first = report.first_divergence.as_ref().unwrap();
    assert_eq!(
        first.index, 1,
        "StartUp still matches; Finish diverges: {first:?}"
    );
    assert!(report
        .mismatches
        .iter()
        .any(|m| m.index == 1 && m.field == "outcome"));
    assert_eq!(report.schema, maa_replay::DIFF_SCHEMA);
}

#[test]
fn missing_frames_fail_explicitly_instead_of_inventing_a_screen() {
    let dir = tempfile::tempdir().unwrap();
    let res = resource(dir.path(), STARTUP);
    let templates = TemplateLibrary::new();
    let run = replay(
        &ReplaySpec {
            resources: &res,
            templates: &templates,
            ocr: None,
            task_type: "StartUp",
            chain: "StartUp",
            run_id: "r",
            task_id: 1,
            max_steps: 10,
        },
        Vec::new(),
    );
    assert!(!run.outcome.is_completed());
    assert_eq!(run.traces[0].decision.reason_code, "capture_failed");
    assert!(run.traces[0]
        .decision
        .reason
        .contains(maa_replay::EXHAUSTED));
    assert!(run.clicks.is_empty());
}

#[test]
fn frozen_fault_fixture_passes_lint() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/fault_runs/startup_fail_trace.json");
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let traces: Vec<NodeTrace> = serde_json::from_value(v["traces"].clone()).unwrap();
    assert!(!traces.is_empty());
    let errors: Vec<_> = lint(&traces)
        .into_iter()
        .filter(|i| i.severity == "error")
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn lint_flags_overclaimed_or_disordered_traces() {
    let dir = tempfile::tempdir().unwrap();
    let res = resource(dir.path(), STARTUP);
    let (mut orig, _, _) = live(&res, "StartUp", dir.path());
    // Claim a failed action was accepted.
    orig[0].action.as_mut().expect("StartUp clicks").ok = false;
    orig[0].stages = Some(
        serde_json::from_value(serde_json::json!({
            "revision": 2, "pre_frame_id": orig[0].frame_id, "post_frame_id": null,
            "dispatch_status": "accepted", "verification": "unknown", "verifies_seq": null,
            "follows_dispatch": null, "decision_ms": 0.0, "dispatch_ms": 0.0, "failure_reason": null
        }))
        .unwrap(),
    );
    orig[1].seq = orig[0].seq;
    let codes: Vec<&str> = lint(&orig).iter().map(|i| i.code).collect();
    assert!(codes.contains(&"accepted_but_failed"), "{codes:?}");
    assert!(codes.contains(&"seq_not_increasing"), "{codes:?}");
}

#[test]
fn infrast_collect_dispatches_to_slice_not_run_chain() {
    // F-P1-50: InfrastCollect must dispatch to run_infrast_collect rather than falling back
    // to run_chain (which would fail with node-not-found on a fixture without a chain node).
    let dir = tempfile::tempdir().unwrap();
    let res = resource(dir.path(), STARTUP);
    let templates = TemplateLibrary::new();
    let run = replay(
        &ReplaySpec {
            resources: &res,
            templates: &templates,
            ocr: None,
            task_type: "InfrastCollect",
            chain: "InfrastCollect",
            run_id: "r-infrast-collect",
            task_id: 1,
            max_steps: 4,
        },
        vec![],
    );
    assert_eq!(run.outcome.status, maa_task::RunStatus::Failed);
    // run_infrast_collect validates the Infrast slice resource contract and fails with
    // `resource_incomplete` (unlike run_chain which would fail looking up a chain node).
    assert_eq!(
        run.outcome.reason.as_deref(),
        Some("resource_incomplete"),
        "InfrastCollect must dispatch to run_infrast_collect, got: {:?}",
        run.outcome
    );
}

#[test]
fn pc_native_task_types_fail_explicitly_instead_of_chain_fallback() {
    // F-P1-50: PC-native tasks (GenericFight, InfrastShift, DailyRun) must fail explicitly
    // instead of silently falling back to run_chain.
    let dir = tempfile::tempdir().unwrap();
    let res = resource(dir.path(), STARTUP);
    let templates = TemplateLibrary::new();
    for ty in ["GenericFight", "InfrastShift", "DailyRun"] {
        let run = replay(
            &ReplaySpec {
                resources: &res,
                templates: &templates,
                ocr: None,
                task_type: ty,
                chain: ty,
                run_id: "r-pc-native",
                task_id: 1,
                max_steps: 4,
            },
            vec![],
        );
        assert_eq!(run.outcome.status, maa_task::RunStatus::Failed);
        assert_eq!(
            run.outcome.reason.as_deref(),
            Some(format!("replay_unsupported_task_type:{ty}").as_str())
        );
        assert_eq!(
            run.outcome.error.as_ref().map(|e| e.maa_code),
            Some(maa_types::error::MaaCode::InvalidParams)
        );
        assert!(run.traces.is_empty());
    }
}
