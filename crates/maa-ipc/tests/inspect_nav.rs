//! Read-only lobby navigation for `InfrastInspect` / `RecruitInspect` / `MallInspect` /
//! `AwardInspect` against mock controllers. Frames are synthetic (official templates and real
//! OCR crops pasted on a flat 1280x720 canvas), not device screenshots.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use maa_controller::{Controller, MockController};
use maa_core::CoreService;
use maa_ipc::server::{dispatch, ConnSession};
use maa_resource::{ClientVariant, ResourceLock, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::frame::Frame;
use serde_json::{json, Value};

type InspectOutput = (Value, Vec<(f64, f64)>, Vec<(String, String)>);

const TEST_KEY: &str = "01234567890123456789012345678901";
const CONSUMING: &[&str] = &[
    "fight:start",
    "recruit:start",
    "mall:buy_credit",
    "mail:claim",
];

fn repo(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

fn vendor() -> Option<PathBuf> {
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
    assert!(x + iw <= w && y + ih <= 720, "paste out of bounds");
    for py in 0..ih {
        for px in 0..iw {
            let src = ((py * iw + px) * 3) as usize;
            let dst = (((y + py) * w + (x + px)) * 4) as usize;
            rgba[dst..dst + 3].copy_from_slice(&img.as_raw()[src..src + 3]);
            rgba[dst + 3] = 255;
        }
    }
}

fn paste_in_roi(rgba: &mut [u8], w: u32, image_path: &Path, roi: [u32; 4]) {
    let img = image::open(image_path)
        .unwrap_or_else(|e| panic!("open {}: {e}", image_path.display()))
        .to_rgb8();
    let (iw, ih) = img.dimensions();
    assert!(iw <= roi[2] && ih <= roi[3], "template larger than ROI");
    let x = roi[0] + (roi[2] - iw) / 2;
    let y = roi[1] + (roi[3] - ih) / 2;
    paste_rgb(rgba, w, image_path, x, y);
}

fn frame_with(id: &str, parts: &[(PathBuf, [u32; 4])]) -> Frame {
    let mut rgba = base_rgba();
    for (path, roi) in parts {
        paste_in_roi(&mut rgba, 1280, path, *roi);
    }
    Frame::new(id, 1280, 720, rgba)
}

fn lobby(vendor: &Path, id: &str, entry: Option<(&str, [u32; 4])>) -> Frame {
    let mut parts = vec![
        (
            vendor.join("template/UiTheme/Default/Terminal.png"),
            [844, 58, 268, 272],
        ),
        (
            vendor.join("template/UiTheme/Default/EnterInfrast.png"),
            [930, 540, 230, 180],
        ),
    ];
    if let Some((rel, roi)) = entry {
        parts.push((vendor.join("template").join(rel), roi));
    }
    frame_with(id, &parts)
}

fn entry_for(task: &str) -> Option<(&'static str, [u32; 4])> {
    match task {
        "InfrastInspect" => None, // EnterInfrast is already the lobby anchor
        "RecruitInspect" => Some(("UiTheme/Default/Recruit.png", [925, 425, 200, 150])),
        "MallInspect" => Some(("UiTheme/Default/Mall.png", [772, 407, 186, 171])),
        "AwardInspect" => Some(("UiTheme/Default/Task.png", [700, 530, 230, 190])),
        other => panic!("unknown task {other}"),
    }
}

fn mall_home_frame(id: &str) -> Frame {
    let mut rgba = base_rgba();
    paste_rgb(
        &mut rgba,
        1280,
        &repo("testdata/mall_credit_store_roi.png"),
        1010,
        125,
    );
    Frame::new(id, 1280, 720, rgba)
}

fn target_frame(task: &str, vendor: &Path, id: &str) -> Frame {
    match task {
        "InfrastInspect" => frame_with(
            id,
            &[
                (
                    vendor.join("template/InfrastPic/InfrastOverview.png"),
                    [0, 100, 300, 150],
                ),
                (
                    vendor.join("template/InfrastPic/Facilities/DormMini.png"),
                    [232, 213, 690, 434],
                ),
                (
                    vendor.join("template/InfrastPic/Facilities/ControlCenterMini.png"),
                    [553, 82, 396, 248],
                ),
            ],
        ),
        "MallInspect" => {
            let mut rgba = base_rgba();
            paste_rgb(
                &mut rgba,
                1280,
                &repo("testdata/mall_credit_store_roi.png"),
                1010,
                125,
            );
            paste_rgb(
                &mut rgba,
                1280,
                &repo("testdata/mall_credit_balance_roi.png"),
                1140,
                25,
            );
            paste_rgb(
                &mut rgba,
                1280,
                &vendor.join("template/Credit/Store/CreditPoint.png"),
                180,
                520,
            );
            paste_rgb(
                &mut rgba,
                1280,
                &vendor.join("template/Credit/Store/BuyIt.png"),
                899,
                552,
            );
            Frame::new(id, 1280, 720, rgba)
        }
        "AwardInspect" => frame_with(
            id,
            &[
                (
                    vendor.join("template/Award/WeeklyTask.png"),
                    [400, 0, 880, 100],
                ),
                (
                    vendor.join("template/Award/ReceiveAward.png"),
                    [950, 50, 330, 150],
                ),
            ],
        ),
        "RecruitInspect" => Frame::new(id, 1280, 720, {
            let mut rgba = base_rgba();
            paste_rgb(
                &mut rgba,
                1280,
                &repo("testdata/recruit_flag_roi.png"),
                60,
                110,
            );
            paste_rgb(
                &mut rgba,
                1280,
                &repo("testdata/recruit_tags_page_roi.png"),
                220,
                200,
            );
            paste_rgb(
                &mut rgba,
                1280,
                &repo("testdata/recruit_tags_normal_roi.png"),
                375,
                360,
            );
            paste_rgb(
                &mut rgba,
                1280,
                &repo("testdata/recruit_start_button_roi.png"),
                1010,
                625,
            );
            rgba
        }),
        other => panic!("unknown task {other}"),
    }
}

fn recruit_overview_frame(id: &str) -> Frame {
    let mut rgba = base_rgba();
    paste_rgb(
        &mut rgba,
        1280,
        &repo("testdata/recruit_flag_roi.png"),
        60,
        110,
    );
    paste_rgb(
        &mut rgba,
        1280,
        &repo("testdata/recruit_overview_slot_roi.png"),
        200,
        305,
    );
    Frame::new(id, 1280, 720, rgba)
}

fn popup_on_lobby(vendor: &Path, id: &str, task: &str) -> Frame {
    let mut rgba = base_rgba();
    let mut parts = vec![
        (
            vendor.join("template/UiTheme/Default/Terminal.png"),
            [844, 58, 268, 272],
        ),
        (
            vendor.join("template/UiTheme/Default/EnterInfrast.png"),
            [930, 540, 230, 180],
        ),
    ];
    if let Some((rel, roi)) = entry_for(task) {
        parts.push((vendor.join("template").join(rel), roi));
    }
    for (path, roi) in &parts {
        paste_in_roi(&mut rgba, 1280, path, *roi);
    }
    paste_in_roi(
        &mut rgba,
        1280,
        &vendor.join("template/OfflineConfirm.png"),
        [310, 409, 648, 165],
    );
    Frame::new(id, 1280, 720, rgba)
}

fn blank_frame(id: &str) -> Frame {
    Frame::new(id, 1280, 720, base_rgba())
}

/// Runs one Inspect task against `frames`; returns `(trace.query, click_count, audits)` where
/// each audit is `(capability, decision)`.
fn run_inspect(vendor: &Path, task: &str, frames: Vec<Frame>) -> InspectOutput {
    let lock = ResourceLock::from_path(&repo("resource.lock")).ok();
    let report = maa_resource::validate(vendor, ClientVariant::Cn, lock.as_ref());
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let set = ResourceSet::load(vendor, ClientVariant::Cn, lock.as_ref()).expect("load resource");
    let state = tempfile::tempdir().unwrap();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(state.path().display().to_string());
    cfg.ocr.preload = false;
    let mock = Arc::new(MockController::new(frames));
    let ctrl: Arc<dyn Controller> = mock.clone();
    let core = CoreService::new_with_controller(cfg, set, report, lock, Some(ctrl));
    core.enable_control(TEST_KEY, None).unwrap();
    core.acquire(
        &json!({"owner": "gui", "write_key": TEST_KEY}),
        "test-lease".into(),
    )
    .unwrap();
    let mut sess = ConnSession::default();
    let mut call = |id: &str, method: &str, mut params: Value| {
        params["_control"] = json!({"lease_id": "test-lease", "epoch": 1, "command_id": id});
        dispatch(&core, &mut sess, method, params).0
    };
    call("c1", "core.connect", json!({})).unwrap();
    call("c2", "task.append", json!({"type": task, "params": {}})).unwrap();
    let started = call("c3", "task.start", json!({})).unwrap();
    let run_id = started["run_id"].as_str().unwrap().to_string();
    assert!(
        core.wait_for_run_finish(&run_id, Duration::from_secs(45)),
        "{task} timed out"
    );
    let q = dispatch(&core, &mut sess, "trace.query", json!({"run_id": run_id}))
        .0
        .unwrap();
    let audits: Vec<(String, String)> = core
        .policy()
        .status(500)
        .recent_audit
        .into_iter()
        .map(|a| (a.capability, a.decision))
        .collect();
    (q, mock.clicks(), audits)
}

fn inspect_capability(task: &str) -> &'static str {
    match task {
        "InfrastInspect" => "infrast:inspect",
        "RecruitInspect" => "recruit:inspect",
        "MallInspect" => "mall:inspect",
        "AwardInspect" => "award:inspect",
        other => panic!("unknown task {other}"),
    }
}

fn assert_only_readonly_audits(task: &str, audits: &[(String, String)]) {
    let cap = inspect_capability(task);
    assert!(
        audits.iter().any(|(c, d)| c == cap && d == "allowed"),
        "{task}: expected allowed {cap}: {audits:?}"
    );
    assert!(
        audits.iter().all(|(c, _)| !c.starts_with("input:")),
        "{task}: navigation must never use input:* capabilities: {audits:?}"
    );
    assert!(
        audits.iter().all(|(c, _)| !CONSUMING.contains(&c.as_str())),
        "{task}: read-only Inspect must not invoke consuming capabilities: {audits:?}"
    );
}

fn rows(q: &Value) -> &Vec<Value> {
    q["traces"].as_array().unwrap()
}

fn nodes(q: &Value) -> Vec<&str> {
    rows(q)
        .iter()
        .map(|r| r["node"].as_str().unwrap())
        .collect()
}

fn assert_click_inside(click: (f64, f64), roi: [u32; 4], what: &str) {
    assert!(
        click.0 >= roi[0] as f64
            && click.0 <= (roi[0] + roi[2]) as f64
            && click.1 >= roi[1] as f64
            && click.1 <= (roi[1] + roi[3]) as f64,
        "{what}: click {click:?} outside ROI {roi:?}"
    );
}

#[test]
fn lobby_navigates_to_infrast_readonly() {
    let Some(vendor) = vendor() else { return };
    let frames = vec![
        lobby(&vendor, "l0", entry_for("InfrastInspect")),
        target_frame("InfrastInspect", &vendor, "i0"),
    ];
    let (q, clicks, audits) = run_inspect(&vendor, "InfrastInspect", frames);
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "infrast_inspected");
    assert_eq!(clicks.len(), 1);
    assert_click_inside(clicks[0], [930, 540, 230, 180], "InfrastDefault");
    let ns = nodes(&q);
    assert_eq!(ns, ["InfrastDefault", "InfrastEnteredFlag"]);
    let nav = &rows(&q)[0];
    assert_eq!(nav["action"]["kind"], "ClickSelf");
    assert_eq!(nav["action"]["dispatch_status"], "accepted");
    let params = &nav["observation"]["params"];
    assert_eq!(params["navigation"], "lobby_to_infrast");
    assert_eq!(params["navigationAttempt"], 1);
    assert!(params["lobbyTerminalScore"].as_f64().unwrap() >= 0.8);
    assert!(params["lobbyInfrastScore"].as_f64().unwrap() >= 0.8);
    let page = &rows(&q)[1];
    assert!(page["action"].is_null());
    let page_params = &page["observation"]["params"];
    assert_eq!(page_params["navigatedFrom"], "lobby");
    assert_eq!(page_params["navigationAttempts"], 1);
    assert_only_readonly_audits("InfrastInspect", &audits);
    assert_eq!(
        audits
            .iter()
            .filter(|(c, d)| c == "infrast:inspect" && d == "allowed")
            .count(),
        3,
        "initial capture + nav click + target capture: {audits:?}"
    );
}

