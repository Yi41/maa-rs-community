//! `xtask diag-bundle`: redacted diagnostic bundle (plain directory + manifest.json).
//!
//! Includes: run.json + trace.jsonl for the selected runs (re-redacted line by line),
//! session.json (restart boundary), resource.lock, schema digests, optional exported logs.
//! Excludes by construction: frame pixels (*.png), discovery / write-key files, tokens.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const EXCLUDED: &[&str] = &[
    "frames/**/*.png (screen pixels)",
    "daemon*.json / *.write.json / discovery*.json (bearer token, write key)",
    "*token* files",
];

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Redact a whole-document JSON file (pretty `run.json` / `session.json`), falling back to
/// line-by-line redaction if it does not parse as a single JSON value.
fn redact_json(text: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        return serde_json::to_string_pretty(&maa_types::redact_value(&v)).unwrap_or_default()
            + "\n";
    }
    redact_jsonl(text)
}

/// Redact a JSONL file strictly line by line (compact single-line JSON per record) so a
/// single-record `trace.jsonl` / `logs.jsonl` is never expanded into multi-line pretty JSON.
fn redact_jsonl(text: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| match serde_json::from_str::<Value>(l) {
            Ok(v) => maa_types::redact_value(&v).to_string(),
            Err(_) => maa_types::redact_text(l),
        })
        .collect();
    if lines.is_empty() {
        String::new()
    } else {
        lines.join("\n") + "\n"
    }
}

