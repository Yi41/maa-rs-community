//! Trace diagnosis tests. Offline: one frozen daemon fixture plus synthetic Fight fixtures under
//! `tests/fixtures/` (hand-made to the NodeTrace schema, not recorded on a device).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use maa_agent::diagnose::{
    diagnose, mask_text, sample_candidate, sanitize, write_sample, ActionEvidence, Conclusion,
    RunEvidence,
};
use maa_ipc::{Backend, BackendError};
use maa_types::trace::TraceQueryResult;
use serde_json::{json, Value};

fn here(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn load(rel: &str) -> RunEvidence {
    RunEvidence::from_path(&here(rel)).unwrap()
}

const STARTUP: &str = "../../testdata/fault_runs/startup_fail_trace.json";
const GUARD: &str = "tests/fixtures/fight_guard_failed.json";
const UNKNOWN: &str = "tests/fixtures/fight_unknown_dispatch/trace.jsonl";

#[test]
fn frozen_startup_failure_is_located_with_its_rejected_candidate() {
    let d = diagnose(&load(STARTUP));
    assert_eq!(d.conclusion, Conclusion::Failed);
    assert_eq!(d.last_successful.as_ref().unwrap().node, "StartUpBegin");
    let failed = d.first_failed.as_ref().unwrap();
    assert_eq!((failed.node.as_str(), failed.seq), ("NextNode", 6));
    let cause = d.root_cause.as_ref().unwrap();
    assert_eq!(cause.source, "trace");
    assert_eq!(cause.reason_code, "action_failed");
    assert!(d.eliminated.iter().any(|c| c.target == "MissingCheck"));
    assert!(
        d.eliminated.iter().all(|c| c.target != "StartAtHome"),
        "candidates from earlier frames are not part of this failure"
    );
    let evidence: Vec<_> = d.actions.iter().map(|a| (a.seq, a.evidence)).collect();
    assert_eq!(
        evidence,
        [(4, ActionEvidence::Unknown), (6, ActionEvidence::Failed)]
    );
    assert!(d
        .missing_evidence
        .contains(&"action_unverified:seq=4:StartUpBegin".to_string()));
}

#[test]
fn fight_guard_failure_reuses_daemon_category_and_reports_no_action() {
    let d = diagnose(&load(GUARD));
    assert_eq!(d.conclusion, Conclusion::Failed);
    assert_eq!(d.last_successful.unwrap().node, "FightStageTitle");
    assert_eq!(d.first_failed.unwrap().node, "FightSanityGuard");
    let cause = d.root_cause.unwrap();
    assert_eq!(cause.category.as_deref(), Some("popup_or_unknown_surface"));
    assert!(cause.reason.contains("sanity_unreadable"));
    assert_eq!(cause.ocr_text.as_deref(), Some("55/135"));
    assert!(d.actions.is_empty());
    assert!(d.missing_evidence.is_empty(), "{:?}", d.missing_evidence);
}

#[test]
fn unknown_dispatch_stays_unknown_and_is_never_replayed() {
    let d = diagnose(&load(UNKNOWN));
    assert_eq!(d.conclusion, Conclusion::Failed);
    let evidence: Vec<_> = d
        .actions
        .iter()
        .map(|a| (a.node.as_str(), a.evidence))
        .collect();
    assert_eq!(
        evidence,
        [
            ("StartButton1", ActionEvidence::Verified),
            ("StartButton2", ActionEvidence::Verified),
            ("ClickCorner", ActionEvidence::Unknown),
        ]
    );
    assert!(d.suggested_recovery.contains("do not replay"));
}

#[test]
fn missing_evidence_is_never_reported_as_success() {
    let mut whole = load(GUARD);
    // Pretend the run completed: the failing row contradicts the summary.
    whole.failure = None;
    let summary = whole.summary.as_mut().unwrap();
    summary.status = "completed".into();
    summary.error = None;
    assert_eq!(diagnose(&whole).conclusion, Conclusion::Unknown);

    // Only the good row, summary says completed: fine once the count agrees, unknown before.
    let mut partial = whole.clone();
    partial.traces.truncate(1);
    let d = diagnose(&partial);
    assert_eq!(d.conclusion, Conclusion::Unknown);
    assert!(d
        .missing_evidence
        .contains(&"trace_rows_missing:1_of_2".to_string()));
    partial.summary.as_mut().unwrap().trace_count = 1;
    assert_eq!(diagnose(&partial).conclusion, Conclusion::Completed);

    // No summary, last row fine: nobody knows how the run ended.
    partial.summary = None;
    let d = diagnose(&partial);
    assert_eq!(d.conclusion, Conclusion::Unknown);
    assert!(d
        .missing_evidence
        .contains(&"run_summary_missing".to_string()));

    let d = diagnose(&RunEvidence::default());
    assert_eq!(d.conclusion, Conclusion::Unknown);
    assert!(d.first_failed.is_none() && d.root_cause.is_none());

    // A gap in the middle is reported.
    let mut gap = load(UNKNOWN);
    gap.traces.remove(1);
    assert!(diagnose(&gap)
        .missing_evidence
        .contains(&"seq_gap:7..9".to_string()));
}

#[test]
fn damaged_lines_are_reported_not_skipped_silently() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trace.jsonl");
    let text = std::fs::read_to_string(here(UNKNOWN)).unwrap();
    std::fs::write(&path, text.replacen("{\"seq\": 8", "{broken", 1)).unwrap();
    let ev = RunEvidence::from_path(&path).unwrap();
    assert_eq!(ev.traces.len(), 3);
    assert_eq!(ev.problems, ["unreadable_trace_line:2"]);
}