#[test]
fn lobby_navigates_to_recruit_readonly() {
    let Some(vendor) = vendor() else { return };
    let frames = vec![
        lobby(&vendor, "l0", entry_for("RecruitInspect")),
        recruit_overview_frame("r1"),
        target_frame("RecruitInspect", &vendor, "r2"),
    ];
    let (q, clicks, audits) = run_inspect(&vendor, "RecruitInspect", frames);
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "recruit_inspected");
    assert_eq!(clicks.len(), 2, "lobby -> overview -> tags slot");
    assert_click_inside(clicks[0], [925, 425, 200, 150], "RecruitDefault");
    assert_click_inside(clicks[1], [200, 305, 260, 80], "RecruitOverviewSlot");
    let ns = nodes(&q);
    assert_eq!(
        ns,
        [
            "RecruitDefault",
            "RecruitOverviewSlot",
            "FromRecruitTagsPage",
            "RecruitTags"
        ]
    );
    let first = &rows(&q)[0];
    assert_eq!(first["action"]["kind"], "ClickSelf");
    assert_eq!(first["action"]["dispatch_status"], "accepted");
    assert_eq!(
        first["observation"]["params"]["navigation"],
        "lobby_to_recruit_overview"
    );
    let second = &rows(&q)[1];
    assert_eq!(second["action"]["kind"], "ClickSelf");
    assert_eq!(second["action"]["dispatch_status"], "accepted");
    assert_eq!(
        second["observation"]["params"]["navigation"],
        "recruit_overview_to_tags"
    );
    let page = &rows(&q)[2];
    assert!(page["action"].is_null());
    assert_eq!(page["observation"]["params"]["navigatedFrom"], "lobby");
    assert_eq!(page["observation"]["params"]["navigationAttempts"], 2);
    assert_only_readonly_audits("RecruitInspect", &audits);
    assert_eq!(
        audits
            .iter()
            .filter(|(c, d)| c == "recruit:inspect" && d == "allowed")
            .count(),
        5,
        "3 captures + 2 nav clicks: {audits:?}"
    );
}

