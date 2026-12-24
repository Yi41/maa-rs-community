//! M2 Mail engine-level offline matrix: inspect observe-only, empty mailbox, fail-closed popup,
//! and replay of a recorded Unknown action without synthesizing a click.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use maa_controller::{Controller, MockController, SurfaceRef};
use maa_replay::{diff, lint, replay_with_recorded, ReplaySpec};
use maa_resource::{ClientVariant, ResourceSet};
use maa_task::{run_mail_claim, run_mail_inspect, EngineContext, RunOutcome, RunStatus};
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_types::trace::NodeTrace;
use maa_vision::{OcrEngine, TemplateLibrary};
use serde_json::json;

const W: u32 = 1280;
const H: u32 = 720;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    Mail,
    Return,
    Claim,
    Empty,
    Popup,
}

impl Mark {
    fn seed(self) -> u32 {
        match self {
            Mark::Mail => 11,
            Mark::Return => 29,
            Mark::Claim => 47,
            Mark::Empty => 63,
            Mark::Popup => 89,
        }
    }
    fn file(self) -> &'static str {
        match self {
            Mark::Mail => "mail.png",
            Mark::Return => "return.png",
            Mark::Claim => "claim.png",
            Mark::Empty => "empty.png",
            Mark::Popup => "popup.png",
        }
    }
    fn rect(self) -> Rect {
        match self {
            Mark::Mail => Rect::new(80, 120, 36, 24),
            Mark::Return => Rect::new(20, 20, 36, 24),
            Mark::Claim => Rect::new(980, 580, 36, 24),
            Mark::Empty => Rect::new(909, 50, 36, 24),
            Mark::Popup => Rect::new(600, 300, 36, 24),
        }
    }
}

fn center(m: Mark) -> (f64, f64) {
    let r = m.rect();
    (r.x as f64 + r.w as f64 / 2.0, r.y as f64 + r.h as f64 / 2.0)
}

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
    for m in marks {
        let pat = pattern(m.seed());
        let rect = m.rect();
        for y in 0..rect.h {
            for x in 0..rect.w {
                let src = ((y * rect.w + x) * 3) as usize;
                let dst = (((rect.y + y) as u32 * W + (rect.x + x) as u32) * 4) as usize;
                rgba[dst..dst + 3].copy_from_slice(&pat[src..src + 3]);
                rgba[dst + 3] = 255;
            }
        }
    }
    Frame::new(id, W, H, rgba)
}

fn maa_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn vendor_ocr() -> Option<OcrEngine> {
    let ocr = maa_root().join("vendor/MaaAssistantArknights/resource/PaddleOCR");
    if !ocr.is_dir() {
        return None;
    }
    OcrEngine::load(
        &ocr.join("det/inference.onnx"),
        &ocr.join("rec/inference.onnx"),
        &ocr.join("rec/keys.txt"),
        2,
    )
    .ok()
}

/// Paint an OCR-readable committed reward strip onto a frame at a non-template location.
fn with_reward_overlay(mut f: Frame, name: &str) -> Frame {
    let overlay = image::open(maa_root().join("testdata").join(name))
        .unwrap()
        .to_rgba8();
    let (iw, ih) = image::GenericImageView::dimensions(&overlay);
    let (ox, oy) = (100usize, 300usize);
    for y in 0..ih {
        for x in 0..iw {
            let src = ((y * iw + x) * 4) as usize;
            let dst = (((oy + y as usize) * W as usize) + ox + x as usize) * 4;
            f.rgba[dst..dst + 4].copy_from_slice(&overlay.as_raw()[src..src + 4]);
        }
    }
    f
}

const TASKS: &str = r#"{
  "MailBegin": {"algorithm": "JustReturn", "action": "DoNothing", "next": ["Mail"]},
  "Mail": {"algorithm": "MatchTemplate", "template": "mail.png", "templThreshold": 0.9, "action": "ClickSelf",
           "next": ["ReturnButton", "ReceiveMail", "ReceivedAllMail", "OfflineConfirm", "Stop"]},
  "ReturnButton": {"algorithm": "MatchTemplate", "template": "return.png", "templThreshold": 0.9, "action": "ClickSelf",
                   "next": ["ReceiveMail"]},
  "ReceiveMail": {"algorithm": "MatchTemplate", "template": "claim.png", "templThreshold": 0.9, "action": "ClickSelf",
                  "next": ["ReceivedAllMail"]},
  "ReceivedAllMail": {"algorithm": "MatchTemplate", "template": "empty.png", "templThreshold": 0.9, "action": "DoNothing",
                      "next": ["Stop"]},
  "OfflineConfirm": {"algorithm": "MatchTemplate", "template": "popup.png", "templThreshold": 0.9, "action": "Stop"},
  "Stop": {"algorithm": "JustReturn", "action": "Stop"}
}"#;