#[test]
fn masking_removes_secrets_paths_and_ids_but_keeps_game_text() {
    for keep in [
        "60/201",
        "1-7",
        "ATION1-7",
        "开始行动",
        "score 0.9707 < 0.9900",
        "maa-rs/trace-diagnosis/1",
        "maa-rs/regression-candidate/1",
        "人工处理公告/更新/登录界面；本程序不会自动更新、重启或切号",
    ] {
        assert_eq!(mask_text(keep), keep);
    }
    assert_eq!(mask_text("uid 123456789 ok"), "uid <id> ok");
    assert_eq!(mask_text("open C:\\Users\\a\\b.png now"), "open <path> now");
    assert_eq!(mask_text("open /home/a/b.png"), "open <path>");

    let paths = [
        (r"C:\Users\Alice Smith\AppData\x.png", "<path>"),
        (r"\\server\share\file name.txt", "<path>"),
        ("/home/Alice Smith/x.png", "<path>"),
        ("/Users/Alice Smith/x.png", "<path>"),
        ("/c/Users/Alice Smith/AppData/x.png", "<path>"),
        ("/Volumes/Alice Smith Disk/x.png", "<path>"),
        ("/run/media/Alice Smith/x.png", "<path>"),
        ("/data/user/0/com.example/files/x.png", "<path>"),
        ("file:///home/Alice Smith/x.png", "<path>"),
        (r"path=C:\Users\Alice Smith\AppData\x.png", "path=<path>"),
        (r"截图C:\Users\Alice Smith\AppData\x.png", "截图<path>"),
        ("saved:/home/Alice Smith/x.png", "saved:<path>"),
        ("saved:/c/Users/Alice Smith/AppData/x.png", "saved:<path>"),
        ("截图/Volumes/Alice Smith Disk/x.png", "截图<path>"),
        ("saved:/data/user/0/com.example/files/x.png", "saved:<path>"),
    ];
    for (input, expected) in paths {
        let masked = mask_text(input);
        assert_eq!(masked, expected, "input: {input}");
        for leak in ["Alice", "AppData", "server", "share", "x.png"] {
            assert!(
                !masked.contains(leak),
                "leaked {leak} from {input}: {masked}"
            );
        }
    }

    for text in [
        "ai_write_key=sk-ai-secret-123",
        "MAA_RS_AI_WRITE_KEY=sk-env-secret-456",
        "access_token=tok-access-secret-789",
        "token=abcdef",
    ] {
        let masked = mask_text(text);
        assert!(masked.contains("***"), "{masked}");
        for leak in [
            "sk-ai-secret-123",
            "sk-env-secret-456",
            "tok-access-secret-789",
            "abcdef",
        ] {
            assert!(!masked.contains(leak), "leaked {leak}: {masked}");
        }
    }
}