#[test]
fn lobby_navigates_to_mall_readonly() {
    let Some(vendor) = vendor() else { return };
    let frames = vec![
        lobby(&vendor, "l0", entry_for("MallInspect")),
        target_frame("MallInspect", &vendor, "m0"),
    ];
    let (q, clicks, audits) = run_inspect(&vendor, "MallInspect", frames);
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "mall_inspected");
    assert_eq!(clicks.len(), 1);
    assert_click_inside(clicks[0], [772, 407, 186, 171], "MallDefault");
    let ns = nodes(&q);
    assert_eq!(
        ns,
        ["MallDefault", "CreditStoreOcr", "CreditShop-CreditOcr"]
    );
    let nav = &rows(&q)[0];
    assert_eq!(nav["action"]["kind"], "ClickSelf");
    assert_eq!(nav["action"]["dispatch_status"], "accepted");
    assert_eq!(nav["observation"]["params"]["navigation"], "lobby_to_mall");
    assert!(rows(&q)[1]["action"].is_null());
    assert!(rows(&q)[2]["action"].is_null());
    let params = &rows(&q)[2]["observation"]["params"];
    assert_eq!(params["creditBalance"], 1234);
    assert_eq!(params["purchasable"], true);
    assert_only_readonly_audits("MallInspect", &audits);
    assert_eq!(
        audits
            .iter()
            .filter(|(c, d)| c == "mall:inspect" && d == "allowed")
            .count(),
        3,
        "initial capture + nav click + target capture: {audits:?}"
    );
}

