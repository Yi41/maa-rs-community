//! Award offline / Mock exception matrix (engine level, fixture resource, no device).
//! Scenarios: rewards available, no reward, repeated execution, popup interference,
//! stop at a decision boundary, device disconnect, unverified final action.
//! Status: written without a Rust toolchain; run `cargo test -p maa-replay --test award_matrix`.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use maa_controller::{Controller, MockController, SurfaceRef};
use maa_resource::{ClientVariant, ResourceSet};
use maa_task::{run_award, BoundaryAction, EngineContext, RunOutcome, RunStatus};
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_types::trace::NodeTrace;
use maa_vision::TemplateLibrary;

const W: u32 = 1280;
const H: u32 = 720;

fn pattern(seed: u32) -> Vec<u8> {
    let mut s = seed.wrapping_mul(2654435761).wrapping_add(12345);
    let mut out = Vec::with_capacity(36 * 24 * 3);
    for _ in 0..(36 * 24) {
        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        out.push(((s >> 24) as u8) | 0x20);
        out.push(((s >> 16) as u8) ^ 0x5A);
        out.push(((s >> 8) as u8).wrapping_add(0x33));
    }
    out
}

/// Screen markers: T = task entry (lobby), C = claim button, D = done marker, P = popup.
#[derive(Clone, Copy)]
enum Mark {
    T,
    C,
    D,
    P,
}
impl Mark {
    fn seed(self) -> u32 {
        match self {
            Mark::T => 3,
            Mark::C => 77,
            Mark::D => 151,
            Mark::P => 911,
        }
    }
    fn file(self) -> &'static str {
        match self {
            Mark::T => "t.png",
            Mark::C => "c.png",
            Mark::D => "d.png",
            Mark::P => "p.png",
        }
    }
}

fn screen(id: &str, marks: &[Mark]) -> Frame {
    let mut rgba = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H {
        for x in 0..W {
            rgba.extend_from_slice(&[
                ((x * 3 + y) % 200 + 20) as u8,
                ((x + y * 2) % 180 + 30) as u8,
                ((x * 2 + y * 3) % 190 + 20) as u8,
                255,
            ]);
        }
    }
    for (i, m) in marks.iter().enumerate() {
        let pat = pattern(m.seed());
        let rect = Rect::new(200 + 220 * i as i32, 300, 36, 24);
        for y in 0..rect.h {
            for x in 0..rect.w {
                let src = ((y * rect.w + x) * 3) as usize;
                let dst = (((rect.y + y) as u32 * W + (rect.x + x) as u32) * 4) as usize;
                rgba[dst..dst + 3].copy_from_slice(&pat[src..src + 3]);
            }
        }
    }
    Frame::new(id, W, H, rgba)
}

const TASKS: &str = r#"{
  "AwardBegin": {"algorithm": "MatchTemplate", "template": "t.png", "templThreshold": 0.9, "action": "ClickSelf",
                 "next": ["AwardClosePopup", "AwardClaim", "AwardDone"]},
  "AwardClosePopup": {"algorithm": "MatchTemplate", "template": "p.png", "templThreshold": 0.9, "action": "ClickSelf",
                 "next": ["AwardClaim", "AwardDone"]},
  "AwardClaim": {"algorithm": "MatchTemplate", "template": "c.png", "templThreshold": 0.9, "action": "ClickSelf",
                 "next": ["AwardClosePopup", "AwardDone"]},
  "AwardDone": {"algorithm": "MatchTemplate", "template": "d.png", "templThreshold": 0.9, "action": "Stop"}
}"#;