#[test]
fn sanitize_keeps_schema_and_chinese_prompt_but_redacts_real_leaks() {
    let v = sanitize(&json!({
        "schema": "maa-rs/trace-diagnosis/1",
        "suggested_recovery": "人工处理公告/更新/登录界面；本程序不会自动更新、重启或切号",
        "expected": {"schema": "maa-rs/regression-candidate/1"},
        "reason": "ai_write_key=sk-ai-secret-123 MAA_RS_AI_WRITE_KEY=sk-env-secret-456 access_token=tok-access-secret-789 C:\\Users\\Alice Smith\\AppData\\x.png saved:/home/Alice Smith/x.png \\\\server\\share\\file name.txt file:///Users/Alice Smith/x.png /c/Users/Alice Smith/AppData/x.png /Volumes/Alice Smith Disk/x.png /run/media/Alice Smith/x.png /data/user/0/com.example/files/x.png uid 123456789",
    }));
    assert_eq!(v["schema"], "maa-rs/trace-diagnosis/1");
    assert_eq!(
        v["suggested_recovery"],
        "人工处理公告/更新/登录界面；本程序不会自动更新、重启或切号"
    );
    assert_eq!(v["expected"]["schema"], "maa-rs/regression-candidate/1");
    let reason = v["reason"].as_str().unwrap();
    assert!(reason.contains("***"), "{reason}");
    assert!(reason.contains("<path>"), "{reason}");
    assert!(reason.contains("<id>"), "{reason}");
    for leak in [
        "sk-ai-secret-123",
        "sk-env-secret-456",
        "tok-access-secret-789",
        "Alice",
        "Smith",
        "Volumes",
        "run/media",
        "data/user",
        "AppData",
        "server",
        "share",
        "x.png",
        "123456789",
    ] {
        assert!(!v.to_string().contains(leak), "leaked {leak}: {v}");
    }
}

#[test]
fn completed_run_with_unverified_action_does_not_say_no_recovery() {
    let mut ev = load(UNKNOWN);
    ev.traces.truncate(1);
    ev.failure = None;
    let s = ev.summary.as_mut().unwrap();
    s.status = "completed".into();
    s.reason = Some("completed".into());
    s.trace_count = 1;
    s.error = None;
    let d = diagnose(&ev);
    assert_eq!(d.conclusion, Conclusion::Completed);
    assert_eq!(d.actions[0].evidence, ActionEvidence::Unknown);
    assert!(d
        .missing_evidence
        .contains(&"action_unverified:seq=7:StartButton1".to_string()));
    assert!(
        !d.suggested_recovery.contains("No recovery needed"),
        "{}",
        d.suggested_recovery
    );
    assert!(d.suggested_recovery.contains("observe.screenshot"));
    assert!(d.suggested_recovery.contains("Inspect"));
}

#[test]
fn sample_candidate_is_redacted_and_keeps_the_trace_query_shape() {
    let ev = load(UNKNOWN);
    let d = diagnose(&ev);
    let v = sample_candidate(&ev, &d);
    let text = v.to_string();
    for leak in ["SECRETSECRET", "someone", "123456789", "adb.exe"] {
        assert!(!text.contains(leak), "leaked {leak}");
        assert!(
            !sanitize(&json!(d)).to_string().contains(leak),
            "diagnosis leaked {leak}"
        );
    }
    assert_eq!(v["status"], "candidate_needs_human_review");
    assert_eq!(
        v["schema"],
        maa_agent::diagnose::SAMPLE_SCHEMA_ID,
        "sample schema id must stay intact"
    );
    assert_eq!(
        v["expected"]["schema"],
        maa_agent::diagnose::DIAGNOSIS_SCHEMA_ID,
        "expected diagnosis schema id must stay intact"
    );
    let shape = json!({
        "schema_version": 1, "query": {},
        "run_summary": v["run_summary"], "traces": v["traces"],
    });
    let parsed: TraceQueryResult = serde_json::from_value(shape).unwrap();
    assert_eq!(parsed.traces.len(), 4);
    assert_eq!(parsed.run_summary.unwrap().run_id, "run-1797000000002-01");
}

#[test]
fn samples_never_land_in_testdata_or_overwrite_without_a_human() {
    let ev = load(GUARD);
    let d = diagnose(&ev);
    let root = tempfile::tempdir().unwrap();
    let testdata = root.path().join("TestData").join("new");
    assert!(write_sample(&ev, &d, &testdata, false)
        .unwrap_err()
        .contains("--confirm-testdata"));
    assert!(!testdata.exists(), "a refusal leaves nothing behind");
    assert!(write_sample(&ev, &d, &root.path().join("x/../TestData"), false).is_err());
    assert!(write_sample(&ev, &d, &testdata, true).is_ok());

    let out = root.path().join("out");
    let path = write_sample(&ev, &d, &out, false).unwrap();
    assert!(path.ends_with("run-1797000000001-01.candidate.json"));
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(written["schema"], maa_agent::diagnose::SAMPLE_SCHEMA_ID);
    assert_eq!(
        written["expected"]["schema"],
        maa_agent::diagnose::DIAGNOSIS_SCHEMA_ID
    );
    assert!(
        write_sample(&ev, &d, &out, false).is_err(),
        "never overwrites"
    );
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1);
}