#[test]
fn lobby_navigates_to_award_readonly() {
    let Some(vendor) = vendor() else { return };
    let frames = vec![
        lobby(&vendor, "l0", entry_for("AwardInspect")),
        target_frame("AwardInspect", &vendor, "a0"),
    ];
    let (q, clicks, audits) = run_inspect(&vendor, "AwardInspect", frames);
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "award_inspected");
    assert_eq!(clicks.len(), 1);
    assert_click_inside(clicks[0], [700, 530, 230, 190], "TaskDefault");
    let ns = nodes(&q);
    assert_eq!(ns, ["TaskDefault", "WeeklyTask", "AwardClaimState"]);
    let nav = &rows(&q)[0];
    assert_eq!(nav["action"]["kind"], "ClickSelf");
    assert_eq!(nav["action"]["dispatch_status"], "accepted");
    assert_eq!(nav["observation"]["params"]["navigation"], "lobby_to_award");
    assert!(rows(&q)[1]["action"].is_null());
    assert!(rows(&q)[2]["action"].is_null());
    let params = &rows(&q)[2]["observation"]["params"];
    assert_eq!(params["claimable"], true);
    assert_only_readonly_audits("AwardInspect", &audits);
    assert_eq!(
        audits
            .iter()
            .filter(|(c, d)| c == "award:inspect" && d == "allowed")
            .count(),
        3,
        "initial capture + nav click + target capture: {audits:?}"
    );
}