fn resource(dir: &Path) -> ResourceSet {
    let root = dir.join("resource");
    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::create_dir_all(root.join("template")).unwrap();
    for m in [
        Mark::Mail,
        Mark::Return,
        Mark::Claim,
        Mark::Empty,
        Mark::Popup,
    ] {
        image::RgbImage::from_raw(36, 24, pattern(m.seed()))
            .unwrap()
            .save(root.join("template").join(m.file()))
            .unwrap();
    }
    std::fs::write(root.join("tasks/mail.json"), TASKS).unwrap();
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

fn frames() -> Vec<Frame> {
    vec![screen("m0", &[]), screen("m1", &[Mark::Mail])]
}

fn run_task(res: &ResourceSet, ctrl: &dyn Controller, ty: &str) -> (RunOutcome, Vec<NodeTrace>) {
    run_task_with_ocr(res, ctrl, ty, None)
}

fn run_task_with_ocr(
    res: &ResourceSet,
    ctrl: &dyn Controller,
    ty: &str,
    ocr: Option<&OcrEngine>,
) -> (RunOutcome, Vec<NodeTrace>) {
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "run-mail-matrix",
        task_id: 1,
        task_type: ty,
        resources: res,
        surface: SurfaceRef::from_controller(ctrl),
        ocr,
        templates: &templates,
        cancel: &cancel,
        max_steps: 40,
        max_wall_ms: 0,
        boundary: None,
    };
    let mut traces = Vec::new();
    let out = match ty {
        "MailInspect" => run_mail_inspect(&ctx, &mut |t| traces.push(t)),
        "MailClaim" => run_mail_claim(&ctx, &mut |t| traces.push(t)),
        other => panic!("unexpected task type {other}"),
    };
    (out, traces)
}

/// Fails the first ReceiveMail click (after the Mail navigation click) with an Unknown outcome
/// and does not record a synthesized click.
struct UnknownClaimController {
    inner: MockController,
}

impl Controller for UnknownClaimController {
    fn is_connected(&self) -> bool {
        self.inner.is_connected()
    }
    fn capture(&self) -> Result<Frame, MaaError> {
        self.inner.capture()
    }
    fn click(&self, x: f64, y: f64) -> Result<(), MaaError> {
        if !self.inner.clicks().is_empty() {
            return Err(
                MaaError::new(MaaCode::DeviceError, "simulated unknown claim dispatch")
                    .context(json!({"reason_code": "action_outcome_unknown"})),
            );
        }
        self.inner.click(x, y)
    }
    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError> {
        self.inner.swipe(from, to, duration_ms)
    }
}

#[test]
fn mail_inspect_observes_claim_without_clicking() {
    let d = tempfile::tempdir().unwrap();
    let res = resource(d.path());
    let mut fs = frames();
    fs.push(screen("m2", &[Mark::Claim]));
    let ctrl = MockController::new(fs);
    let (out, traces) = run_task(&res, &ctrl, "MailInspect");
    assert_eq!(out.status, RunStatus::Completed, "{:?}", out.reason);
    assert_eq!(out.reason.as_deref(), Some("mail_present"));
    let last = traces.last().unwrap();
    assert_eq!(last.node, "ReceiveMail");
    assert_eq!(last.decision.outcome, "matched");
    assert!(last.action.is_none(), "ReceiveMail must be observe-only");
    assert_eq!(ctrl.clicks(), vec![center(Mark::Mail)]);
}

#[test]
fn mail_claim_empty_mailbox_never_claims() {
    let d = tempfile::tempdir().unwrap();
    let res = resource(d.path());
    let mut fs = frames();
    fs.push(screen("m2", &[Mark::Empty]));
    let ctrl = MockController::new(fs);
    let (out, traces) = run_task(&res, &ctrl, "MailClaim");
    assert_eq!(out.status, RunStatus::Completed, "{:?}", out.reason);
    assert_eq!(out.reason.as_deref(), Some("mailbox_empty"));
    let last = traces.last().unwrap();
    assert_eq!(last.node, "ReceivedAllMail");
    assert!(last.action.is_none());
    assert_eq!(ctrl.clicks(), vec![center(Mark::Mail)]);
    assert!(
        traces
            .iter()
            .all(|t| !(t.node == "ReceiveMail" && t.decision.outcome == "matched")),
        "empty mailbox must never match ReceiveMail"
    );
}

#[test]
fn popup_is_blocked_before_any_click() {
    let d = tempfile::tempdir().unwrap();
    let res = resource(d.path());
    let mut fs = frames();
    fs.push(screen("m2", &[Mark::Popup]));
    let ctrl = MockController::new(fs);
    let (out, traces) = run_task(&res, &ctrl, "MailClaim");
    assert_eq!(out.status, RunStatus::Failed, "{:?}", out.reason);
    assert_eq!(out.reason.as_deref(), Some("blocked_node"));
    let last = traces.last().unwrap();
    assert_eq!(last.node, "OfflineConfirm");
    assert_eq!(last.decision.reason_code, "blocked_node");
    assert!(last.action.is_none());
    assert_eq!(ctrl.clicks(), vec![center(Mark::Mail)]);
}