/// Serves the fixture two rows at a time and accepts nothing but `trace.query`.
struct PagedDaemon {
    all: Value,
    calls: Mutex<usize>,
}

impl Backend for PagedDaemon {
    fn call(&self, method: &str, params: Value) -> Result<Value, BackendError> {
        assert_eq!(method, "trace.query", "diagnosis is read-only");
        assert!(params.get("_control").is_none());
        *self.calls.lock().unwrap() += 1;
        let since = params["since_seq"].as_u64().unwrap_or(0);
        let left: Vec<Value> = self.all["traces"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["seq"].as_u64().unwrap() > since)
            .cloned()
            .collect();
        let page: Vec<Value> = left.iter().take(2).cloned().collect();
        let mut query = json!({"has_more": left.len() > page.len()});
        if left.len() > page.len() {
            query["next_since_seq"] = page.last().unwrap()["seq"].clone();
        }
        Ok(json!({"query": query, "run_summary": self.all["run_summary"], "traces": page}))
    }
}

#[test]
fn daemon_runs_are_read_page_by_page() {
    let text = std::fs::read_to_string(here(STARTUP)).unwrap();
    let daemon = PagedDaemon {
        all: serde_json::from_str(&text).unwrap(),
        calls: Mutex::new(0),
    };
    let ev = RunEvidence::from_daemon(&daemon, "run-1797616431228-01").unwrap();
    assert_eq!(*daemon.calls.lock().unwrap(), 3);
    assert_eq!(diagnose(&ev), diagnose(&load(STARTUP)));
}

/// F-P1-43: later pages that omit or return `null` for `run_summary` / `failure`
/// must not wipe the values already absorbed from earlier pages.
struct NullTailPagedDaemon {
    all: Value,
    calls: Mutex<usize>,
}

impl Backend for NullTailPagedDaemon {
    fn call(&self, method: &str, params: Value) -> Result<Value, BackendError> {
        assert_eq!(method, "trace.query");
        let call_idx = {
            let mut c = self.calls.lock().unwrap();
            *c += 1;
            *c
        };
        let since = params["since_seq"].as_u64().unwrap_or(0);
        let left: Vec<Value> = self.all["traces"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["seq"].as_u64().unwrap() > since)
            .cloned()
            .collect();
        let page: Vec<Value> = left.iter().take(2).cloned().collect();
        let mut query = json!({"has_more": left.len() > page.len()});
        if left.len() > page.len() {
            query["next_since_seq"] = page.last().unwrap()["seq"].clone();
        }
        if call_idx == 1 {
            Ok(json!({
                "query": query,
                "run_summary": self.all["run_summary"],
                "failure": serde_json::to_value(maa_types::trace::FailureReport {
                    category: "recognition_mismatch".into(),
                    summary: "template mismatch".into(),
                    last_successful_node: None,
                    first_failed_node: Some("StartUp".into()),
                    evidence: "score=0.1".into(),
                    roi: None,
                    score: Some(0.1),
                    ocr_text: None,
                    candidates: vec![],
                    dispatch_status: None,
                    verification: None,
                    action_outcome: "none".into(),
                    device_state: Some("connected".into()),
                    control_state: Some("ai".into()),
                    policy_state: Some("ok".into()),
                    suggested_action: "check template".into(),
                })
                .unwrap(),
                "traces": page
            }))
        } else {
            // Later page explicitly returns null/omitted run_summary and failure.
            Ok(json!({
                "query": query,
                "run_summary": null,
                "traces": page
            }))
        }
    }
}

#[test]
fn paginated_absorb_preserves_summary_and_failure_when_later_page_omits_them() {
    let text = std::fs::read_to_string(here(STARTUP)).unwrap();
    let daemon = NullTailPagedDaemon {
        all: serde_json::from_str(&text).unwrap(),
        calls: Mutex::new(0),
    };
    let ev = RunEvidence::from_daemon(&daemon, "run-1797616431228-01").unwrap();
    assert!(*daemon.calls.lock().unwrap() >= 2);
    assert!(
        ev.summary.is_some(),
        "run_summary from page 1 must survive null/missing later pages"
    );
    assert!(
        ev.failure.is_some(),
        "failure report from page 1 must survive null/missing later pages"
    );
    assert!(
        ev.problems.is_empty(),
        "unexpected problems: {:?}",
        ev.problems
    );
}