#[test]
fn unknown_surfaces_and_partial_anchors_fail_closed_with_zero_clicks() {
    let Some(vendor) = vendor() else { return };
    for task in [
        "InfrastInspect",
        "RecruitInspect",
        "MallInspect",
        "AwardInspect",
    ] {
        // Blank / unknown page.
        let (q, clicks, audits) = run_inspect(&vendor, task, vec![blank_frame("b0")]);
        assert_eq!(q["run_summary"]["status"], "failed", "{task}: {q}");
        assert_eq!(rows(&q).last().unwrap()["node"], "UnknownSurface", "{task}");
        assert!(clicks.is_empty(), "{task}: blank must not click");
        assert_only_readonly_audits(task, &audits);

        // Only one lobby anchor: dual-anchor confirmation is required, so zero clicks.
        let single = frame_with(
            "s0",
            &[(
                vendor.join("template/UiTheme/Default/Terminal.png"),
                [844, 58, 268, 272],
            )],
        );
        let (q, clicks, audits) = run_inspect(&vendor, task, vec![single]);
        assert_eq!(q["run_summary"]["status"], "failed", "{task}: {q}");
        assert_eq!(rows(&q).last().unwrap()["node"], "UnknownSurface", "{task}");
        assert!(
            clicks.is_empty(),
            "{task}: partial lobby anchors must not click"
        );
        assert_only_readonly_audits(task, &audits);

        // A dangerous popup on top of a confirmed lobby freezes before any navigation click.
        let popup = popup_on_lobby(&vendor, "p0", task);
        let (q, clicks, audits) = run_inspect(&vendor, task, vec![popup]);
        assert_eq!(q["run_summary"]["status"], "failed", "{task}: {q}");
        assert_eq!(
            rows(&q).last().unwrap()["node"],
            "OfflineConfirm",
            "{task}: popup must block"
        );
        assert!(clicks.is_empty(), "{task}: popup must freeze all clicks");
        assert_only_readonly_audits(task, &audits);

        // After one safe lobby click, an unknown page stops immediately: no second click.
        let frames = vec![lobby(&vendor, "l0", entry_for(task)), blank_frame("b1")];
        let (q, clicks, audits) = run_inspect(&vendor, task, frames);
        assert_eq!(q["run_summary"]["status"], "failed", "{task}: {q}");
        assert_eq!(rows(&q).last().unwrap()["node"], "UnknownSurface", "{task}");
        assert_eq!(clicks.len(), 1, "{task}: one known-safe click, then stop");
        assert_only_readonly_audits(task, &audits);

        // Confirmed lobby without the task-specific entry template: zero clicks.
        if task != "InfrastInspect" {
            let lobby_without_entry = lobby(&vendor, "l0", None);
            let (q, clicks, audits) = run_inspect(&vendor, task, vec![lobby_without_entry]);
            assert_eq!(q["run_summary"]["status"], "failed", "{task}: {q}");
            assert_eq!(rows(&q).last().unwrap()["node"], "UnknownSurface", "{task}");
            assert!(
                clicks.is_empty(),
                "{task}: missing entry template must not click"
            );
            assert_only_readonly_audits(task, &audits);
        }
    }
}