fn resource(dir: &Path) -> ResourceSet {
    let root = dir.join("resource");
    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::create_dir_all(root.join("template")).unwrap();
    for m in [Mark::T, Mark::C, Mark::D, Mark::P] {
        image::RgbImage::from_raw(36, 24, pattern(m.seed()))
            .unwrap()
            .save(root.join("template").join(m.file()))
            .unwrap();
    }
    std::fs::write(root.join("tasks/award.json"), TASKS).unwrap();
    let ocr = root.join("PaddleOCR");
    std::fs::create_dir_all(ocr.join("det")).unwrap();
    std::fs::create_dir_all(ocr.join("rec")).unwrap();
    for (p, c) in [
        ("det/inference.onnx", "x"),
        ("det/version.txt", "d\n"),
        ("rec/inference.onnx", "x"),
        ("rec/keys.txt", "a\n"),
        ("rec/version.txt", "r\n"),
    ] {
        std::fs::write(ocr.join(p), c).unwrap();
    }
    std::fs::write(root.join("ocr_config.json"), "{}\n").unwrap();
    ResourceSet::load(&root, ClientVariant::Cn, None).unwrap()
}

/// Each script entry becomes a uniquely named frame; the last screen is repeated with fresh ids
/// (like a real device that keeps showing the same page).
fn scripted(script: &[&[Mark]]) -> Vec<Frame> {
    let mut v: Vec<Frame> = script
        .iter()
        .enumerate()
        .map(|(i, m)| screen(&format!("s{i:02}"), m))
        .collect();
    let last = *script.last().unwrap();
    for i in script.len()..script.len() + 30 {
        v.push(screen(&format!("s{i:02}"), last));
    }
    v
}

fn run(
    res: &ResourceSet,
    ctrl: &dyn Controller,
    boundary: Option<&dyn Fn() -> BoundaryAction>,
) -> (RunOutcome, Vec<NodeTrace>) {
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "run-award-matrix",
        task_id: 1,
        task_type: "Award",
        resources: res,
        surface: SurfaceRef::from_controller(ctrl),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 40,
        max_wall_ms: 0,
        boundary,
    };
    let mut traces = Vec::new();
    let out = run_award(&ctx, &mut |t| traces.push(t));
    (out, traces)
}

fn matched_nodes(traces: &[NodeTrace]) -> Vec<String> {
    traces
        .iter()
        .filter(|t| t.decision.outcome == "matched")
        .map(|t| t.node.clone())
        .collect()
}

/// `needle` appears in order inside `hay` (not necessarily contiguous).
fn subsequence(hay: &[String], needle: &[&str]) -> bool {
    let mut it = hay.iter();
    needle.iter().all(|n| it.any(|h| h == n))
}

#[test]
fn rewards_available_claims_then_finishes() {
    let d = tempfile::tempdir().unwrap();
    let res = resource(d.path());
    let ctrl = MockController::new(scripted(&[&[Mark::T], &[Mark::C], &[Mark::D]]));
    let (out, traces) = run(&res, &ctrl, None);
    assert_eq!(out.status, RunStatus::Completed, "{:?}", out.reason);
    let m = matched_nodes(&traces);
    assert!(
        subsequence(&m, &["AwardBegin", "AwardClaim", "AwardDone"]),
        "{m:?}"
    );
    assert_eq!(ctrl.clicks().len(), 2, "task entry + claim");
}

#[test]
fn no_reward_finishes_without_claiming() {
    let d = tempfile::tempdir().unwrap();
    let res = resource(d.path());
    let ctrl = MockController::new(scripted(&[&[Mark::T], &[Mark::D]]));
    let (out, traces) = run(&res, &ctrl, None);
    assert_eq!(out.status, RunStatus::Completed, "{:?}", out.reason);
    let m = matched_nodes(&traces);
    assert!(
        !m.iter().any(|n| n == "AwardClaim"),
        "nothing to claim: {m:?}"
    );
    assert!(subsequence(&m, &["AwardBegin", "AwardDone"]));
    assert_eq!(ctrl.clicks().len(), 1);
}

#[test]
fn repeated_execution_is_deterministic() {
    let d = tempfile::tempdir().unwrap();
    let res = resource(d.path());
    let script: &[&[Mark]] = &[&[Mark::T], &[Mark::C], &[Mark::D]];
    let (_, a) = run(&res, &MockController::new(scripted(script)), None);
    let (_, b) = run(&res, &MockController::new(scripted(script)), None);
    let report = maa_replay::diff(&a, &b);
    assert!(report.identical, "{report:?}");
}