/// Most recent `n` run ids by directory name (run ids embed a millisecond timestamp).
pub fn latest_runs(state: &Path, n: usize) -> Result<Vec<String>> {
    let mut ids: Vec<String> = std::fs::read_dir(state.join("runs"))
        .with_context(|| format!("no runs/ under {}", state.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .collect();
    ids.sort();
    let skip = ids.len().saturating_sub(n);
    Ok(ids.split_off(skip))
}

fn is_valid_run_id(run: &str) -> bool {
    !run.is_empty()
        && run != "."
        && run != ".."
        && !run.contains(['/', '\\', ':', '\0'])
        && !run.contains("..")
}

pub fn build(
    state: &Path,
    runs: &[String],
    workspace: &Path,
    logs: Option<&Path>,
    out: &Path,
) -> Result<Value> {
    for run in runs {
        if !is_valid_run_id(run) {
            bail!("invalid run id {run:?}");
        }
    }
    if out.exists() && std::fs::read_dir(out)?.next().is_some() {
        bail!("{} exists and is not empty", out.display());
    }
    std::fs::create_dir_all(out)?;
    let mut files = Vec::new();
    let mut put = |rel: String, text: String| -> Result<()> {
        let path = out.join(&rel);
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::write(&path, &text)?;
        files.push(json!({"path": rel, "bytes": text.len(), "sha256": sha256(text.as_bytes())}));
        Ok(())
    };
    let mut missing = Vec::new();
    for run in runs {
        let dir = state.join("runs").join(run);
        for (name, is_jsonl) in [("run.json", false), ("trace.jsonl", true)] {
            match std::fs::read_to_string(dir.join(name)) {
                Ok(t) => {
                    let redacted = if is_jsonl {
                        redact_jsonl(&t)
                    } else {
                        redact_json(&t)
                    };
                    put(format!("runs/{run}/{name}"), redacted)?;
                }
                Err(_) => missing.push(format!("runs/{run}/{name}")),
            }
        }
    }
    if let Ok(t) = std::fs::read_to_string(state.join("session.json")) {
        put("session.json".into(), redact_json(&t))?;
    } else {
        missing.push("session.json".into());
    }
    if let Ok(t) = std::fs::read_to_string(workspace.join("resource.lock")) {
        put("resource.lock".into(), maa_types::redact_text(&t))?;
    }
    if let Some(l) = logs {
        let t = std::fs::read_to_string(l).with_context(|| format!("read logs {}", l.display()))?;
        put("logs.jsonl".into(), redact_jsonl(&t))?;
    }
    let mut schemas = Vec::new();
    if let Ok(rd) = std::fs::read_dir(workspace.join("schemas")) {
        let mut paths: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        paths.sort();
        for p in paths {
            if let Ok(b) = std::fs::read(&p) {
                let norm = String::from_utf8_lossy(&b).replace("\r\n", "\n");
                schemas.push(json!({"file": p.file_name().and_then(|n| n.to_str()), "sha256_lf": sha256(norm.as_bytes())}));
            }
        }
    }
    let manifest = json!({
        "schema": "maa-rs/diag-bundle/1",
        "created_at": chrono_like_now(),
        "runs": runs,
        "files": files,
        "missing": missing,
        "schemas": schemas,
        "excluded": EXCLUDED,
        "redaction": "maa_types::redact_value / redact_text (token, authorization, password, secret, write_key, lease_id)",
        "note": "Unofficial maa-rs community rewrite; bundle contains no screen pixels and no credentials.",
    });
    std::fs::write(
        out.join("manifest.json"),
        serde_json::to_string_pretty(&manifest)? + "\n",
    )?;
    Ok(manifest)
}

/// RFC 3339 UTC without pulling chrono into xtask.
fn chrono_like_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("unix:{secs}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_is_redacted_and_has_no_pixels_or_credentials() {
        let state = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let run = "run-1700000000000-01";
        let rd = state.path().join("runs").join(run);
        std::fs::create_dir_all(&rd).unwrap();
        std::fs::write(rd.join("run.json"), r#"{"run_id":"run-1","error":{"message":"Bearer abcdefabcdefabcdefabcdefabcdefab"},"token":"s3cr3t-token-value"}"#).unwrap();
        std::fs::write(
            rd.join("trace.jsonl"),
            "{\"seq\":1,\"lease_id\":\"L-123\"}\n{\"seq\":2}\n",
        )
        .unwrap();
        let fd = state.path().join("frames").join(run);
        std::fs::create_dir_all(&fd).unwrap();
        std::fs::write(fd.join("f1.png"), b"\x89PNG pixels").unwrap();
        std::fs::write(
            state.path().join("daemon.write.json"),
            r#"{"token":"WRITEKEY"}"#,
        )
        .unwrap();
        let out = state.path().join("bundle");
        let m = build(state.path(), &[run.to_string()], ws.path(), None, &out).unwrap();
        assert_eq!(m["files"].as_array().unwrap().len(), 2);
        assert!(m["missing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "session.json"));
        let mut all = String::new();
        for e in walk(&out) {
            assert!(
                !e.to_string_lossy().ends_with(".png"),
                "pixels leaked: {}",
                e.display()
            );
            all.push_str(&std::fs::read_to_string(&e).unwrap());
        }
        for secret in [
            "s3cr3t-token-value",
            "abcdefabcdefabcdefabcdefabcdefab",
            "L-123",
            "WRITEKEY",
        ] {
            assert!(!all.contains(secret), "leaked {secret}");
        }
        // Refuses to overwrite a non-empty bundle directory.
        assert!(build(state.path(), &[run.to_string()], ws.path(), None, &out).is_err());
        // Path traversal in run ids is rejected.
        assert!(build(
            state.path(),
            &["../x".into()],
            ws.path(),
            None,
            &state.path().join("b2")
        )
        .is_err());
    }

    #[test]
    fn single_record_jsonl_stays_compact_single_line() {
        // F-P1-51: A 1-record trace.jsonl or logs.jsonl must stay compact single-line JSONL,
        // never expanded into multi-line pretty JSON, while run.json remains pretty-printed.
        let state = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let run = "run-1700000000001-01";
        let rd = state.path().join("runs").join(run);
        std::fs::create_dir_all(&rd).unwrap();
        std::fs::write(
            rd.join("run.json"),
            r#"{"run_id":"run-1","token":"secret-run-token"}"#,
        )
        .unwrap();
        std::fs::write(
            rd.join("trace.jsonl"),
            "{\"seq\":1,\"lease_id\":\"L-single\",\"note\":\"ok\"}\n",
        )
        .unwrap();
        let logs_in = state.path().join("raw-logs.jsonl");
        std::fs::write(
            &logs_in,
            "{\"seq\":1,\"password\":\"p@ss\",\"msg\":\"hi\"}\n",
        )
        .unwrap();

        let out = state.path().join("bundle-single");
        build(
            state.path(),
            &[run.to_string()],
            ws.path(),
            Some(&logs_in),
            &out,
        )
        .unwrap();

        let trace_out =
            std::fs::read_to_string(out.join("runs").join(run).join("trace.jsonl")).unwrap();
        let trace_lines: Vec<&str> = trace_out.lines().collect();
        assert_eq!(
            trace_lines.len(),
            1,
            "trace.jsonl must stay 1 line, got: {trace_out:?}"
        );
        assert!(!trace_out.contains("L-single"));
        let parsed_trace: Value = serde_json::from_str(trace_lines[0]).unwrap();
        assert_eq!(parsed_trace["seq"], 1);

        let logs_out = std::fs::read_to_string(out.join("logs.jsonl")).unwrap();
        let log_lines: Vec<&str> = logs_out.lines().collect();
        assert_eq!(
            log_lines.len(),
            1,
            "logs.jsonl must stay 1 line, got: {logs_out:?}"
        );
        assert!(!logs_out.contains("p@ss"));
        let parsed_log: Value = serde_json::from_str(log_lines[0]).unwrap();
        assert_eq!(parsed_log["msg"], "hi");

        let run_out = std::fs::read_to_string(out.join("runs").join(run).join("run.json")).unwrap();
        assert!(
            run_out.lines().count() > 1,
            "run.json should remain pretty-printed"
        );
        assert!(!run_out.contains("secret-run-token"));
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
        out
    }

    #[test]
    fn latest_runs_picks_newest() {
        let state = tempfile::tempdir().unwrap();
        for r in ["run-1-01", "run-3-01", "run-2-01"] {
            std::fs::create_dir_all(state.path().join("runs").join(r)).unwrap();
        }
        assert_eq!(
            latest_runs(state.path(), 2).unwrap(),
            vec!["run-2-01", "run-3-01"]
        );
    }

    #[test]
    fn build_rejects_empty_dot_and_colon_run_ids() {
        let state = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        for bad in ["", ".", "..", "C:run-1", "a/b", r"a\b"] {
            let out = state.path().join("should-not-be-created");
            let err = build(state.path(), &[bad.to_string()], ws.path(), None, &out).unwrap_err();
            assert!(
                err.to_string().contains("invalid run id"),
                "bad={bad:?} got {err}"
            );
            assert!(
                !out.exists(),
                "invalid run id {bad:?} must fail before creating output directory"
            );
        }
    }
}