#[test]
fn target_pages_in_front_need_zero_navigation_clicks() {
    let Some(vendor) = vendor() else { return };
    for task in [
        "InfrastInspect",
        "RecruitInspect",
        "MallInspect",
        "AwardInspect",
    ] {
        let frames = vec![target_frame(task, &vendor, "t0")];
        let (q, clicks, audits) = run_inspect(&vendor, task, frames);
        assert_eq!(q["run_summary"]["status"], "completed", "{task}: {q}");
        assert!(
            clicks.is_empty(),
            "{task}: target page already in front must not click: {clicks:?}"
        );
        assert_only_readonly_audits(task, &audits);
    }
}

#[test]
fn mall_store_home_clicks_credit_tab_once_readonly() {
    let Some(vendor) = vendor() else { return };
    let frames = vec![
        lobby(&vendor, "l0", entry_for("MallInspect")),
        mall_home_frame("m1"),
        target_frame("MallInspect", &vendor, "m2"),
    ];
    let (q, clicks, audits) = run_inspect(&vendor, "MallInspect", frames);
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "mall_inspected");
    assert_eq!(clicks.len(), 2, "lobby -> store home -> credit tab");
    assert_click_inside(clicks[0], [772, 407, 186, 171], "MallDefault");
    assert_click_inside(clicks[1], [1010, 125, 220, 50], "CreditStoreOcr tab");
    assert_eq!(
        nodes(&q),
        [
            "MallDefault",
            "CreditStoreOcr",
            "CreditStoreOcr",
            "CreditShop-CreditOcr"
        ]
    );
    let tab = &rows(&q)[1];
    assert_eq!(tab["action"]["kind"], "ClickSelf");
    assert_eq!(tab["action"]["dispatch_status"], "accepted");
    assert_eq!(
        tab["observation"]["params"]["navigation"],
        "mall_home_to_credit_store"
    );
    assert!(rows(&q)[2]["action"].is_null());
    assert!(rows(&q)[3]["action"].is_null());
    assert_eq!(rows(&q)[3]["observation"]["params"]["creditBalance"], 1234);
    assert_only_readonly_audits("MallInspect", &audits);
}

#[test]
fn mismatched_or_low_confidence_entry_templates_never_click() {
    let Some(vendor) = vendor() else { return };
    let wrong = [
        (
            "RecruitInspect",
            "template/UiTheme/Default/Mall.png",
            [925, 425, 200, 150],
        ),
        (
            "MallInspect",
            "template/UiTheme/Default/Recruit.png",
            [772, 407, 186, 171],
        ),
        (
            "AwardInspect",
            "template/UiTheme/Default/Mall.png",
            [700, 530, 230, 190],
        ),
    ];
    for (task, wrong_template, roi) in wrong {
        let frame = frame_with(
            "lc0",
            &[
                (
                    vendor.join("template/UiTheme/Default/Terminal.png"),
                    [844, 58, 268, 272],
                ),
                (
                    vendor.join("template/UiTheme/Default/EnterInfrast.png"),
                    [930, 540, 230, 180],
                ),
                (vendor.join(wrong_template), roi),
            ],
        );
        let (q, clicks, audits) = run_inspect(&vendor, task, vec![frame]);
        assert_eq!(q["run_summary"]["status"], "failed", "{task}: {q}");
        assert_eq!(rows(&q).last().unwrap()["node"], "UnknownSurface", "{task}");
        assert!(clicks.is_empty(), "{task}: mismatched entry must not click");
        assert_only_readonly_audits(task, &audits);
    }
}

#[test]
fn navigation_retry_limit_is_three_clicks() {
    let Some(vendor) = vendor() else { return };
    for task in [
        "InfrastInspect",
        "RecruitInspect",
        "MallInspect",
        "AwardInspect",
    ] {
        // A single lobby frame is sticky in MockController, so every retry re-captures lobby.
        let frames = vec![lobby(&vendor, "l0", entry_for(task))];
        let (q, clicks, audits) = run_inspect(&vendor, task, frames);
        assert_eq!(q["run_summary"]["status"], "failed", "{task}: {q}");
        assert_eq!(rows(&q).last().unwrap()["node"], "UnknownSurface", "{task}");
        assert_eq!(clicks.len(), 3, "{task}: navigation retry limit is 3");
        assert_only_readonly_audits(task, &audits);
    }
}