#[test]
fn popup_is_closed_before_continuing() {
    let d = tempfile::tempdir().unwrap();
    let res = resource(d.path());
    let ctrl = MockController::new(scripted(&[&[Mark::T], &[Mark::P], &[Mark::C], &[Mark::D]]));
    let (out, traces) = run(&res, &ctrl, None);
    assert_eq!(out.status, RunStatus::Completed, "{:?}", out.reason);
    let m = matched_nodes(&traces);
    assert!(
        subsequence(
            &m,
            &["AwardBegin", "AwardClosePopup", "AwardClaim", "AwardDone"]
        ),
        "{m:?}"
    );
}

#[test]
fn stop_at_boundary_sends_nothing_more() {
    let d = tempfile::tempdir().unwrap();
    let res = resource(d.path());
    let ctrl = MockController::new(scripted(&[&[Mark::T], &[Mark::C], &[Mark::D]]));
    let calls = AtomicUsize::new(0);
    // Allow the first decision, stop at the second boundary.
    let gate = || {
        if calls.fetch_add(1, Ordering::SeqCst) >= 1 {
            BoundaryAction::Stop
        } else {
            BoundaryAction::Continue
        }
    };
    let (out, traces) = run(&res, &ctrl, Some(&gate));
    assert_eq!(out.status, RunStatus::Cancelled);
    assert!(
        ctrl.clicks().len() <= 1,
        "no action after stop: {:?}",
        ctrl.clicks()
    );
    assert!(!matched_nodes(&traces).iter().any(|n| n == "AwardDone"));
}

/// Fails every capture after `ok` successful ones (simulated ADB loss).
struct Disconnecting {
    inner: MockController,
    ok: usize,
    n: AtomicUsize,
}
impl Controller for Disconnecting {
    fn is_connected(&self) -> bool {
        self.n.load(Ordering::SeqCst) < self.ok
    }
    fn capture(&self) -> Result<Frame, MaaError> {
        if self.n.fetch_add(1, Ordering::SeqCst) >= self.ok {
            return Err(MaaError::new(MaaCode::DeviceError, "adb: device offline"));
        }
        self.inner.capture()
    }
    fn click(&self, x: f64, y: f64) -> Result<(), MaaError> {
        self.inner.click(x, y)
    }
    fn swipe(&self, from: (f64, f64), to: (f64, f64), ms: u64) -> Result<(), MaaError> {
        self.inner.swipe(from, to, ms)
    }
}

#[test]
fn disconnect_fails_explicitly_with_device_error() {
    let d = tempfile::tempdir().unwrap();
    let res = resource(d.path());
    let ctrl = Disconnecting {
        inner: MockController::new(scripted(&[&[Mark::T], &[Mark::C], &[Mark::D]])),
        ok: 1,
        n: AtomicUsize::new(0),
    };
    let (out, traces) = run(&res, &ctrl, None);
    assert_eq!(out.status, RunStatus::Failed);
    assert_eq!(
        out.error.as_ref().map(|e| e.category.as_str()),
        Some("device")
    );
    let last = traces.last().unwrap();
    assert_eq!(last.decision.reason_code, "capture_failed");
    assert_eq!(last.decision.outcome, "error");
}

#[test]
fn dispatched_actions_are_never_reported_verified_by_the_engine() {
    // The engine records dispatch only; "verified" is a core-level correlation with a successor frame.
    let d = tempfile::tempdir().unwrap();
    let res = resource(d.path());
    let ctrl = MockController::new(scripted(&[&[Mark::T], &[Mark::C], &[Mark::D]]));
    let (_, traces) = run(&res, &ctrl, None);
    let dispatched: Vec<_> = traces
        .iter()
        .filter_map(|t| t.stages.as_ref())
        .filter(|s| s.dispatch_status == "accepted")
        .collect();
    assert!(!dispatched.is_empty());
    assert!(
        dispatched.iter().all(|s| s.verification == "unknown"),
        "{dispatched:?}"
    );
}