#[test]
fn recorded_unknown_replays_without_synthesizing_a_click() {
    let Some(ocr) = vendor_ocr() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let d = tempfile::tempdir().unwrap();
    let res = resource(d.path());
    let fs = vec![
        screen("m0", &[]),
        screen("m1", &[Mark::Mail]),
        with_reward_overlay(
            screen("m2", &[Mark::Claim]),
            "mail_reward_safe_ordinary.png",
        ),
    ];
    let ctrl = UnknownClaimController {
        inner: MockController::new(fs.clone()),
    };
    let (out, recorded) = run_task_with_ocr(&res, &ctrl, "MailClaim", Some(&ocr));
    assert_eq!(out.status, RunStatus::Failed, "{:?}", out.reason);
    assert_eq!(out.reason.as_deref(), Some("action_outcome_unknown"));
    let last = recorded.last().unwrap();
    assert_eq!(last.node, "ReceiveMail");
    assert_eq!(
        last.action
            .as_ref()
            .and_then(|a| a.dispatch_status.as_deref()),
        Some("unknown")
    );
    assert_eq!(ctrl.inner.clicks(), vec![center(Mark::Mail)]);
    assert!(lint(&recorded).iter().all(|i| i.severity != "error"));

    let templates = TemplateLibrary::new();
    let result = replay_with_recorded(
        &ReplaySpec {
            resources: &res,
            templates: &templates,
            ocr: Some(&ocr),
            task_type: "MailClaim",
            chain: "MailClaim",
            run_id: "run-mail-matrix",
            task_id: 1,
            max_steps: recorded.len() + 16,
        },
        fs,
        &recorded,
    );
    assert_eq!(
        result.unknown_actions, 1,
        "recorded Unknown must be recognized"
    );
    assert_eq!(
        result.clicks,
        vec![center(Mark::Mail)],
        "unknown claim click must not be synthesized"
    );
    assert!(
        !result.clicks.contains(&center(Mark::Claim)),
        "no click at ReceiveMail"
    );
    let report = diff(&recorded, &result.traces);
    assert!(report.identical, "{report:?}");
    let replayed_last = result.traces.last().unwrap();
    assert_eq!(replayed_last.node, "ReceiveMail");
    assert_eq!(
        replayed_last
            .action
            .as_ref()
            .and_then(|a| a.dispatch_status.as_deref()),
        Some("unknown")
    );
}

#[test]
fn mail_claim_executes_claim_click_once_on_engine_level() {
    let Some(ocr) = vendor_ocr() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let d = tempfile::tempdir().unwrap();
    let res = resource(d.path());
    let mut fs = frames();
    fs.push(with_reward_overlay(
        screen("m2", &[Mark::Claim]),
        "mail_reward_safe_ordinary.png",
    ));
    fs.push(screen("m3", &[Mark::Empty]));
    let ctrl = Arc::new(MockController::new(fs));
    let (out, traces) = run_task_with_ocr(&res, ctrl.as_ref(), "MailClaim", Some(&ocr));
    assert_eq!(out.status, RunStatus::Completed, "{:?}", out.reason);
    assert_eq!(out.reason.as_deref(), Some("mailbox_empty"));
    assert_eq!(ctrl.clicks(), vec![center(Mark::Mail), center(Mark::Claim)]);
    let matched: Vec<&str> = traces
        .iter()
        .filter(|t| t.decision.outcome == "matched")
        .map(|t| t.node.as_str())
        .collect();
    assert_eq!(
        matched,
        vec!["MailBegin", "Mail", "ReceiveMail", "ReceivedAllMail"]
    );
}

#[test]
fn mail_claim_without_ocr_fails_closed_on_engine_level() {
    let d = tempfile::tempdir().unwrap();
    let res = resource(d.path());
    let mut fs = frames();
    fs.push(with_reward_overlay(
        screen("m2", &[Mark::Claim]),
        "mail_reward_safe_ordinary.png",
    ));
    let ctrl = Arc::new(MockController::new(fs));
    let (out, traces) = run_task(&res, ctrl.as_ref(), "MailClaim");
    assert_eq!(out.status, RunStatus::Failed, "{:?}", out.reason);
    assert_eq!(out.reason.as_deref(), Some("mail_reward_ocr_unavailable"));
    assert_eq!(
        ctrl.clicks(),
        vec![center(Mark::Mail)],
        "OCR unavailable must not click ReceiveMail"
    );
    let last = traces.last().unwrap();
    assert_eq!(last.node, "ReceiveMail");
    assert_eq!(last.decision.reason_code, "mail_reward_ocr_unavailable");
    assert!(last.action.is_none());
}
